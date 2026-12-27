// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! dblcmdr's own toolbar icons for `cm_*` commands: Lucide line icons (ISC,
//! copied into `assets/lucide`), coloured by kind in a light theme and in
//! one light colour in a dark one (ADR-000088). Commands without one here
//! keep Double Commander's theme icon (ADR-000051).

use std::sync::Arc;

use gpui::{Image, ImageFormat};

/// What a command is about; gives its colour in a light theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// How the panels show files.
    View,
    /// Going back and forth.
    Navigate,
    /// Marking files.
    Mark,
    /// Archives.
    Archive,
    /// Servers.
    Network,
    /// File operations.
    File,
    /// Tools and settings.
    Tool,
}

impl Kind {
    fn light_colour(self) -> &'static str {
        match self {
            Kind::View => "#2563eb",
            Kind::Navigate => "#0f766e",
            Kind::Mark => "#16a34a",
            Kind::Archive => "#d97706",
            Kind::Network => "#0891b2",
            Kind::File => "#dc2626",
            Kind::Tool => "#7c3aed",
        }
    }
}

/// The line colour of every icon in a dark theme.
const DARK_COLOUR: &str = "#d6dae2";

/// Command (lower case), Lucide icon, kind.
const ICONS: &[(&str, &str, Kind)] = &[
    ("cm_refresh", "refresh-cw", Kind::View),
    ("cm_briefview", "columns-3", Kind::View),
    ("cm_columnsview", "table-2", Kind::View),
    ("cm_thumbnailsview", "layout-grid", Kind::View),
    ("cm_flatview", "list-tree", Kind::View),
    ("cm_viewhistoryprev", "arrow-left", Kind::Navigate),
    ("cm_viewhistorynext", "arrow-right", Kind::Navigate),
    ("cm_markplus", "square-plus", Kind::Mark),
    ("cm_markminus", "square-minus", Kind::Mark),
    ("cm_markinvert", "square-split-horizontal", Kind::Mark),
    ("cm_packfiles", "package-plus", Kind::Archive),
    ("cm_extractfiles", "package-open", Kind::Archive),
    ("cm_networkconnect", "server", Kind::Network),
    ("cm_copy", "copy", Kind::File),
    ("cm_rename", "file-output", Kind::File),
    ("cm_makedir", "folder-plus", Kind::File),
    ("cm_view", "eye", Kind::File),
    ("cm_edit", "pencil", Kind::File),
    ("cm_runterm", "square-terminal", Kind::Tool),
    ("cm_options", "settings", Kind::Tool),
    ("cm_search", "search", Kind::Tool),
    ("cm_multirename", "text-cursor-input", Kind::Tool),
    ("cm_syncdirs", "folder-sync", Kind::Tool),
    ("cm_copyfullnamestoclip", "clipboard-copy", Kind::Tool),
    ("cm_comparecontents", "file-diff", Kind::Tool),
    ("cm_dirhotlist", "bookmark", Kind::Tool),
    ("cm_exit", "log-out", Kind::Tool),
    ("cm_gitfetch", "cloud-sync", Kind::Network),
    ("cm_gitpull", "arrow-down-to-line", Kind::Network),
    ("cm_gitpush", "arrow-up-from-line", Kind::Network),
    ("cm_gitstage", "circle-plus", Kind::Mark),
    ("cm_gitunstage", "circle-minus", Kind::Mark),
    ("cm_gitdiscard", "undo-2", Kind::File),
    ("cm_gitcommit", "git-commit-horizontal", Kind::Mark),
    ("cm_gitresolve", "git-merge", Kind::File),
    ("cm_gitcontinue", "play", Kind::Mark),
    ("cm_gitabort", "circle-x", Kind::File),
    ("cm_gitswitch", "git-branch", Kind::Tool),
    ("cm_gitstashsave", "archive", Kind::Archive),
    ("cm_gitstashlist", "archive-restore", Kind::Archive),
    ("cm_gitdiffhead", "git-compare", Kind::View),
    ("cm_githistory", "file-clock", Kind::View),
    ("cm_gitshowchanged", "list-checks", Kind::View),
    ("cm_gitopenversion", "folder-git-2", Kind::View),
    ("cm_gitclone", "folder-down", Kind::Network),
    // The drive bar's, no commands.
    ("drive-disk", "hard-drive", Kind::View),
    ("drive-removable", "usb", Kind::Mark),
    ("drive-network", "server", Kind::Network),
    ("drive-plugins", "list-tree", Kind::Tool),
];

/// The Lucide icons used here, by name.
const LUCIDE: &[(&str, &[u8])] = &[
    (
        "arrow-left",
        include_bytes!("../assets/lucide/arrow-left.svg"),
    ),
    (
        "arrow-right",
        include_bytes!("../assets/lucide/arrow-right.svg"),
    ),
    ("bookmark", include_bytes!("../assets/lucide/bookmark.svg")),
    (
        "clipboard-copy",
        include_bytes!("../assets/lucide/clipboard-copy.svg"),
    ),
    (
        "columns-3",
        include_bytes!("../assets/lucide/columns-3.svg"),
    ),
    ("copy", include_bytes!("../assets/lucide/copy.svg")),
    ("eye", include_bytes!("../assets/lucide/eye.svg")),
    (
        "file-diff",
        include_bytes!("../assets/lucide/file-diff.svg"),
    ),
    (
        "file-output",
        include_bytes!("../assets/lucide/file-output.svg"),
    ),
    (
        "folder-plus",
        include_bytes!("../assets/lucide/folder-plus.svg"),
    ),
    (
        "folder-sync",
        include_bytes!("../assets/lucide/folder-sync.svg"),
    ),
    (
        "hard-drive",
        include_bytes!("../assets/lucide/hard-drive.svg"),
    ),
    (
        "layout-grid",
        include_bytes!("../assets/lucide/layout-grid.svg"),
    ),
    (
        "list-tree",
        include_bytes!("../assets/lucide/list-tree.svg"),
    ),
    ("log-out", include_bytes!("../assets/lucide/log-out.svg")),
    (
        "package-open",
        include_bytes!("../assets/lucide/package-open.svg"),
    ),
    (
        "package-plus",
        include_bytes!("../assets/lucide/package-plus.svg"),
    ),
    ("pencil", include_bytes!("../assets/lucide/pencil.svg")),
    (
        "refresh-cw",
        include_bytes!("../assets/lucide/refresh-cw.svg"),
    ),
    ("search", include_bytes!("../assets/lucide/search.svg")),
    ("server", include_bytes!("../assets/lucide/server.svg")),
    ("settings", include_bytes!("../assets/lucide/settings.svg")),
    (
        "square-minus",
        include_bytes!("../assets/lucide/square-minus.svg"),
    ),
    (
        "square-plus",
        include_bytes!("../assets/lucide/square-plus.svg"),
    ),
    (
        "square-split-horizontal",
        include_bytes!("../assets/lucide/square-split-horizontal.svg"),
    ),
    (
        "square-terminal",
        include_bytes!("../assets/lucide/square-terminal.svg"),
    ),
    ("table-2", include_bytes!("../assets/lucide/table-2.svg")),
    (
        "text-cursor-input",
        include_bytes!("../assets/lucide/text-cursor-input.svg"),
    ),
    ("usb", include_bytes!("../assets/lucide/usb.svg")),
    (
        "cloud-sync",
        include_bytes!("../assets/lucide/cloud-sync.svg"),
    ),
    (
        "arrow-down-to-line",
        include_bytes!("../assets/lucide/arrow-down-to-line.svg"),
    ),
    (
        "arrow-up-from-line",
        include_bytes!("../assets/lucide/arrow-up-from-line.svg"),
    ),
    (
        "circle-plus",
        include_bytes!("../assets/lucide/circle-plus.svg"),
    ),
    (
        "circle-minus",
        include_bytes!("../assets/lucide/circle-minus.svg"),
    ),
    ("undo-2", include_bytes!("../assets/lucide/undo-2.svg")),
    (
        "git-commit-horizontal",
        include_bytes!("../assets/lucide/git-commit-horizontal.svg"),
    ),
    (
        "git-merge",
        include_bytes!("../assets/lucide/git-merge.svg"),
    ),
    ("play", include_bytes!("../assets/lucide/play.svg")),
    ("circle-x", include_bytes!("../assets/lucide/circle-x.svg")),
    (
        "git-branch",
        include_bytes!("../assets/lucide/git-branch.svg"),
    ),
    ("archive", include_bytes!("../assets/lucide/archive.svg")),
    (
        "archive-restore",
        include_bytes!("../assets/lucide/archive-restore.svg"),
    ),
    (
        "git-compare",
        include_bytes!("../assets/lucide/git-compare.svg"),
    ),
    (
        "file-clock",
        include_bytes!("../assets/lucide/file-clock.svg"),
    ),
    (
        "list-checks",
        include_bytes!("../assets/lucide/list-checks.svg"),
    ),
    (
        "folder-git-2",
        include_bytes!("../assets/lucide/folder-git-2.svg"),
    ),
    (
        "folder-down",
        include_bytes!("../assets/lucide/folder-down.svg"),
    ),
];

/// The Lucide icon `name`.
fn lucide(name: &str) -> Option<&'static [u8]> {
    LUCIDE.iter().find(|(n, _)| *n == name).map(|(_, svg)| *svg)
}

/// The Lucide icon and its colour for `icon` (a toolbar icon name).
fn lookup(icon: &str, dark: bool) -> Option<(&'static str, &'static str)> {
    let icon = icon.to_lowercase();
    let &(_, name, kind) = ICONS.iter().find(|(command, _, _)| *command == icon)?;
    Some((
        name,
        if dark {
            DARK_COLOUR
        } else {
            kind.light_colour()
        },
    ))
}

/// `svg` with its `currentColor` lines in `colour`.
fn coloured(svg: &[u8], colour: &str) -> Vec<u8> {
    String::from_utf8_lossy(svg)
        .replace("currentColor", colour)
        .into_bytes()
}

/// `size` logical pixels in whole device pixels at the window's `scale`.
pub(crate) fn device_pixels(size: f32, scale: f32) -> u32 {
    (size * scale).round().max(1.0) as u32
}

/// `svg`, a Lucide icon, for a picture `pixels` wide and high. GPUI makes
/// the bitmap of an SVG image at twice the size the SVG gives, whatever
/// size it is shown at, and the GPU shrinks it without mipmaps: the 48 px of
/// a Lucide icon look rough at 16. So the SVG says half of what is shown.
fn sized(svg: &[u8], pixels: u32) -> Vec<u8> {
    let half = f64::from(pixels) / f64::from(gpui::SMOOTH_SVG_SCALE_FACTOR);
    // The first of each is of the `<svg>` element.
    String::from_utf8_lossy(svg)
        .replacen(r#"width="24""#, &format!(r#"width="{half}""#), 1)
        .replacen(r#"height="24""#, &format!(r#"height="{half}""#), 1)
        .into_bytes()
}

/// Our icon for `icon` in a dark or light theme, if we have one. Show it
/// exactly `pixels` device pixels wide, or it gets blurred.
pub(crate) fn line_icon(icon: &str, dark: bool, pixels: u32) -> Option<Arc<Image>> {
    let (name, colour) = lookup(icon, dark)?;
    let svg = lucide(name)?;
    Some(Arc::new(Image::from_bytes(
        ImageFormat::Svg,
        coloured(&sized(svg, pixels), colour),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_is_shipped() {
        for (command, name, _) in ICONS {
            let svg = lucide(name).unwrap_or_else(|| panic!("{command}: no Lucide icon {name}"));
            assert!(String::from_utf8_lossy(svg).contains("currentColor"));
        }
    }

    /// The bitmap GPUI makes is as big as what is shown.
    #[test]
    fn bitmaps_have_the_size_shown() {
        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        for (command, _, _) in ICONS {
            for pixels in [14, 16, 18, 20, 21, 24, 25, 28, 32, 48] {
                let bitmap = line_icon(command, false, pixels)
                    .unwrap()
                    .to_image_data(renderer.clone())
                    .unwrap();
                let size = bitmap.size(0);
                assert_eq!(
                    (size.width.0, size.height.0),
                    (pixels as i32, pixels as i32),
                    "{command}"
                );
            }
        }
    }

    #[test]
    fn whole_device_pixels() {
        assert_eq!(device_pixels(16.0, 1.0), 16);
        assert_eq!(device_pixels(16.0, 1.25), 20);
        assert_eq!(device_pixels(14.0, 1.25), 18);
        assert_eq!(device_pixels(14.0, 2.0), 28);
    }

    #[test]
    fn colours_by_theme() {
        assert_eq!(
            lookup("cm_MarkPlus", false),
            Some(("square-plus", "#16a34a"))
        );
        assert_eq!(
            lookup("cm_markplus", true),
            Some(("square-plus", DARK_COLOUR))
        );
        assert_eq!(lookup("cm_quickview", false), None);
        assert_eq!(
            coloured(br#"<svg stroke="currentColor"/>"#, "#123456"),
            br##"<svg stroke="#123456"/>"##.to_vec()
        );
    }

    #[test]
    fn the_default_bar_is_covered() {
        for item in dc_config::Toolbar::default().items {
            if let Some(button) = item.button()
                && button.icon.starts_with("cm_")
            {
                assert!(
                    lookup(&button.icon, false).is_some(),
                    "{} has no line icon",
                    button.icon
                );
            }
        }
    }
}
