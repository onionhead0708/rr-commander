// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Applications for a file: MIME type by name (shared-mime-info globs),
//! then by content (`magic`), default and other applications (freedesktop `mimeapps.list` and
//! `.desktop` files), and starting one with files (the Exec field codes).
//! Upstream: `doublecmd/src/platform/unix/umimeactions.pas`,
//! `umimetype.pas`, `ufreedesktop.pas`.
//!
//! Only Linux/BSD desktops have these files; elsewhere the lists are empty
//! and [`edit`] falls back to opening the file.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

use crate::launch;

/// An application from a `.desktop` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopEntry {
    /// Desktop file id, e.g. `org.gnome.TextEditor.desktop`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// The `Exec` line.
    pub exec: String,
    /// Icon name or path.
    pub icon: Option<String>,
    /// Runs in a terminal.
    pub terminal: bool,
    /// MIME types it declares.
    pub mime_types: Vec<String>,
    /// `NoDisplay` or `Hidden`.
    pub hidden: bool,
}

/// Parses the `[Desktop Entry]` group of a desktop file.
pub fn parse_desktop_entry(id: &str, text: &str) -> Option<DesktopEntry> {
    let mut in_group = false;
    let mut values: HashMap<&str, &str> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_group = line == "[Desktop Entry]";
            continue;
        }
        if !in_group || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            // Localized keys (`Name[de]`) are skipped: the plain one is enough.
            values.entry(key.trim()).or_insert(value.trim());
        }
    }
    if values.get("Type").is_some_and(|t| *t != "Application") {
        return None;
    }
    let flag = |key: &str| values.get(key).is_some_and(|v| *v == "true");
    Some(DesktopEntry {
        id: id.to_owned(),
        name: values.get("Name")?.to_string(),
        exec: values.get("Exec")?.to_string(),
        icon: values.get("Icon").map(|s| s.to_string()),
        terminal: flag("Terminal"),
        mime_types: values
            .get("MimeType")
            .map(|v| {
                v.split(';')
                    .filter(|m| !m.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        hidden: flag("NoDisplay") || flag("Hidden"),
    })
}

/// Splits an `Exec` line into arguments, expanding field codes for
/// `files` (Desktop Entry Specification, "The Exec key"). Returns `None`
/// if the line is malformed.
pub fn expand_exec(entry: &DesktopEntry, files: &[PathBuf]) -> Option<Vec<String>> {
    let words = split_exec(&entry.exec)?;
    let uri = |p: &PathBuf| {
        let mut out = String::from("file://");
        for b in p.to_string_lossy().bytes() {
            if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    };
    let mut args = Vec::new();
    let mut used_files = false;
    for word in words {
        match word.as_str() {
            "%f" => {
                used_files = true;
                args.extend(files.first().map(|p| p.to_string_lossy().into_owned()));
            }
            "%F" => {
                used_files = true;
                args.extend(files.iter().map(|p| p.to_string_lossy().into_owned()));
            }
            "%u" => {
                used_files = true;
                args.extend(files.first().map(uri));
            }
            "%U" => {
                used_files = true;
                args.extend(files.iter().map(uri));
            }
            "%i" => {
                if let Some(icon) = &entry.icon {
                    args.push("--icon".into());
                    args.push(icon.clone());
                }
            }
            "%c" => args.push(entry.name.clone()),
            "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            _ => {
                // Codes inside a word: %% is a literal percent; others go.
                let mut out = String::new();
                let mut chars = word.chars();
                while let Some(c) = chars.next() {
                    if c == '%' {
                        if let Some('%') = chars.next() {
                            out.push('%');
                        }
                    } else {
                        out.push(c);
                    }
                }
                args.push(out);
            }
        }
    }
    // Programs without a file code still get the files (common practice).
    if !used_files {
        args.extend(files.iter().map(|p| p.to_string_lossy().into_owned()));
    }
    (!args.is_empty()).then_some(args)
}

fn split_exec(exec: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut in_word = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            '\\' if quoted => current.push(chars.next()?),
            c if c.is_whitespace() && !quoted => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            c => {
                current.push(c);
                in_word = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if in_word {
        words.push(current);
    }
    Some(words)
}

// --- where the files are ---------------------------------------------------------

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    match std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        Some(dir) => dirs.push(PathBuf::from(dir)),
        None => dirs.extend(home().map(|h| h.join(".local/share"))),
    }
    let system = std::env::var_os("XDG_DATA_DIRS")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(std::env::split_paths(&system));
    dirs
}

fn config_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    match std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        Some(dir) => dirs.push(PathBuf::from(dir)),
        None => dirs.extend(home().map(|h| h.join(".config"))),
    }
    let system = std::env::var_os("XDG_CONFIG_DIRS")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/etc/xdg".into());
    dirs.extend(std::env::split_paths(&system));
    dirs
}

/// The desktop names from `$XDG_CURRENT_DESKTOP`, lowercased (`gnome`, …).
fn desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether the desktop is KDE Plasma or LXQt, which have the buttons of a
/// dialog in the order of Windows.
pub fn is_kde() -> bool {
    desktops().iter().any(|d| d == "kde" || d == "lxqt")
}

/// `mimeapps.list` files, most important first (spec, "File name and
/// location").
fn mimeapps_files() -> Vec<PathBuf> {
    let desktops = desktops();
    let mut files = Vec::new();
    for dir in config_dirs() {
        for desktop in &desktops {
            files.push(dir.join(format!("{desktop}-mimeapps.list")));
        }
        files.push(dir.join("mimeapps.list"));
    }
    for dir in data_dirs() {
        let dir = dir.join("applications");
        for desktop in &desktops {
            files.push(dir.join(format!("{desktop}-mimeapps.list")));
        }
        files.push(dir.join("mimeapps.list"));
    }
    files
}

/// Associations from the `mimeapps.list` files.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Associations {
    /// MIME type → default desktop ids, in order.
    pub defaults: HashMap<String, Vec<String>>,
    /// MIME type → added desktop ids.
    pub added: HashMap<String, Vec<String>>,
    /// MIME type → removed desktop ids.
    pub removed: HashMap<String, Vec<String>>,
}

impl Associations {
    /// Adds one file's contents; earlier files win, as the spec says.
    pub fn add_file(&mut self, text: &str) {
        let mut group = "";
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                group = line;
                continue;
            }
            let Some((mime, ids)) = line.split_once('=') else {
                continue;
            };
            let map = match group {
                "[Default Applications]" => &mut self.defaults,
                "[Added Associations]" => &mut self.added,
                "[Removed Associations]" => &mut self.removed,
                _ => continue,
            };
            let list = map.entry(mime.trim().to_owned()).or_default();
            for id in ids.split(';').map(str::trim).filter(|id| !id.is_empty()) {
                if !list.iter().any(|known| known == id) {
                    list.push(id.to_owned());
                }
            }
        }
    }

    fn load() -> Self {
        let mut associations = Self::default();
        for file in mimeapps_files() {
            if let Ok(text) = fs::read_to_string(&file) {
                associations.add_file(&text);
            }
        }
        associations
    }
}

/// All desktop entries, by id (earlier data dirs win).
fn all_entries() -> HashMap<String, DesktopEntry> {
    let mut entries = HashMap::new();
    for dir in data_dirs() {
        let apps = dir.join("applications");
        collect_entries(&apps, &apps, &mut entries);
    }
    entries
}

fn collect_entries(root: &Path, dir: &Path, out: &mut HashMap<String, DesktopEntry>) {
    let Ok(read) = fs::read_dir(dir) else { return };
    for item in read.flatten() {
        let path = item.path();
        if path.is_dir() {
            collect_entries(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "desktop") {
            // Ids of files in subdirectories join the parts with '-'.
            let id = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('/', "-");
            if out.contains_key(&id) {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path)
                && let Some(entry) = parse_desktop_entry(&id, &text)
            {
                out.insert(id, entry);
            }
        }
    }
}

/// Applications for `mime`: defaults first, then added ones, then every
/// application that declares the type; removed ones and hidden ones left
/// out. The same for the types it is a kind of follow (a shell script is
/// also plain text; upstream `GetFileMimeTypes`). Reads the desktop files:
/// call off the UI thread.
pub fn apps_for(mime: &str) -> Vec<DesktopEntry> {
    let entries = all_entries();
    let associations = Associations::load();
    order_apps(&with_parents(mime, subclasses()), &entries, &associations)
}

/// `mimes`: the type, then its parents, nearest first.
fn order_apps(
    mimes: &[String],
    entries: &HashMap<String, DesktopEntry>,
    associations: &Associations,
) -> Vec<DesktopEntry> {
    let mut removed: Vec<&String> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for mime in mimes {
        // Removed for a type also means not through its parents.
        removed.extend(associations.removed.get(mime).into_iter().flatten());
        let mut push = |id: &String| {
            if !removed.contains(&id) && !ids.contains(id) && entries.contains_key(id) {
                ids.push(id.clone());
            }
        };
        for map in [&associations.defaults, &associations.added] {
            for id in map.get(mime).into_iter().flatten() {
                push(id);
            }
        }
        let mut declared: Vec<&DesktopEntry> = entries
            .values()
            .filter(|e| !e.hidden && e.mime_types.contains(mime))
            .collect();
        declared.sort_by_key(|entry| entry.name.to_lowercase());
        for entry in declared {
            push(&entry.id);
        }
    }
    ids.into_iter()
        .filter_map(|id| entries.get(&id).cloned())
        .collect()
}

/// Applications for the file at `path`. Blocking.
pub fn apps_for_file(path: &Path) -> Vec<DesktopEntry> {
    #[cfg(target_os = "windows")]
    {
        let entry = |id: String, name: String| DesktopEntry {
            id,
            name,
            exec: String::new(),
            icon: None,
            terminal: false,
            mime_types: Vec::new(),
            hidden: false,
        };
        let mut list: Vec<_> = crate::shell_windows::programs_for(path)
            .into_iter()
            .map(|(id, name)| entry(id, name))
            .collect();
        list.push(entry(CHOOSE.to_owned(), "…".to_owned()));
        list
    }
    #[cfg(not(target_os = "windows"))]
    apps_for(&mime_for_file(path))
}

/// The [`DesktopEntry::id`] that has Windows ask for the program.
#[cfg(target_os = "windows")]
const CHOOSE: &str = "choose";

/// The default application for `mime`, if any.
pub fn default_for(mime: &str) -> Option<DesktopEntry> {
    apps_for(mime).into_iter().next()
}

/// Starts `entry` with `files`.
pub fn launch_with(entry: &DesktopEntry, files: &[PathBuf]) -> io::Result<()> {
    #[cfg(target_os = "windows")]
    if entry.exec.is_empty() {
        use crate::shell_windows as shell;
        return files.iter().try_for_each(|file| match entry.id.as_str() {
            CHOOSE => shell::choose_program(file),
            id => shell::open_with(id, file),
        });
    }
    let args = expand_exec(entry, files).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad Exec line in {}", entry.id),
        )
    })?;
    let mut command = Command::new(&args[0]);
    command.args(&args[1..]);
    if let Some(dir) = files.first().and_then(|f| f.parent()) {
        command.current_dir(dir);
    }
    launch::spawn(command)
}

// --- MIME types -------------------------------------------------------------------

struct Glob {
    weight: u32,
    pattern: String,
    mime: String,
}

fn globs() -> &'static [Glob] {
    static GLOBS: OnceLock<Vec<Glob>> = OnceLock::new();
    GLOBS.get_or_init(|| {
        let mut globs = Vec::new();
        for dir in data_dirs().iter().rev() {
            if let Ok(text) = fs::read_to_string(dir.join("mime/globs2")) {
                globs.extend(parse_globs2(&text));
            }
        }
        // Higher weight first; longer patterns first among equals.
        globs.sort_by(|a, b| {
            b.weight
                .cmp(&a.weight)
                .then(b.pattern.len().cmp(&a.pattern.len()))
        });
        globs
    })
}

fn parse_globs2(text: &str) -> Vec<Glob> {
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut parts = line.splitn(4, ':');
            let weight = parts.next()?.parse().ok()?;
            let mime = parts.next()?.to_owned();
            let pattern = parts.next()?.to_owned();
            Some(Glob {
                weight,
                pattern,
                mime,
            })
        })
        .collect()
}

fn glob_match(pattern: &str, name: &str) -> bool {
    // shared-mime-info patterns are mostly `*.ext`, some with `[]` or `?`.
    if let Some(ext) = pattern.strip_prefix("*.")
        && !ext.contains(['*', '?', '['])
    {
        return name.len() > ext.len()
            && name.ends_with(ext)
            && name.as_bytes()[name.len() - ext.len() - 1] == b'.';
    }
    if !pattern.contains(['*', '?', '[']) {
        return pattern == name;
    }
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    wildcard(&p, &n)
}

fn wildcard(p: &[char], n: &[char]) -> bool {
    match p.first() {
        None => n.is_empty(),
        Some('*') => (0..=n.len()).any(|i| wildcard(&p[1..], &n[i..])),
        Some('?') => !n.is_empty() && wildcard(&p[1..], &n[1..]),
        Some('[') => {
            let Some(end) = p.iter().position(|&c| c == ']') else {
                return false;
            };
            !n.is_empty() && p[1..end].contains(&n[0]) && wildcard(&p[end + 1..], &n[1..])
        }
        Some(&c) => n.first() == Some(&c) && wildcard(&p[1..], &n[1..]),
    }
}

/// MIME type → the types it is a kind of (shared-mime-info `subclasses`).
fn subclasses() -> &'static HashMap<String, Vec<String>> {
    static MAP: OnceLock<HashMap<String, Vec<String>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for dir in data_dirs() {
            let Ok(text) = fs::read_to_string(dir.join("mime/subclasses")) else {
                continue;
            };
            for (mime, parent) in text.lines().filter_map(|line| line.split_once(' ')) {
                let parents = map.entry(mime.to_owned()).or_default();
                if !parents.iter().any(|p| p == parent) {
                    parents.push(parent.to_owned());
                }
            }
        }
        map
    })
}

/// `mime` and everything it is a kind of, nearest first; every `text/*`
/// is plain text (Shared MIME-info Database, "Subclassing").
fn with_parents(mime: &str, subclasses: &HashMap<String, Vec<String>>) -> Vec<String> {
    let mut mimes = vec![mime.to_owned()];
    let mut next = 0;
    while let Some(mime) = mimes.get(next) {
        for parent in subclasses.get(mime).cloned().unwrap_or_default() {
            if !mimes.contains(&parent) {
                mimes.push(parent);
            }
        }
        next += 1;
    }
    if mime.starts_with("text/") && !mimes.iter().any(|m| m == "text/plain") {
        mimes.push("text/plain".to_owned());
    }
    mimes
}

/// The type of files nothing is known about.
pub const UNKNOWN_MIME: &str = "application/octet-stream";

/// The MIME type of the file `path` (links followed): special files by
/// their kind, others by name, and by content only if the name says
/// nothing (upstream `GetFileMimeType`). Reads the file: call off the UI
/// thread.
pub fn mime_for_file(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let Ok(metadata) = fs::metadata(path) else {
        return mime_for_name(&name, false);
    };
    if !metadata.is_file() {
        // Opening a pipe would wait for its other end.
        return special_mime(&metadata).to_owned();
    }
    let by_name = mime_for_name(&name, false);
    if by_name != UNKNOWN_MIME {
        return by_name;
    }
    match crate::magic::mime_for_content(path, is_executable(&metadata)) {
        Ok(mime) => mime.unwrap_or(by_name),
        Err(err) => {
            tracing::debug!(path = %path.display(), "type by content: {err}");
            by_name
        }
    }
}

#[cfg(unix)]
fn special_mime(metadata: &fs::Metadata) -> &'static str {
    use std::os::unix::fs::FileTypeExt as _;
    let kind = metadata.file_type();
    if kind.is_dir() {
        "inode/directory"
    } else if kind.is_char_device() {
        "inode/chardevice"
    } else if kind.is_block_device() {
        "inode/blockdevice"
    } else if kind.is_fifo() {
        "inode/fifo"
    } else if kind.is_socket() {
        "inode/socket"
    } else {
        UNKNOWN_MIME
    }
}

#[cfg(not(unix))]
fn special_mime(metadata: &fs::Metadata) -> &'static str {
    if metadata.is_dir() {
        "inode/directory"
    } else {
        UNKNOWN_MIME
    }
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    false
}

/// For systems without shared-mime-info (macOS, Windows): by extension,
/// from a list in the program.
fn mime_without_database(name: &str) -> String {
    mime_guess::from_path(name)
        .first_raw()
        .unwrap_or(UNKNOWN_MIME)
        .to_owned()
}

/// The MIME type of a file by its name; directories are `inode/directory`.
/// Names that match nothing are [`UNKNOWN_MIME`].
pub fn mime_for_name(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "inode/directory".to_owned();
    }
    let globs = globs();
    if globs.is_empty() {
        return mime_without_database(name);
    }
    let lower = name.to_lowercase();
    globs
        .iter()
        .find(|glob| glob_match(&glob.pattern, name) || glob_match(&glob.pattern, &lower))
        .map(|glob| glob.mime.clone())
        .unwrap_or_else(|| UNKNOWN_MIME.to_owned())
}

/// F4: the default text editor (default application for `text/plain`),
/// or the file's own application when there is none.
pub fn edit(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use crate::shell_windows as shell;
        let name = path.as_os_str();
        if shell::has_editor(path) {
            return shell::execute(Some("edit"), name, "", path.parent());
        }
        // No program for it: most likely text without an ending.
        if path.extension().is_none() {
            let file = dc_core::params::quote(&path.to_string_lossy());
            return shell::execute(None, "notepad.exe".as_ref(), &file, path.parent());
        }
    }
    match default_for("text/plain") {
        Some(entry) => launch_with(&entry, &[path.to_owned()]),
        None => launch::open(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(exec: &str) -> DesktopEntry {
        DesktopEntry {
            id: "x.desktop".into(),
            name: "X".into(),
            exec: exec.into(),
            icon: Some("x-icon".into()),
            terminal: false,
            mime_types: vec![],
            hidden: false,
        }
    }

    #[test]
    fn desktop_file() {
        let text = "[Desktop Entry]\nType=Application\nName=Text Editor\nName[de]=Texteditor\nExec=gnome-text-editor %U\nMimeType=text/plain;text/x-c;\nIcon=org.gnome.TextEditor\n[Desktop Action new]\nName=New\nExec=other\n";
        let e = parse_desktop_entry("t.desktop", text).unwrap();
        assert_eq!(e.name, "Text Editor");
        assert_eq!(e.exec, "gnome-text-editor %U");
        assert_eq!(e.mime_types, ["text/plain", "text/x-c"]);
        assert!(
            parse_desktop_entry("l.desktop", "[Desktop Entry]\nType=Link\nName=a\nExec=b\n")
                .is_none()
        );
    }

    #[test]
    fn types_without_a_database() {
        for (name, mime) in [
            ("a.PNG", "image/png"),
            ("IMG_1.HEIC", "image/heic"),
            ("b.c.jpg", "image/jpeg"),
            ("song.mp3", "audio/mpeg"),
            ("film.mov", "video/quicktime"),
            ("a.txt", "text/plain"),
            ("Makefile", UNKNOWN_MIME),
            (".png", UNKNOWN_MIME),
        ] {
            assert_eq!(mime_without_database(name), mime, "{name}");
        }
    }

    #[test]
    fn exec_field_codes() {
        let files = [PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/c.txt")];
        assert_eq!(
            expand_exec(&entry("ed %f"), &files).unwrap(),
            ["ed", "/tmp/a b.txt"]
        );
        assert_eq!(
            expand_exec(&entry("ed %U"), &files).unwrap(),
            ["ed", "file:///tmp/a%20b.txt", "file:///tmp/c.txt"]
        );
        assert_eq!(
            expand_exec(&entry("\"/opt/my app/run\" --x=100%% %i %F"), &files[..1]).unwrap(),
            [
                "/opt/my app/run",
                "--x=100%",
                "--icon",
                "x-icon",
                "/tmp/a b.txt"
            ]
        );
        assert_eq!(
            expand_exec(&entry("plain"), &files[..1]).unwrap(),
            ["plain", "/tmp/a b.txt"]
        );
        assert!(expand_exec(&entry("\"broken"), &files).is_none());
    }

    #[test]
    fn mimeapps_order() {
        let mut associations = Associations::default();
        associations.add_file("[Default Applications]\ntext/plain=b.desktop;\n[Removed Associations]\ntext/plain=c.desktop\n");
        associations.add_file("[Default Applications]\ntext/plain=a.desktop\n[Added Associations]\ntext/plain=d.desktop;\n");
        let mk = |id: &str, name: &str| {
            let mut e = entry("x");
            e.id = id.into();
            e.name = name.into();
            e.mime_types = vec!["text/plain".into()];
            e
        };
        let entries: HashMap<String, DesktopEntry> = [
            mk("a.desktop", "A"),
            mk("b.desktop", "B"),
            mk("c.desktop", "C"),
            mk("d.desktop", "D"),
            mk("e.desktop", "E"),
        ]
        .into_iter()
        .map(|e| (e.id.clone(), e))
        .collect();
        let ids = |mimes: &[&str], associations: &Associations| -> Vec<String> {
            let mimes: Vec<String> = mimes.iter().map(|m| m.to_string()).collect();
            order_apps(&mimes, &entries, associations)
                .into_iter()
                .map(|e| e.id)
                .collect()
        };
        assert_eq!(
            ids(&["text/plain"], &associations),
            ["b.desktop", "a.desktop", "d.desktop", "e.desktop"]
        );
        // A script: its own application, then those for plain text, but
        // not one removed for scripts.
        associations.add_file("[Default Applications]\ntext/x-sh=e.desktop\n[Removed Associations]\ntext/x-sh=a.desktop\n");
        assert_eq!(
            ids(&["text/x-sh", "text/plain"], &associations),
            ["e.desktop", "b.desktop", "d.desktop"]
        );
    }

    #[test]
    fn parent_types() {
        let map: HashMap<String, Vec<String>> = [
            ("a/c", vec!["a/b", "a/x"]),
            ("a/b", vec!["a/a"]),
            ("a/a", vec!["a/c"]),
        ]
        .into_iter()
        .map(|(m, p)| (m.to_owned(), p.into_iter().map(str::to_owned).collect()))
        .collect();
        assert_eq!(with_parents("a/c", &map), ["a/c", "a/b", "a/x", "a/a"]);
        assert_eq!(with_parents("text/x-y", &map), ["text/x-y", "text/plain"]);
        assert_eq!(with_parents("text/plain", &map), ["text/plain"]);
    }

    #[cfg(unix)]
    #[test]
    fn types_of_files() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(mime_for_file(tmp.path()), "inode/directory");
        // Names no database knows; text and empty files need no rules.
        let text = tmp.path().join("qqqq-notes");
        fs::write(&text, "hello\n").unwrap();
        assert_eq!(mime_for_file(&text), "text/plain");
        let link = tmp.path().join("qqqq-link");
        std::os::unix::fs::symlink(&text, &link).unwrap();
        assert_eq!(mime_for_file(&link), "text/plain");
        let pipe = tmp.path().join("qqqq-pipe");
        let made = Command::new("mkfifo").arg(&pipe).status();
        if made.is_ok_and(|status| status.success()) {
            assert_eq!(mime_for_file(&pipe), "inode/fifo");
        }
        assert_eq!(mime_for_file(&tmp.path().join("qqqq-gone")), UNKNOWN_MIME);
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.txt", "a.txt"));
        assert!(!glob_match("*.txt", "atxt"));
        assert!(glob_match("Makefile", "Makefile"));
        assert!(glob_match("*.[ch]", "x.h"));
        assert!(glob_match("README*", "README.md"));
        let parsed = parse_globs2("# c\n50:text/plain:*.txt\n55:text/x-c:*.c:cs\n");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1].mime, "text/x-c");
        assert_eq!(mime_for_name("dir", true), "inode/directory");
    }
}
