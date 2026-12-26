// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `multiarc.ini`: one section per addon (upstream `TMultiArcItem`,
//! `TMultiArcList.LoadFromFile` / `SaveToFile`, `doublecmd/src/umultiarc.pas`).
//!
//! Values are kept as upstream reads them (quotes around most values
//! dropped, `TrimQuotes`), so a file read and written again says the same.
//! What a value means (signatures, masks) is worked out when it is used.

use std::{
    ffi::OsStr,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
};

use dc_core::mask::MaskList;

use super::{MultiArcError, detect};

/// The shipped defaults (upstream `default/multiarc.ini`): 7-Zip, ACE, ARJ,
/// ZPAQ and FreeArc, all switched off until [`MultiArcList::auto_configure`]
/// finds their programs.
pub const DEFAULT_INI: &str = include_str!("../../assets/multiarc.ini");

/// Upstream `SignSeekRange`: how far `<SeekID>` looks by default.
pub const DEFAULT_SEEK_RANGE: u64 = 1024 * 1024;

/// `FormMode` bits (upstream `MAF_*`).
pub mod form_mode {
    /// Names use `/`.
    pub const UNIX_PATH: i32 = 1;
    /// Names use `\`.
    pub const WIN_PATH: i32 = 2;
    /// Attributes as `ls -l` writes them (`drwxr-xr-x`).
    pub const UNIX_ATTR: i32 = 4;
    /// Attributes as letters (`D`, `R`, `H`, `S`, `A`, `L`).
    pub const WIN_ATTR: i32 = 8;
}

/// `Flags` (upstream `TMultiArcFlags`, stored as a set: bit 0, 1, 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MultiArcFlags {
    /// `mafFileNameList`: the archive holds one file, named as the archive
    /// without its extension; nothing is listed (gzip and the like).
    pub file_name_list: bool,
    /// `mafHide`: archives of this kind are not opened with Enter, only by
    /// `cm_OpenArchive`.
    pub hide: bool,
    /// `mafFixDirAttr`: an entry without attributes that other entries are
    /// in is a directory.
    pub fix_dir_attr: bool,
}

impl MultiArcFlags {
    /// From the number in the file.
    pub fn from_bits(bits: i64) -> Self {
        Self {
            file_name_list: bits & 1 != 0,
            hide: bits & 2 != 0,
            fix_dir_attr: bits & 4 != 0,
        }
    }

    /// The number for the file.
    pub fn bits(self) -> i64 {
        i64::from(self.file_name_list)
            | i64::from(self.hide) << 1
            | i64::from(self.fix_dir_attr) << 2
    }
}

/// One external archiver (upstream `TMultiArcItem`). The command templates
/// are described in [`super::command`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultiArcAddon {
    /// The section name (`FPacker`), e.g. `7Z`.
    pub name: String,
    /// `Archiver`: the program, a path or a name looked up on the `PATH`;
    /// `$VAR` is replaced by the environment variable.
    pub archiver: String,
    /// `FallBackArchivers`: other programs to try, separated by commas.
    pub fallback_archivers: String,
    /// `Description`.
    pub description: String,
    /// `ID`: signatures, each hex bytes separated by spaces, separated by
    /// commas (`37 7A BC AF 27 1C`).
    pub id: String,
    /// `IDPos`: where to look for them, separated by commas; a negative one
    /// counts from the end; `<SeekID>` searches the start of the file.
    pub id_pos: String,
    /// `IDSeekRange`: how far `<SeekID>` searches; empty for the default
    /// (1 MiB).
    pub id_seek_range: String,
    /// `Extension`: the extensions it handles, separated by commas.
    pub extension: String,
    /// `Start`: the listing starts after the line with this text (`^`: at
    /// its beginning); empty: at once.
    pub start: String,
    /// `End`: and ends with the line with this one.
    pub end: String,
    /// `Format0`, `Format1`…: the layout of the lines of one entry.
    pub format: Vec<String>,
    /// `List`: the command that lists the archive.
    pub list: String,
    /// `Extract`: extracts with paths.
    pub extract: String,
    /// `ExtractWithoutPath`.
    pub extract_without_path: String,
    /// `Test`.
    pub test: String,
    /// `Delete`.
    pub delete: String,
    /// `Add`: packs; also creates archives.
    pub add: String,
    /// `AddSelfExtract`: creates self-extracting archives.
    pub add_self_extract: String,
    /// `PasswordQuery`: the text with which the program asks for a
    /// password.
    pub password_query: String,
    /// `IgnoreString0`…: lines of the listing with this text are skipped.
    pub ignore_strings: Vec<String>,
    /// `AskHistory0`…: parameters the user typed before (`%S`).
    pub ask_history: Vec<String>,
    /// `Flags`.
    pub flags: MultiArcFlags,
    /// `SizeStripChars`: characters removed from sizes (`,` and `.` as
    /// thousands separators).
    pub size_strip_chars: String,
    /// `FormMode`: [`form_mode`] bits.
    pub form_mode: i32,
    /// `Enabled`.
    pub enabled: bool,
    /// `Output`: log what the program writes.
    pub output: bool,
    /// `Debug`: log more, and keep the list files.
    pub debug: bool,
}

/// All addons, in the order of the file: the first that fits wins
/// (upstream `TMultiArcList`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiArcList {
    /// The addons.
    pub addons: Vec<MultiArcAddon>,
    /// `[MultiArc] FirstTime`: the file was never saved by the program, so
    /// [`Self::auto_configure`] is due.
    pub first_time: bool,
}

impl Default for MultiArcList {
    fn default() -> Self {
        Self {
            addons: Vec::new(),
            first_time: true,
        }
    }
}

/// Upstream `TrimQuotes` (`doublecmd/src/udcutils.pas`): one pair of
/// matching quotes around the text goes; a lone quote leaves nothing.
pub fn trim_quotes(text: &str) -> &str {
    let bytes = text.as_bytes();
    match bytes.first() {
        Some(b'"' | b'\'') if bytes.len() == 1 => "",
        Some(&q @ (b'"' | b'\'')) if bytes[bytes.len() - 1] == q => &text[1..text.len() - 1],
        _ => text,
    }
}

/// Upstream `StrToIntDef`: decimal, `$` or `0x` hex, a sign.
pub fn parse_int(text: &str) -> Option<i64> {
    let text = text.trim();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let value = if let Some(hex) = digits
        .strip_prefix('$')
        .or_else(|| digits.strip_prefix("0x"))
        .or_else(|| digits.strip_prefix("0X"))
    {
        i64::from_str_radix(hex, 16).ok()?
    } else {
        digits.parse::<i64>().ok()?
    };
    Some(if negative { -value } else { value })
}

/// The sections of an ini text, in order, keys in order: what `TIniFile`
/// reads. Sections and keys ignore case; a repeated key keeps its first
/// value; a repeated section adds to the first.
#[derive(Debug, Default)]
struct Ini {
    sections: Vec<(String, Vec<(String, String)>)>,
}

impl Ini {
    fn parse(text: &str) -> Self {
        let mut ini = Self::default();
        let mut current: Option<usize> = None;
        for line in text.lines() {
            let line = line.trim_start_matches('\u{feff}').trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                let name = name.trim();
                current = Some(
                    match ini
                        .sections
                        .iter()
                        .position(|(n, _)| n.eq_ignore_ascii_case(name))
                    {
                        Some(i) => i,
                        None => {
                            ini.sections.push((name.to_owned(), Vec::new()));
                            ini.sections.len() - 1
                        }
                    },
                );
                continue;
            }
            let (Some(i), Some((key, value))) = (current, line.split_once('=')) else {
                continue;
            };
            let keys = &mut ini.sections[i].1;
            let key = key.trim();
            if !keys.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)) {
                keys.push((key.to_owned(), value.trim().to_owned()));
            }
        }
        ini
    }
}

struct Section<'a>(&'a [(String, String)]);

impl Section<'_> {
    fn raw(&self, key: &str) -> &str {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map_or("", |(_, v)| v.as_str())
    }

    /// `TrimQuotes(ReadString(…))`.
    fn string(&self, key: &str) -> String {
        trim_quotes(self.raw(key)).to_owned()
    }

    /// `Key0`, `Key1`… up to the first empty one (at most 51).
    fn numbered(&self, key: &str, quoted: bool) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0..=50 {
            let raw = self.raw(&format!("{key}{i}"));
            let value = if quoted { trim_quotes(raw) } else { raw };
            if value.is_empty() {
                break;
            }
            out.push(value.to_owned());
        }
        out
    }

    /// `ReadBool`: `0` is false, anything else true.
    fn bool(&self, key: &str, default: bool) -> bool {
        let value = self.raw(key);
        if value.is_empty() {
            return default;
        }
        !(value.starts_with('0')
            || ["false", "no", "off"]
                .iter()
                .any(|f| value.eq_ignore_ascii_case(f)))
    }

    fn int(&self, key: &str, default: i64) -> i64 {
        parse_int(self.raw(key)).unwrap_or(default)
    }
}

/// `IDSeekRange` as upstream keeps it: empty for the default or anything
/// that is not a number.
fn normal_seek_range(text: &str) -> String {
    match parse_int(text) {
        Some(n) if n >= 0 && n as u64 != DEFAULT_SEEK_RANGE => n.to_string(),
        _ => String::new(),
    }
}

/// A value as written: quoted if reading it back would lose spaces or
/// quotes at its ends.
fn quoted(value: &str) -> String {
    let needs = value.trim() != value
        || (value.len() >= 2
            && matches!(value.as_bytes()[0], b'"' | b'\'')
            && value.as_bytes()[0] == value.as_bytes()[value.len() - 1])
        || value == "\""
        || value == "'";
    if needs {
        format!("\"{value}\"")
    } else {
        value.to_owned()
    }
}

impl MultiArcAddon {
    fn from_section(name: &str, s: &Section<'_>) -> Self {
        Self {
            name: name.to_owned(),
            archiver: s.string("Archiver"),
            description: s.string("Description"),
            id: s.string("ID"),
            id_pos: s.string("IDPos"),
            id_seek_range: normal_seek_range(s.raw("IDSeekRange")),
            extension: s.string("Extension"),
            start: s.string("Start"),
            end: s.string("End"),
            format: s.numbered("Format", true),
            list: s.string("List"),
            extract: s.string("Extract"),
            extract_without_path: s.string("ExtractWithoutPath"),
            test: s.string("Test"),
            delete: s.string("Delete"),
            add: s.string("Add"),
            add_self_extract: s.string("AddSelfExtract"),
            password_query: s.raw("PasswordQuery").to_owned(),
            ignore_strings: s.numbered("IgnoreString", false),
            ask_history: s.numbered("AskHistory", false),
            flags: MultiArcFlags::from_bits(s.int("Flags", 0)),
            size_strip_chars: s.raw("SizeStripChars").trim().to_owned(),
            form_mode: s.int("FormMode", 0) as i32,
            enabled: s.bool("Enabled", true),
            output: s.bool("Output", false),
            debug: s.bool("Debug", false),
            fallback_archivers: s.raw("FallBackArchivers").to_owned(),
        }
    }

    fn write_section(&self, out: &mut String) {
        let _ = writeln!(out, "[{}]", self.name);
        let mut put = |key: &str, value: &str| {
            let _ = writeln!(out, "{key}={value}");
        };
        put("Archiver", &quoted(&self.archiver));
        put("Description", &quoted(&self.description));
        put("ID", &quoted(&self.id));
        put("IDPos", &quoted(&self.id_pos));
        put("IDSeekRange", &normal_seek_range(&self.id_seek_range));
        put("Extension", &quoted(&self.extension));
        put("Start", &quoted(&self.start));
        put("End", &quoted(&self.end));
        for (i, format) in self.format.iter().enumerate() {
            put(&format!("Format{i}"), &quoted(format));
        }
        put("List", &quoted(&self.list));
        put("Extract", &quoted(&self.extract));
        put("ExtractWithoutPath", &quoted(&self.extract_without_path));
        put("Test", &quoted(&self.test));
        put("Delete", &quoted(&self.delete));
        put("Add", &quoted(&self.add));
        put("AddSelfExtract", &quoted(&self.add_self_extract));
        put("PasswordQuery", &self.password_query);
        for (i, ignore) in self.ignore_strings.iter().enumerate() {
            put(&format!("IgnoreString{i}"), ignore);
        }
        for (i, history) in self.ask_history.iter().enumerate() {
            put(&format!("AskHistory{i}"), history);
        }
        put("Flags", &self.flags.bits().to_string());
        put("SizeStripChars", &self.size_strip_chars);
        put("FormMode", &self.form_mode.to_string());
        put("Enabled", if self.enabled { "1" } else { "0" });
        put("Output", if self.output { "1" } else { "0" });
        put("Debug", if self.debug { "1" } else { "0" });
        if !self.fallback_archivers.is_empty() {
            put("FallBackArchivers", &self.fallback_archivers);
        }
    }

    /// The extensions as a mask list (`*.7z,*.cab`), upstream
    /// `SetExtension`. Spaces around the extensions do not count.
    pub fn masks(&self) -> MaskList {
        let masks: Vec<String> = self
            .extension
            .split(',')
            .map(str::trim)
            .filter(|ext| !ext.is_empty())
            .map(|ext| format!("*.{ext}"))
            .collect();
        if masks.is_empty() {
            // `MaskList::new("")` would match everything.
            return MaskList::new("|*");
        }
        MaskList::new(&masks.join(","))
    }

    /// Whether a file called `name` has one of the extensions (upstream
    /// `Matches`).
    pub fn matches_name(&self, name: &OsStr) -> bool {
        self.masks().matches(&name.to_string_lossy())
    }

    /// Whether `ext` (without the dot) is one of the extensions (upstream
    /// `MatchesMaskList(ArchiveType, FExtension)`).
    pub fn matches_type(&self, ext: &str) -> bool {
        let masks: Vec<&str> = self.extension.split(',').map(str::trim).collect();
        MaskList::new(&masks.join(",")).matches(ext) && !self.extension.trim().is_empty()
    }

    /// Whether the contents of `archive` show a signature (`ID` at `IDPos`)
    /// of this addon (upstream `CanYouHandleThisFile`). `false` without
    /// an `ID`.
    pub fn matches_signature(&self, archive: &Path) -> io::Result<bool> {
        detect::matches(self, archive)
    }

    /// Whether archives of this kind are opened with Enter (not
    /// [`MultiArcFlags::hide`]).
    pub fn opens_on_enter(&self) -> bool {
        !self.flags.hide
    }

    /// `Archiver` and then the `FallBackArchivers`: the first that is a file
    /// (a path) or on the `PATH` (a name), with `$VAR`s replaced (upstream
    /// `AutoConfigure`, done here whenever a command runs). `%COMMANDER_PATH%`
    /// and the like are the caller's to replace beforehand.
    pub fn resolve_archiver(&self) -> Result<PathBuf, MultiArcError> {
        let candidates: Vec<&str> = std::iter::once(self.archiver.as_str())
            .chain(self.fallback_archivers.split(','))
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        for candidate in &candidates {
            if let Some(found) = find_program(&expand_env(candidate)) {
                return Ok(found);
            }
        }
        Err(MultiArcError::ProgramNotFound {
            addon: self.name.clone(),
            programs: candidates.join(", "),
        })
    }
}

/// Upstream `mbExpandEnvironmentStrings`: `$NAME`, on Windows `%NAME%`, is
/// replaced by the variable's value. The longest name that is set wins (upstream
/// goes through the environment in its order); `$NAME` of a variable that
/// is not set stays.
pub fn expand_env(text: &str) -> std::ffi::OsString {
    let lookup = |name: &str| std::env::var_os(name);
    if cfg!(windows) {
        expand_percent(text, &lookup)
    } else {
        expand_env_with(text, &lookup)
    }
}

/// `%NAME%`; what is not set stays, as Windows has it.
fn expand_percent(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> std::ffi::OsString {
    let mut out = std::ffi::OsString::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('%') {
        out.push(before);
        let found = after
            .split_once('%')
            .and_then(|(name, after)| lookup(name).map(|value| (value, after)));
        match found {
            Some((value, after)) => {
                out.push(value);
                rest = after;
            }
            None => {
                out.push("%");
                rest = after;
            }
        }
    }
    out.push(rest);
    out
}

/// [`expand_env`] with variables from `lookup`.
pub fn expand_env_with(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> std::ffi::OsString {
    let mut out = std::ffi::OsString::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push(&rest[..at]);
        let after = &rest[at + 1..];
        let len = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        let found = (1..=len)
            .rev()
            .find_map(|n| lookup(&after[..n]).map(|value| (n, value)));
        match found {
            Some((n, value)) => {
                out.push(value);
                rest = &after[n..];
            }
            None => {
                out.push("$");
                rest = after;
            }
        }
    }
    out.push(rest);
    out
}

/// A program: `path` if it holds a `/` and is an executable file, else the
/// first executable of that name on the `PATH`. The installers of archivers
/// for Windows leave the `PATH` alone, so there their usual folders count
/// too.
pub fn find_program(program: &OsStr) -> Option<PathBuf> {
    let found = dc_core::host::which(program);
    #[cfg(windows)]
    let found = found.or_else(|| {
        if Path::new(program).components().count() != 1 {
            return None;
        }
        let roots = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(|name| std::env::var_os(name).map(PathBuf::from))
            .chain(std::env::var_os("LOCALAPPDATA").map(|dir| Path::new(&dir).join("Programs")));
        roots
            .flat_map(|root| ["7-Zip", "7-Zip-Zstandard", "WinRAR"].map(|dir| root.join(dir)))
            .find_map(|dir| dc_core::host::which(dir.join(program).as_os_str()))
    });
    found
}

impl MultiArcList {
    /// Reads the text of a `multiarc.ini`.
    pub fn parse(text: &str) -> Self {
        let ini = Ini::parse(text);
        let mut list = Self::default();
        for (name, keys) in &ini.sections {
            let section = Section(keys);
            if name.eq_ignore_ascii_case("MultiArc") {
                list.first_time = section.bool("FirstTime", true);
                continue;
            }
            list.addons
                .push(MultiArcAddon::from_section(name, &section));
        }
        list
    }

    /// The shipped defaults ([`DEFAULT_INI`]).
    pub fn defaults() -> Self {
        // 7-Zip lists names in the console's code page, with `_` for what
        // that lacks.
        #[cfg(windows)]
        let text = &DEFAULT_INI.replace("List=%P -r0 l ", "List=%P -r0 -sccUTF-8 l ");
        #[cfg(not(windows))]
        let text = DEFAULT_INI;
        Self::parse(text)
    }

    /// Reads `path`.
    pub fn load(path: &Path) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        Ok(Self::parse(&String::from_utf8_lossy(&bytes)))
    }

    /// The text of the file (upstream `SaveToFile`, which also clears
    /// `FirstTime`).
    pub fn to_ini(&self) -> String {
        let mut out = String::new();
        for addon in &self.addons {
            addon.write_section(&mut out);
            out.push('\n');
        }
        out.push_str("[MultiArc]\nFirstTime=0\n");
        out
    }

    /// Writes [`Self::to_ini`] to `path`, through a temporary file next to
    /// it.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
        let dir = dir.unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        io::Write::write_all(&mut file, self.to_ini().as_bytes())?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    /// Upstream `AutoConfigure`, done on the first start: an addon is
    /// enabled if its program (or a fallback) is found, and then names it by
    /// its full path; else it is disabled.
    pub fn auto_configure(&mut self) {
        for addon in &mut self.addons {
            match addon.resolve_archiver() {
                Ok(found) => {
                    addon.archiver = found.to_string_lossy().into_owned();
                    addon.enabled = true;
                }
                Err(_) => addon.enabled = false,
            }
        }
    }

    /// The first enabled addon for a file called `name`, by extension
    /// (upstream `CreateByArchiveName`); hidden ones only with
    /// `include_hidden`.
    pub fn find_by_name(&self, name: &OsStr, include_hidden: bool) -> Option<&MultiArcAddon> {
        self.addons.iter().find(|addon| {
            addon.enabled && (include_hidden || !addon.flags.hide) && addon.matches_name(name)
        })
    }

    /// The first enabled addon for the extension `ext` (upstream
    /// `CreateByArchiveType`, for packing into a new archive).
    pub fn find_by_type(&self, ext: &str, include_hidden: bool) -> Option<&MultiArcAddon> {
        self.addons.iter().find(|addon| {
            addon.enabled && (include_hidden || !addon.flags.hide) && addon.matches_type(ext)
        })
    }

    /// The first enabled addon whose signature is in `archive`, or, for one
    /// whose signature is not, that has its extension (upstream
    /// `CreateByArchiveSign`). Reads the file: not for the UI thread.
    pub fn find_by_signature(&self, archive: &Path) -> io::Result<Option<&MultiArcAddon>> {
        let name = archive.file_name().unwrap_or_default();
        for addon in self.addons.iter().filter(|a| a.enabled) {
            let found = (!addon.id.is_empty() && addon.matches_signature(archive)?)
                || addon.matches_name(name);
            if found {
                tracing::debug!(addon = addon.name, archive = %archive.display(), "multiarc addon");
                return Ok(Some(addon));
            }
        }
        Ok(None)
    }

    /// Whether an enabled addon, hidden or not, takes files called `name`
    /// (upstream `CheckAddonByName`).
    pub fn has_addon_for(&self, name: &OsStr) -> bool {
        self.find_by_name(name, true).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn shipped_defaults() {
        let list = MultiArcList::defaults();
        let names: Vec<&str> = list.addons.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["7Z", "7Z (ro)", "ACE", "ARJ", "ZPAQ", "FreeArc"]);
        assert!(list.first_time);
        assert!(list.addons.iter().all(|a| !a.enabled));
        let seven = &list.addons[0];
        assert_eq!(seven.archiver, "7zz");
        assert_eq!(seven.fallback_archivers, "7zzs,7za,7z");
        assert_eq!(seven.id, "37 7A BC AF 27 1C");
        assert_eq!(seven.id_pos, "0");
        assert_eq!(seven.start, "^-------------------");
        assert_eq!(
            seven.format,
            ["yyyy tt dd hh mm ss aaaaa zzzzzzzzzzzz pppppppppppp  n+"]
        );
        assert_eq!(
            seven.list,
            if cfg!(windows) {
                "%P -r0 -sccUTF-8 l {-p%W} %AQ"
            } else {
                "%P -r0 l {-p%W} %AQ"
            }
        );
        assert_eq!(seven.password_query, "Enter password");
        assert_eq!(seven.form_mode, 8);
        let arj = &list.addons[3];
        assert_eq!(arj.format.len(), 4);
        assert_eq!(arj.format[2], "?");
        let zpaq = &list.addons[4];
        assert_eq!(zpaq.id_seek_range, "0");
        assert_eq!(zpaq.start, "");
        assert_eq!(zpaq.extract_without_path, "");
        let free_arc = &list.addons[5];
        assert_eq!(free_arc.id_pos, "0, -38, -39, -40, <SeekID>");
        assert_eq!(free_arc.id_seek_range, "");
        // The ACE format holds box-drawing characters.
        assert!(list.addons[2].format[0].contains('│'));
    }

    #[test]
    fn round_trip_of_the_defaults() {
        let list = MultiArcList::defaults();
        let text = list.to_ini();
        let again = MultiArcList::parse(&text);
        assert!(!again.first_time);
        assert_eq!(again.addons, list.addons);
        assert_eq!(again.to_ini(), text);
    }

    #[test]
    fn save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/multiarc.ini");
        let mut list = MultiArcList::defaults();
        list.addons[0].enabled = true;
        list.addons[0].format.push("  spaced  ".into());
        list.save(&path).unwrap();
        let loaded = MultiArcList::load(&path).unwrap();
        assert_eq!(loaded.addons, list.addons);
        assert_eq!(loaded.addons[0].format[1], "  spaced  ");
    }

    #[test]
    fn edge_cases() {
        let text = "\u{feff}; a comment\n# another\n[one]\nARCHIVER = \"/opt/my arc/x\"\n\
            description='single'\nformat0=n+\nFormat1=\"  z+  \"\nFormat3=gap\n\
            Extension = 7z, zip ,TAR\nIDSeekRange=abc\nFlags=6\nFormMode=$0C\n\
            Enabled=\nOutput=1\nDebug=false\nIgnoreString0=\"kept\"\nIgnoreString1=x\n\
            SizeStripChars= ,. \nkey without value\nList=first\nlist=second\n\
            [MULTIARC]\nFirstTime=0\n[two]\nEnabled=0\n";
        let list = MultiArcList::parse(text);
        assert!(!list.first_time);
        assert_eq!(list.addons.len(), 2);
        let one = &list.addons[0];
        assert_eq!(one.archiver, "/opt/my arc/x");
        assert_eq!(one.description, "single");
        // Numbered keys stop at the first gap.
        assert_eq!(one.format, ["n+", "  z+  "]);
        assert_eq!(one.id_seek_range, "");
        assert!(one.flags.hide && one.flags.fix_dir_attr && !one.flags.file_name_list);
        assert_eq!(one.flags.bits(), 6);
        assert_eq!(one.form_mode, 12);
        // Missing keys: upstream's defaults.
        assert!(one.enabled);
        assert!(one.output);
        assert!(!one.debug);
        assert_eq!(one.ignore_strings, ["\"kept\"", "x"]);
        assert_eq!(one.size_strip_chars, ",.");
        assert_eq!(one.list, "first");
        assert!(one.matches_name(OsStr::new("a.ZIP")));
        assert!(one.matches_name(OsStr::new("b.tar")));
        assert!(one.matches_name(OsStr::new("c.7z")));
        assert!(!one.matches_name(OsStr::new("d.rar")));
        assert!(one.matches_type("zip"));
        let two = &list.addons[1];
        assert!(!two.enabled);
        assert!(two.format.is_empty());
        assert!(!two.matches_name(OsStr::new("anything.x")));
    }

    #[test]
    fn finding_addons() {
        let mut list = MultiArcList::parse(
            "[a]\nExtension=x\nEnabled=0\n[b]\nExtension=x,y\nFlags=2\n[c]\nExtension=x,y,z\n",
        );
        let found = |list: &MultiArcList, name: &str, hidden| {
            list.find_by_name(OsStr::new(name), hidden)
                .map(|a| a.name.clone())
        };
        assert_eq!(found(&list, "f.x", false).as_deref(), Some("c"));
        assert_eq!(found(&list, "f.x", true).as_deref(), Some("b"));
        assert_eq!(found(&list, "f.w", true), None);
        assert!(list.has_addon_for(OsStr::new("f.y")));
        list.addons[0].enabled = true;
        assert_eq!(found(&list, "f.x", false).as_deref(), Some("a"));
        assert_eq!(list.find_by_type("z", false).unwrap().name, "c");
    }

    #[test]
    fn environment_variables() {
        let lookup = |name: &str| match name {
            "HOME" => Some(OsString::from("/home/u")),
            "HOMEDIR" => Some(OsString::from("/h")),
            "X_1" => Some(OsString::from("one")),
            _ => None,
        };
        let expand = |s| expand_env_with(s, &lookup).into_string().unwrap();
        assert_eq!(expand("$HOME/bin/7z"), "/home/u/bin/7z");
        assert_eq!(expand("$HOMEDIR/7z"), "/h/7z");
        assert_eq!(expand("$HOMEX"), "/home/uX");
        assert_eq!(expand("$NOPE/$X_1$"), "$NOPE/one$");
        assert_eq!(expand("plain"), "plain");
        let expand = |s| expand_percent(s, &lookup).into_string().unwrap();
        assert_eq!(expand(r"%HOME%\bin"), r"/home/u\bin");
        assert_eq!(expand("%NOPE% %X_1% 5%"), "%NOPE% one 5%");
    }

    #[cfg(unix)]
    #[test]
    fn programs_on_the_path() {
        let mut addon = MultiArcAddon {
            name: "t".into(),
            archiver: "surely-not-a-program-dblcmdr".into(),
            fallback_archivers: " also-not-there , sh".into(),
            ..MultiArcAddon::default()
        };
        let found = addon.resolve_archiver().unwrap();
        assert!(found.is_absolute() && found.ends_with("sh"), "{found:?}");
        addon.fallback_archivers.clear();
        let err = addon.resolve_archiver().unwrap_err().to_string();
        assert!(err.contains("surely-not-a-program-dblcmdr"), "{err}");
        addon.archiver = "/bin/sh".into();
        assert_eq!(addon.resolve_archiver().unwrap(), Path::new("/bin/sh"));
        addon.archiver = "/nonexistent/sh".into();
        assert!(addon.resolve_archiver().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn auto_configure_enables_what_is_installed() {
        let mut list = MultiArcList::parse(
            "[yes]\nArchiver=nothing-like-this\nFallBackArchivers=sh\nEnabled=0\n\
             [no]\nArchiver=nothing-like-this\nEnabled=1\n",
        );
        list.auto_configure();
        assert!(list.addons[0].enabled);
        assert!(Path::new(&list.addons[0].archiver).is_absolute());
        assert!(!list.addons[1].enabled);
    }
}
