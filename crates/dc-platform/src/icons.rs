// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File icons from the desktop's icon theme (freedesktop Icon Theme
//! Specification; upstream `TPixMapManager`,
//! `doublecmd/src/platform/upixmapmanager.pas`, which also asks the theme
//! by MIME type).
//!
//! Lookups touch the file system: run them on worker threads and cache
//! the results ([`IconTheme`] caches by icon name).

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum DirType {
    Fixed,
    Scalable { min: u32, max: u32 },
    Threshold { threshold: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ThemeDir {
    path: String,
    size: u32,
    scale: u32,
    kind: DirType,
}

#[derive(Clone, Debug, Default)]
struct Theme {
    /// Base directories that hold this theme (`/usr/share/icons/Yaru`, …).
    roots: Vec<PathBuf>,
    dirs: Vec<ThemeDir>,
}

/// Parses `index.theme`: the directory list and the inherited themes.
fn parse_index(text: &str) -> (Vec<ThemeDir>, Vec<String>) {
    let mut groups: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_owned();
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            groups
                .entry(group.clone())
                .or_default()
                .insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    let main = groups.get("Icon Theme").cloned().unwrap_or_default();
    let list = |key: &str| -> Vec<String> {
        main.get(key)
            .map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut names = list("Directories");
    names.extend(list("ScaledDirectories"));
    let dirs = names
        .into_iter()
        .filter_map(|name| {
            let g = groups.get(&name)?;
            let num = |key: &str| g.get(key).and_then(|v| v.parse::<u32>().ok());
            let size = num("Size")?;
            let kind = match g.get("Type").map(String::as_str) {
                Some("Fixed") => DirType::Fixed,
                Some("Scalable") => DirType::Scalable {
                    min: num("MinSize").unwrap_or(size),
                    max: num("MaxSize").unwrap_or(size),
                },
                _ => DirType::Threshold {
                    threshold: num("Threshold").unwrap_or(2),
                },
            };
            Some(ThemeDir {
                path: name,
                size,
                scale: num("Scale").unwrap_or(1),
                kind,
            })
        })
        .collect();
    (dirs, list("Inherits"))
}

/// Spec `DirectoryMatchesSize`.
fn matches_size(dir: &ThemeDir, size: u32, scale: u32) -> bool {
    if dir.scale != scale {
        return false;
    }
    match dir.kind {
        DirType::Fixed => dir.size == size,
        DirType::Scalable { min, max } => (min..=max).contains(&size),
        DirType::Threshold { threshold } => {
            dir.size.saturating_sub(threshold) <= size && size <= dir.size + threshold
        }
    }
}

/// Spec `DirectorySizeDistance` (in device pixels).
fn size_distance(dir: &ThemeDir, size: u32, scale: u32) -> u32 {
    let target = size * scale;
    let (low, high) = match dir.kind {
        DirType::Fixed => (dir.size * dir.scale, dir.size * dir.scale),
        DirType::Scalable { min, max } => (min * dir.scale, max * dir.scale),
        DirType::Threshold { threshold } => (
            dir.size.saturating_sub(threshold) * dir.scale,
            (dir.size + threshold) * dir.scale,
        ),
    };
    if target < low {
        low - target
    } else {
        target.saturating_sub(high)
    }
}

fn icon_base_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        dirs.push(PathBuf::from(&home).join(".icons"));
    }
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    dirs.extend(data_home.map(|d| d.join("icons")));
    let system = std::env::var_os("XDG_DATA_DIRS")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(std::env::split_paths(&system).map(|d| d.join("icons")));
    dirs.push(PathBuf::from("/usr/share/pixmaps"));
    dirs
}

/// The desktop's icon theme: GNOME's setting, then GTK's settings file,
/// then Adwaita.
pub fn current_theme_name() -> String {
    let mut gsettings = Command::new("gsettings");
    gsettings.args(["get", "org.gnome.desktop.interface", "icon-theme"]);
    if let Ok(output) = dc_core::host::command(gsettings, dc_core::host::Lifetime::Ours).output()
        && output.status.success()
    {
        let name = String::from_utf8_lossy(&output.stdout)
            .trim()
            .trim_matches('\'')
            .to_owned();
        if !name.is_empty() {
            return name;
        }
    }
    let gtk =
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/gtk-3.0/settings.ini"));
    if let Some(text) = gtk.and_then(|p| fs::read_to_string(p).ok()) {
        for line in text.lines() {
            if let Some((key, value)) = line.split_once('=')
                && key.trim() == "gtk-icon-theme-name"
            {
                return value.trim().trim_matches('"').to_owned();
            }
        }
    }
    "Adwaita".to_owned()
}

/// An icon theme with its inherited themes, and a cache of lookups.
pub struct IconTheme {
    chain: Vec<Theme>,
    bases: Vec<PathBuf>,
    cache: Mutex<HashMap<(String, u32, u32), Option<PathBuf>>>,
}

impl IconTheme {
    /// Loads `name` and the themes it inherits, ending with `hicolor`.
    pub fn load(name: &str) -> Self {
        let bases = icon_base_dirs();
        let mut chain = Vec::new();
        let mut queue = vec![name.to_owned()];
        let mut seen = Vec::new();
        while let Some(theme) = queue.pop() {
            if seen.contains(&theme) {
                continue;
            }
            seen.push(theme.clone());
            let roots: Vec<PathBuf> = bases
                .iter()
                .map(|b| b.join(&theme))
                .filter(|p| p.is_dir())
                .collect();
            let index = roots
                .iter()
                .find_map(|r| fs::read_to_string(r.join("index.theme")).ok());
            let Some(index) = index else { continue };
            let (dirs, inherits) = parse_index(&index);
            // Depth first, in order: push in reverse.
            for parent in inherits.iter().rev() {
                queue.push(parent.clone());
            }
            chain.push(Theme { roots, dirs });
        }
        if !seen.iter().any(|t| t == "hicolor") {
            let roots: Vec<PathBuf> = bases
                .iter()
                .map(|b| b.join("hicolor"))
                .filter(|p| p.is_dir())
                .collect();
            if let Some(index) = roots
                .iter()
                .find_map(|r| fs::read_to_string(r.join("index.theme")).ok())
            {
                let (dirs, _) = parse_index(&index);
                chain.push(Theme { roots, dirs });
            }
        }
        Self {
            chain,
            bases,
            cache: Mutex::default(),
        }
    }

    /// The process-wide theme of the desktop (loaded on first use).
    pub fn system() -> &'static Self {
        static THEME: OnceLock<IconTheme> = OnceLock::new();
        THEME.get_or_init(|| Self::load(&current_theme_name()))
    }

    /// The file for icon `name` at `size` logical pixels and `scale`.
    pub fn lookup(&self, name: &str, size: u32, scale: u32) -> Option<PathBuf> {
        let key = (name.to_owned(), size, scale);
        if let Some(hit) = self.cache.lock().ok()?.get(&key) {
            return hit.clone();
        }
        let found = self
            .chain
            .iter()
            .find_map(|theme| lookup_in(theme, name, size, scale))
            .or_else(|| {
                // Unthemed icons (spec fallback).
                self.bases.iter().find_map(|base| {
                    ["png", "svg", "xpm"]
                        .iter()
                        .map(|ext| base.join(format!("{name}.{ext}")))
                        .find(|p| p.is_file())
                })
            });
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(key, found.clone());
        }
        found
    }

    /// The first of `names` the theme has.
    pub fn lookup_any(&self, names: &[String], size: u32, scale: u32) -> Option<PathBuf> {
        names.iter().find_map(|name| self.lookup(name, size, scale))
    }
}

fn lookup_in(theme: &Theme, name: &str, size: u32, scale: u32) -> Option<PathBuf> {
    // GPUI draws png and svg; xpm is left out.
    const EXTS: [&str; 2] = ["png", "svg"];
    for dir in theme.dirs.iter().filter(|d| matches_size(d, size, scale)) {
        for root in &theme.roots {
            for ext in EXTS {
                let path = root.join(&dir.path).join(format!("{name}.{ext}"));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    let mut best: Option<(u32, PathBuf)> = None;
    for dir in &theme.dirs {
        let distance = size_distance(dir, size, scale);
        if best.as_ref().is_some_and(|(d, _)| *d <= distance) {
            continue;
        }
        for root in &theme.roots {
            for ext in EXTS {
                let path = root.join(&dir.path).join(format!("{name}.{ext}"));
                if path.is_file() {
                    best = Some((distance, path));
                }
            }
        }
    }
    best.map(|(_, path)| path)
}

fn generic_icons() -> &'static HashMap<String, String> {
    static MAP: OnceLock<HashMap<String, String>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = HashMap::new();
        for dir in std::env::split_paths(
            &std::env::var_os("XDG_DATA_DIRS")
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| "/usr/local/share:/usr/share".into()),
        ) {
            if let Ok(text) = fs::read_to_string(dir.join("mime/generic-icons")) {
                for line in text.lines() {
                    if let Some((mime, icon)) = line.split_once(':') {
                        map.entry(mime.to_owned())
                            .or_insert_with(|| icon.to_owned());
                    }
                }
            }
        }
        map
    })
}

/// Icon names to try for a MIME type, most specific first (spec and
/// shared-mime-info `generic-icons`).
pub fn icon_names_for_mime(mime: &str) -> Vec<String> {
    if mime == "inode/directory" {
        return vec!["folder".into()];
    }
    let mut names = vec![mime.replace('/', "-")];
    if let Some(generic) = generic_icons().get(mime) {
        names.push(generic.clone());
    }
    if let Some((media, _)) = mime.split_once('/') {
        names.push(format!("{media}-x-generic"));
    }
    names.push("text-x-generic".into());
    names
}

/// The icon file for a MIME type.
pub fn icon_for_mime(mime: &str, size: u32, scale: u32) -> Option<PathBuf> {
    IconTheme::system().lookup_any(&icon_names_for_mime(mime), size, scale)
}

/// Turns premultiplied RGBA (what macOS and Windows draw) into plain RGBA.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn unmultiply(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 || alpha == 255 {
            continue;
        }
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

/// For tests: a theme rooted somewhere else.
#[doc(hidden)]
pub fn load_from(base: &Path, name: &str) -> IconTheme {
    let mut theme = IconTheme {
        chain: Vec::new(),
        bases: vec![base.to_owned()],
        cache: Mutex::default(),
    };
    let root = base.join(name);
    if let Ok(index) = fs::read_to_string(root.join("index.theme")) {
        let (dirs, _) = parse_index(&index);
        theme.chain.push(Theme {
            roots: vec![root],
            dirs,
        });
    }
    theme
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = "[Icon Theme]\nName=T\nInherits=hicolor\nDirectories=16x16/mimetypes,16x16@2x/mimetypes,scalable/mimetypes\n\n[16x16/mimetypes]\nSize=16\nType=Fixed\n\n[16x16@2x/mimetypes]\nSize=16\nScale=2\nType=Fixed\n\n[scalable/mimetypes]\nSize=16\nMinSize=8\nMaxSize=512\nType=Scalable\n";

    #[test]
    fn index_parsing() {
        let (dirs, inherits) = parse_index(INDEX);
        assert_eq!(inherits, ["hicolor"]);
        assert_eq!(dirs.len(), 3);
        assert_eq!(dirs[1].scale, 2);
        assert!(matches_size(&dirs[2], 32, 1));
        assert!(!matches_size(&dirs[0], 32, 1));
        assert_eq!(size_distance(&dirs[0], 32, 1), 16);
    }

    #[test]
    fn unmultiplied_pixels() {
        let mut pixels = [
            [0, 0, 0, 0],
            [10, 20, 30, 255],
            [64, 128, 0, 128],
            [9, 9, 9, 3],
        ]
        .concat();
        unmultiply(&mut pixels);
        assert_eq!(pixels[..8], [0, 0, 0, 0, 10, 20, 30, 255]);
        assert_eq!(pixels[8..12], [128, 255, 0, 128]);
        assert_eq!(pixels[12..], [255, 255, 255, 3]);
    }

    #[test]
    fn lookup_prefers_exact_scale_then_nearest() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("T");
        for dir in [
            "16x16/mimetypes",
            "16x16@2x/mimetypes",
            "scalable/mimetypes",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("index.theme"), INDEX).unwrap();
        fs::write(root.join("16x16/mimetypes/text-plain.png"), b"").unwrap();
        fs::write(root.join("16x16@2x/mimetypes/text-plain.png"), b"").unwrap();
        fs::write(root.join("scalable/mimetypes/image-png.svg"), b"").unwrap();
        let theme = load_from(base.path(), "T");
        assert!(
            theme
                .lookup("text-plain", 16, 2)
                .unwrap()
                .ends_with("16x16@2x/mimetypes/text-plain.png")
        );
        assert!(
            theme
                .lookup("text-plain", 16, 1)
                .unwrap()
                .ends_with("16x16/mimetypes/text-plain.png")
        );
        assert!(
            theme
                .lookup("image-png", 16, 2)
                .unwrap()
                .ends_with("image-png.svg")
        );
        assert!(theme.lookup("missing", 16, 1).is_none());
        let names = ["missing".to_owned(), "text-plain".to_owned()];
        assert!(theme.lookup_any(&names, 16, 1).is_some());
    }

    #[test]
    fn names_for_mime() {
        assert_eq!(icon_names_for_mime("inode/directory"), ["folder"]);
        let names = icon_names_for_mime("text/x-csrc");
        assert_eq!(names[0], "text-x-csrc");
        assert!(names.contains(&"text-x-generic".to_owned()));
    }
}
