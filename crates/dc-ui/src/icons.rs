// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File icons for the rows, from the desktop's icon theme
//! (`dc_platform::icons`). Lookups touch the disk, so they run on the
//! background executor; until one is done the row draws without an icon.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::SystemTime,
};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use dc_platform::{apps, icons::icon_for_mime};
use gpui::{AppContext as _, Context, Global, Styled as _, StyledImage as _, px};

/// Icon size in logical pixels.
pub const ICON_SIZE: u32 = 16;

/// How many icons found by content are kept before starting over.
const MAX_BY_CONTENT: usize = 4096;

/// What a name says about its icon.
#[derive(Clone)]
struct ByName {
    icon: Option<RowIcon>,
    /// The name says nothing about the type: look into the file.
    unknown: bool,
}

/// An icon to draw.
#[derive(Clone)]
pub enum RowIcon {
    /// A file of the icon theme.
    Theme(Arc<PathBuf>),
    /// A picture from a file system plugin or from the system.
    Picture(Arc<gpui::RenderImage>),
}

impl RowIcon {
    /// The element, `size` logical pixels wide and high.
    pub fn draw(self, size: f32) -> gpui::Img {
        match self {
            Self::Theme(path) => gpui::img(path.as_ref().clone()),
            Self::Picture(image) => gpui::img(image).object_fit(gpui::ObjectFit::Contain),
        }
        .size(px(size))
    }
}

/// A file whose content decides its icon; a changed file is another one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Resolved icons by key (see [`key`]), size and scale, and those of files with
/// an unknown name by file.
#[derive(Default)]
pub struct Icons {
    found: HashMap<(String, u32, u32), ByName>,
    pending: HashSet<(String, u32, u32)>,
    by_content: HashMap<(Content, u32, u32), Option<RowIcon>>,
    reading: HashSet<(Content, u32, u32)>,
}

impl Global for Icons {}

/// The cache key for a file: its lowercased extension, or its whole name
/// when it has none (`Makefile`); directories share one key, but on macOS
/// those with an extension may be programs or documents.
pub fn key(name: &str, ext: &str, is_dir: bool) -> String {
    if is_dir {
        format!("/{}", bundle_ext(name).to_lowercase())
    } else if ext.is_empty() {
        format!("={}", name.to_lowercase())
    } else {
        format!(".{}", ext.to_lowercase())
    }
}

/// The extension of a folder where that means something (macOS bundles
/// such as `Safari.app`), else nothing.
fn bundle_ext(name: &str) -> &str {
    if cfg!(target_os = "macos") {
        let ext = std::path::Path::new(name).extension();
        ext.and_then(|ext| ext.to_str()).unwrap_or("")
    } else {
        ""
    }
}

/// Kinds of files on Windows of which each has an icon of its own.
#[cfg(any(target_os = "macos", target_os = "windows"))]
const OWN_ICON: &[&str] = &[
    "exe",
    "lnk",
    "url",
    "ico",
    "cur",
    "ani",
    "scr",
    "msc",
    "cpl",
    "appref-ms",
    "library-ms",
];

/// Looks up the icon for a name in the desktop's icon theme. Blocking.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn find_by_name(name: &str, _ext: &str, is_dir: bool, (size, scale): (u32, u32)) -> ByName {
    let mime = apps::mime_for_name(name, is_dir);
    ByName {
        icon: icon_for_mime(&mime, size, scale).map(|path| RowIcon::Theme(Arc::new(path))),
        unknown: mime == apps::UNKNOWN_MIME,
    }
}

/// The same for a file by its content. Blocking.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn find_by_content(path: &std::path::Path, (size, scale): (u32, u32)) -> Option<RowIcon> {
    icon_for_mime(&apps::mime_for_file(path), size, scale)
        .map(|path| RowIcon::Theme(Arc::new(path)))
}

/// Asks the system for the icon of a kind of file. Blocking.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn find_by_name(name: &str, ext: &str, is_dir: bool, (size, scale): (u32, u32)) -> ByName {
    ByName {
        icon: dc_platform::system_icons::for_type(ext, is_dir, size * scale).map(picture),
        // Programs, and bundles with an icon of their own.
        unknown: if is_dir {
            !bundle_ext(name).is_empty()
        } else if cfg!(windows) {
            OWN_ICON.iter().any(|own| ext.eq_ignore_ascii_case(own))
        } else {
            ext.is_empty()
        },
    }
}

/// Asks the system for the icon of one file. Blocking.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn find_by_content(path: &std::path::Path, (size, scale): (u32, u32)) -> Option<RowIcon> {
    dc_platform::system_icons::for_file(path, size * scale).map(picture)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn picture(image: image::RgbaImage) -> RowIcon {
    RowIcon::Picture(crate::thumbs::picture(image).image)
}

/// The icon for `name` in `size` logical pixels at `scale`, or `None` while it is being looked up (the view
/// is notified when it is there). If the name says nothing about the type,
/// the file's `content` is looked at, and the generic icon shown meanwhile;
/// `content` gives `None` for files that cannot be read in place.
pub fn icon<V: 'static>(
    name: &str,
    ext: &str,
    is_dir: bool,
    (size, scale): (u32, u32),
    content: impl FnOnce() -> Option<Content>,
    cx: &mut Context<V>,
) -> Option<RowIcon> {
    let key = (key(name, ext, is_dir), size, scale);
    if !cx.has_global::<Icons>() {
        cx.set_global(Icons::default());
    }
    let icons = cx.global::<Icons>();
    if let Some(found) = icons.found.get(&key) {
        let found = found.clone();
        return match found.unknown.then(content).flatten() {
            Some(content) => icon_by_content(content, (size, scale), found.icon, cx),
            None => found.icon,
        };
    }
    if icons.pending.contains(&key) {
        return None;
    }
    cx.global_mut::<Icons>().pending.insert(key.clone());
    let (name, ext) = (name.to_owned(), ext.to_owned());
    let lookup =
        cx.background_spawn(async move { find_by_name(&name, &ext, is_dir, (size, scale)) });
    cx.spawn(async move |this, cx| {
        let found = lookup.await;
        this.update(cx, |_, cx| {
            let icons = cx.global_mut::<Icons>();
            icons.pending.remove(&key);
            icons.found.insert(key, found);
            cx.notify();
        })
        .ok();
    })
    .detach();
    None
}

fn icon_by_content<V: 'static>(
    content: Content,
    (size, scale): (u32, u32),
    generic: Option<RowIcon>,
    cx: &mut Context<V>,
) -> Option<RowIcon> {
    let key = (content, size, scale);
    let icons = cx.global_mut::<Icons>();
    if let Some(found) = icons.by_content.get(&key) {
        return found.clone();
    }
    if !icons.reading.insert(key.clone()) {
        return generic;
    }
    let path = key.0.path.clone();
    let lookup = crate::location::probe(move || find_by_content(&path, (size, scale)));
    cx.spawn(async move |this, cx| {
        let icon = lookup.await;
        this.update(cx, |_, cx| {
            let icons = cx.global_mut::<Icons>();
            icons.reading.remove(&key);
            if icons.by_content.len() >= MAX_BY_CONTENT {
                icons.by_content.clear();
            }
            icons.by_content.insert(key, icon);
            cx.notify();
        })
        .ok();
    })
    .detach();
    generic
}

#[cfg(test)]
mod tests {
    #[test]
    fn keys() {
        assert_eq!(super::key("a.TXT", "TXT", false), ".txt");
        assert_eq!(super::key("Makefile", "", false), "=makefile");
        assert_eq!(super::key("x.d", "", true), "/");
    }
}
