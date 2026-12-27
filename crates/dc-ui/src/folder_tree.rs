// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The folder tree beside the panels (ADR-000125; upstream `cm_TreeView`,
//! `ShellTreeView` in `doublecmd/src/fmain.pas`): it shows where the active
//! panel is, and takes the panel to the folder that is clicked.

use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use gpui::{
    ClickEvent, Context, EventEmitter, FocusHandle, Focusable, IntoElement, MouseButton, Render,
    ScrollStrategy, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use gpui_component::{ActiveTheme as _, Icon, IconName, Sizable as _};

use crate::{
    actions::panel as act,
    config::Config,
    fonts::{Place, UiFont},
    icons::ICON_SIZE,
    keymap::FOLDER_TREE,
    location::{Location, file_task},
    model::{SortRules, sort_names},
    panel_colors::{Look, RowState},
};

/// How much further right each level is, in logical pixels.
const INDENT: f32 = 14.0;

/// One line of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    path: PathBuf,
    name: String,
    depth: usize,
    open: bool,
    /// Nothing is in it, as far as is known.
    empty: bool,
}

/// The folders read so far and which of them are open.
#[derive(Debug, Default)]
struct Tree {
    /// The top lines with their names: `/`, or the drives of Windows.
    roots: Vec<(PathBuf, String)>,
    /// Hidden folders that are not known by their name (Windows).
    hidden: HashSet<PathBuf>,
    /// The folders in a folder, sorted.
    children: HashMap<PathBuf, Vec<OsString>>,
    open: HashSet<PathBuf>,
    show_hidden: bool,
    rules: SortRules,
    /// Where the active panel is; hidden folders on the way are shown.
    shown: PathBuf,
    selected: PathBuf,
    rows: Vec<Row>,
}

impl Tree {
    fn new() -> Self {
        let root = first_root();
        let mut tree = Self {
            roots: vec![(root.clone(), root.display().to_string())],
            open: HashSet::from([root.clone()]),
            shown: root.clone(),
            selected: root,
            ..Self::default()
        };
        tree.build();
        tree
    }

    fn build(&mut self) {
        let mut rows = Vec::new();
        // The last one is the next line.
        let roots = self.roots.iter().rev();
        let mut todo: Vec<_> = roots
            .map(|(path, name)| (path.clone(), name.clone(), 0))
            .collect();
        while let Some((path, name, depth)) = todo.pop() {
            let open = self.open.contains(&path);
            let children = self.children.get(&path);
            let visible: Vec<&OsString> = children
                .into_iter()
                .flatten()
                .filter(|name| {
                    self.show_hidden
                        || !(name.as_encoded_bytes().starts_with(b".") && !cfg!(windows)
                            || self.hidden.contains(&path.join(name)))
                        || self.shown.starts_with(path.join(name))
                })
                .collect();
            if open {
                todo.extend(visible.iter().rev().map(|name| {
                    let text = name.to_string_lossy().into_owned();
                    (path.join(name), text, depth + 1)
                }));
            }
            rows.push(Row {
                empty: children.is_some() && visible.is_empty(),
                path,
                name,
                depth,
                open,
            });
        }
        self.rows = rows;
    }

    /// The selected line, or that of the nearest folder above.
    fn cursor(&self) -> usize {
        self.selected
            .ancestors()
            .find_map(|path| self.rows.iter().position(|row| row.path == path))
            .unwrap_or(0)
    }

    /// Goes to `path` with all above it open. Gives the folders to read.
    fn reveal(&mut self, path: &Path) -> Vec<PathBuf> {
        self.shown = path.to_owned();
        self.selected = path.to_owned();
        // A share that has no drive letter.
        if let Some(root) = path.ancestors().last()
            && !self.roots.iter().any(|(known, _)| known == root)
        {
            self.roots
                .push((root.to_owned(), root.display().to_string()));
        }
        let above: Vec<PathBuf> = path.ancestors().skip(1).map(Path::to_owned).collect();
        self.open.extend(above.iter().cloned());
        // Read again when the way goes on in one that was not there.
        let to_read = above
            .into_iter()
            .filter(|dir| !self.knows_way(dir))
            .collect();
        self.build();
        to_read
    }

    /// The name in `dir` that leads to the shown folder.
    fn way(&self, dir: &Path) -> Option<OsString> {
        let rest = self.shown.strip_prefix(dir).ok()?;
        Some(rest.components().next()?.as_os_str().to_owned())
    }

    fn knows_way(&self, dir: &Path) -> bool {
        match (self.children.get(dir), self.way(dir)) {
            (Some(names), Some(way)) => names.contains(&way),
            (names, _) => names.is_some(),
        }
    }

    /// What was read of `dir`. The way to the shown folder is there even if
    /// `dir` may not be read.
    fn read(&mut self, dir: PathBuf, mut names: Vec<OsString>) {
        if let Some(way) = self.way(&dir)
            && !names.contains(&way)
        {
            names.push(way);
        }
        self.put(dir, names);
    }

    /// Takes the folders of `dir`; whether that changed anything.
    fn put(&mut self, dir: PathBuf, mut names: Vec<OsString>) -> bool {
        sort_names(&mut names, self.rules);
        if self.children.get(&dir) == Some(&names) {
            return false;
        }
        self.children.insert(dir, names);
        self.build();
        true
    }

    /// Whether it changed anything.
    fn set_view(&mut self, show_hidden: bool, rules: SortRules) -> bool {
        if (self.show_hidden, self.rules) == (show_hidden, rules) {
            return false;
        }
        (self.show_hidden, self.rules) = (show_hidden, rules);
        for names in self.children.values_mut() {
            sort_names(names, rules);
        }
        self.build();
        true
    }

    fn select(&mut self, row: usize) {
        if let Some(row) = self.rows.get(row.min(self.rows.len().saturating_sub(1))) {
            self.selected = row.path.clone();
        }
    }

    /// Opens or closes a line; `Some` with a folder to read.
    fn set_open(&mut self, path: &Path, open: bool) -> Option<PathBuf> {
        match open {
            true => self.open.insert(path.to_owned()),
            false => self.open.remove(path),
        };
        if !open && self.selected.starts_with(path) {
            self.selected = path.to_owned();
        }
        self.build();
        open.then(|| path.to_owned())
    }

    /// The Right key: opens the line, or goes to the first one in it.
    fn right(&mut self) -> Option<PathBuf> {
        let at = self.cursor();
        let row = self.rows[at].clone();
        if !row.open {
            return self.set_open(&row.path, true);
        }
        if self.rows.get(at + 1).is_some_and(|r| r.depth > row.depth) {
            self.select(at + 1);
        }
        None
    }

    /// The Left key: closes the line, or goes to the one it is in.
    fn left(&mut self) {
        let row = self.rows[self.cursor()].clone();
        if row.open && !row.empty {
            self.set_open(&row.path, false);
        } else if let Some(parent) = row.path.parent() {
            self.selected = parent.to_owned();
        }
    }
}

/// The top folder shown before anything is known.
fn first_root() -> PathBuf {
    if cfg!(windows) {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        PathBuf::from(format!("{drive}\\"))
    } else {
        "/".into()
    }
}

/// Those of `names` in `dir` that are hidden though their names do not tell.
/// Blocking.
fn hidden_in(dir: &Path, names: &[OsString]) -> Vec<PathBuf> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let paths = names.iter().map(|name| dir.join(name));
    paths
        .filter(|path| dc_vfs_local::stat_entry(path).is_ok_and(|entry| entry.is_hidden()))
        .collect()
}

/// The folders in `dir`, links to folders too. Blocking.
fn folders_in(dir: &Path) -> Vec<OsString> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::debug!("{}: {err}", dir.display());
            return Vec::new();
        }
    };
    entries
        .flatten()
        .filter(|entry| match entry.file_type() {
            Ok(kind) if kind.is_symlink() => entry.path().is_dir(),
            Ok(kind) => kind.is_dir(),
            Err(_) => false,
        })
        .map(|entry| entry.file_name())
        .collect()
}

/// What the tree tells the workspace.
#[derive(Clone, Debug)]
pub(crate) enum TreeEvent {
    /// The active panel goes there.
    Go(PathBuf),
    /// The focus goes back to the panel.
    Leave,
    /// Files were dropped on a folder.
    Dropped {
        target: PathBuf,
        dropped: crate::drag::Dropped,
        modifiers: gpui::Modifiers,
    },
}

/// The tree's view.
pub(crate) struct FolderTree {
    focus: FocusHandle,
    tree: Tree,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<TreeEvent> for FolderTree {}

impl Focusable for FolderTree {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FolderTree {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            focus: cx.focus_handle(),
            tree: Tree::new(),
            scroll: UniformListScrollHandle::new(),
        };
        let roots = this.tree.roots.iter().map(|(path, _)| path.clone());
        this.load(roots.collect(), cx);
        if cfg!(windows) {
            let drives = file_task(dc_platform::mounts::drives);
            cx.spawn(async move |this, cx| {
                let drives = drives.await;
                this.update(cx, |this, cx| this.set_drives(&drives, cx))
                    .ok();
            })
            .detach();
        }
        this
    }

    /// The top lines on Windows: a drive each.
    pub(crate) fn set_drives(
        &mut self,
        drives: &[dc_platform::mounts::Drive],
        cx: &mut Context<Self>,
    ) {
        if !cfg!(windows) || drives.is_empty() {
            return;
        }
        let mut roots: Vec<_> = drives
            .iter()
            .map(|drive| (drive.path.clone(), drive.full_label()))
            .collect();
        let shares = self
            .tree
            .roots
            .iter()
            .filter(|(path, _)| path.starts_with(r"\\"));
        roots.extend(shares.cloned());
        if roots != self.tree.roots {
            self.tree.roots = roots;
            self.tree.build();
            cx.notify();
        }
    }

    /// Shows where the active panel is (upstream `UpdateTreeViewPath`).
    pub(crate) fn show(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.tree.shown == path {
            return;
        }
        let to_read = self.tree.reveal(path);
        self.load(to_read, cx);
        self.changed(cx);
    }

    /// A panel lists `dir`: its folders are known without reading it here.
    pub(crate) fn listed(&mut self, dir: &Path, names: Vec<OsString>, cx: &mut Context<Self>) {
        if self.tree.children.contains_key(dir) && self.tree.put(dir.to_owned(), names) {
            cx.notify();
        }
    }

    /// Reads folders, each on its own so that a dead one holds up no other.
    fn load(&mut self, dirs: Vec<PathBuf>, cx: &mut Context<Self>) {
        for dir in dirs {
            let path = dir.clone();
            let names = file_task(move || {
                let names = folders_in(&path);
                let hidden = hidden_in(&path, &names);
                (names, hidden)
            });
            cx.spawn(async move |this, cx| {
                let (names, hidden) = names.await;
                this.update(cx, |this, cx| {
                    this.tree.hidden.extend(hidden);
                    let before = this.tree.cursor();
                    this.tree.read(dir, names);
                    // Folders came in above the line, or the line itself.
                    match this.tree.cursor() == before {
                        true => cx.notify(),
                        false => this.changed(cx),
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        let cursor = self.tree.cursor();
        self.scroll.scroll_to_item(cursor, ScrollStrategy::Nearest);
        // Sideways as well, so that a name deep down begins in sight.
        let list = self.scroll.0.borrow().base_handle.clone();
        let (width, mut offset) = (list.bounds().size.width, list.offset());
        let begins = px(INDENT * self.tree.rows[cursor].depth as f32);
        if begins + offset.x < px(0.0) || begins + offset.x > width * 0.5 {
            offset.x = -(begins - width * 0.25).max(px(0.0));
            list.set_offset(offset);
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let at = self.tree.cursor().saturating_add_signed(by);
        self.tree.select(at);
        self.changed(cx);
    }

    /// Lines on a page.
    fn page(&self, cx: &gpui::App) -> isize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((f32::from(height) / font(cx).row_height()) as isize - 1).max(1)
    }

    fn toggle(&mut self, path: &Path, open: bool, cx: &mut Context<Self>) {
        let to_read = self.tree.set_open(path, open);
        self.load(to_read.into_iter().collect(), cx);
        cx.notify();
    }

    fn go(&mut self, cx: &mut Context<Self>) {
        let row = &self.tree.rows[self.tree.cursor()];
        cx.emit(TreeEvent::Go(row.path.clone()));
    }

    fn render_row(
        &self,
        index: usize,
        look: &Look,
        focused: bool,
        height: f32,
        icon: Option<crate::icons::RowIcon>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let row = &self.tree.rows[index];
        let style = look.row(RowState {
            cursor: index == self.tree.cursor(),
            active: focused,
            ..RowState::default()
        });
        let theme = cx.theme();
        let (muted, drop_bg) = (theme.muted_foreground, theme.drop_target);
        let (path, open) = (row.path.clone(), row.open);
        let (clicked, target) = (path.clone(), path.clone());
        let arrow = div()
            .id(("fold", index))
            .w(px(16.0))
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .when(!row.empty, |arrow| {
                let name = match open {
                    true => IconName::ChevronDown,
                    false => IconName::ChevronRight,
                };
                arrow
                    .child(Icon::new(name).xsmall().text_color(muted))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus, cx);
                        this.toggle(&path, !open, cx);
                    }))
            });
        div()
            .id(("folder", index))
            .h(px(height))
            .min_w_full()
            .flex()
            .items_center()
            .whitespace_nowrap()
            .pl(px(2.0 + INDENT * row.depth as f32))
            .pr_2()
            .border_1()
            .border_color(style.border.unwrap_or(gpui::transparent_black()))
            .when_some(style.background, |line, color| line.bg(color))
            .text_color(style.text)
            .child(arrow)
            .child(
                div()
                    .w(px(ICON_SIZE as f32 + 4.0))
                    .flex_none()
                    .children(icon.map(|icon| icon.draw(ICON_SIZE as f32))),
            )
            .child(row.name.clone())
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                this.tree.selected = clicked.clone();
                cx.notify();
                this.go(cx);
            }))
            .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| style.bg(drop_bg))
            .on_drop(
                cx.listener(move |_, paths: &gpui::ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    cx.emit(TreeEvent::Dropped {
                        target: target.clone(),
                        dropped: crate::drag::read_drop(window, paths),
                        modifiers: window.modifiers(),
                    });
                }),
            )
    }
}

fn font(cx: &gpui::App) -> UiFont {
    UiFont::new(&Config::get(cx).settings.fonts.main, Place::Main)
}

impl Render for FolderTree {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let config = Config::get(cx);
        let (hidden, rules) = (
            config.show_hidden,
            SortRules::new(&config.settings.files_view),
        );
        if self.tree.set_view(hidden, rules) {
            self.scroll
                .scroll_to_item(self.tree.cursor(), ScrollStrategy::Nearest);
        }
        let look = Look::new(&Config::get(cx).settings.panel_colors, cx.theme());
        let focused = self.focus.is_focused(window);
        let font = font(cx);
        let height = font.row_height();
        let scale = window.scale_factor().ceil().max(1.0) as u32;
        // The list is as wide as its widest line, about.
        let widest = self
            .tree
            .rows
            .iter()
            .enumerate()
            .max_by_key(|(_, row)| row.depth * 2 + row.name.chars().count())
            .map(|(index, _)| index);
        div()
            .id("folder-tree")
            .key_context(FOLDER_TREE)
            .track_focus(&self.focus)
            .size_full()
            .bg(look.background(true))
            .map(|tree| font.apply(tree))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
            )
            .on_action(cx.listener(|this, _: &act::CursorUp, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &act::CursorDown, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &act::PageUp, _, cx| this.step(-this.page(cx), cx)))
            .on_action(cx.listener(|this, _: &act::PageDown, _, cx| this.step(this.page(cx), cx)))
            .on_action(cx.listener(|this, _: &act::Home, _, cx| this.step(isize::MIN, cx)))
            .on_action(cx.listener(|this, _: &act::End, _, cx| this.step(isize::MAX, cx)))
            .on_action(cx.listener(|this, _: &act::CursorLeft, _, cx| {
                this.tree.left();
                this.changed(cx);
            }))
            .on_action(cx.listener(|this, _: &act::CursorRight, _, cx| {
                let to_read = this.tree.right();
                this.load(to_read.into_iter().collect(), cx);
                this.changed(cx);
            }))
            .on_action(cx.listener(|this, _: &act::Activate, _, cx| this.go(cx)))
            .on_action(cx.listener(|_, _: &act::SwitchPanel, _, cx| cx.emit(TreeEvent::Leave)))
            .on_action(cx.listener(|_, _: &act::Cancel, _, cx| cx.emit(TreeEvent::Leave)))
            .child(
                uniform_list(
                    "folders",
                    self.tree.rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let size = (ICON_SIZE, scale);
                        let icon = crate::icons::icon("", "", true, size, || None, cx);
                        range
                            .map(|index| {
                                this.render_row(index, &look, focused, height, icon.clone(), cx)
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .with_width_from_item(widest)
                .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
                .size_full(),
            )
            .child(gpui_component::scroll::Scrollbar::new(&self.scroll))
    }
}

/// The folders among a listing's entries, for [`FolderTree::listed`].
pub(crate) fn folders_of(rows: &[crate::model::Row]) -> Vec<OsString> {
    rows.iter()
        .filter(|row| row.entry.is_dir_like() && !row.gone && row.entry.name != OsStr::new(".."))
        .map(|row| row.entry.name.clone())
        .collect()
}

/// The folder of `location` the tree can show (upstream `fspDirectAccess`).
pub(crate) fn place(location: &Location) -> Option<&Path> {
    match location {
        Location::Local(dir) => Some(dir),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn lines(tree: &Tree) -> Vec<String> {
        tree.rows
            .iter()
            .map(|row| format!("{}{}", " ".repeat(row.depth), row.name))
            .collect()
    }

    fn sample() -> Tree {
        let mut tree = Tree::new();
        tree.roots = vec![("/".into(), "/".into())];
        tree.open = HashSet::from(["/".into()]);
        // Its name does not hide it on Windows.
        tree.hidden.insert("/.cache".into());
        tree.put("/".into(), names(&["usr", "home", ".cache"]));
        tree
    }

    #[test]
    fn the_way_to_the_panels_folder_is_opened() {
        let mut tree = sample();
        assert_eq!(lines(&tree), ["/", " home", " usr"]);
        let to_read = tree.reveal(Path::new("/home/me/src"));
        assert_eq!(to_read, [PathBuf::from("/home/me"), "/home".into()]);
        // Nothing read yet: the nearest folder above is marked.
        assert_eq!(tree.rows[tree.cursor()].name, "home");
        // One that may not be read shows the way all the same.
        tree.read("/home".into(), Vec::new());
        tree.read("/home/me".into(), names(&["src", "docs"]));
        assert_eq!(
            lines(&tree),
            ["/", " home", "  me", "   docs", "   src", " usr"]
        );
        assert_eq!(tree.rows[tree.cursor()].name, "src");
        assert!(tree.reveal(Path::new("/home/me/docs")).is_empty());
        // One made since: read its folder again.
        assert_eq!(
            tree.reveal(Path::new("/home/me/new")),
            [PathBuf::from("/home/me")]
        );
    }

    #[test]
    fn hidden_folders_show_on_the_way_only() {
        let mut tree = sample();
        tree.reveal(Path::new("/.cache"));
        assert_eq!(lines(&tree), ["/", " .cache", " home", " usr"]);
        tree.reveal(Path::new("/usr"));
        assert_eq!(lines(&tree), ["/", " home", " usr"]);
        tree.set_view(true, SortRules::default());
        assert_eq!(lines(&tree), ["/", " .cache", " home", " usr"]);
    }

    #[test]
    fn keys_open_close_and_go_up() {
        let mut tree = sample();
        tree.select(1);
        assert_eq!(tree.right(), Some(PathBuf::from("/home")));
        tree.put("/home".into(), names(&["a10", "a2"]));
        assert_eq!(lines(&tree), ["/", " home", "  a10", "  a2", " usr"]);
        assert_eq!(tree.right(), None);
        assert_eq!(tree.selected, Path::new("/home/a10"));
        tree.left();
        assert_eq!(tree.selected, Path::new("/home"));
        tree.left();
        assert_eq!(lines(&tree), ["/", " home", " usr"]);
        // Past the ends.
        tree.select(usize::MAX);
        assert_eq!(tree.selected, Path::new("/usr"));
    }

    #[test]
    fn closing_takes_the_selection_out() {
        let mut tree = sample();
        tree.reveal(Path::new("/home/me"));
        tree.read("/home".into(), names(&["me"]));
        tree.set_open(Path::new("/home"), false);
        assert_eq!(tree.selected, Path::new("/home"));
    }

    #[test]
    fn a_deleted_folder_leaves_the_mark_on_the_one_above() {
        let mut tree = sample();
        tree.reveal(Path::new("/home/me"));
        tree.read("/home".into(), names(&["me"]));
        assert!(tree.put("/home".into(), Vec::new()));
        assert!(!tree.put("/home".into(), Vec::new()));
        assert_eq!(tree.rows[tree.cursor()].name, "home");
        assert!(tree.rows[tree.cursor()].empty);
    }

    #[test]
    fn only_folders_are_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("file"), "").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("sub", dir.path().join("to-sub")).unwrap();
            std::os::unix::fs::symlink("file", dir.path().join("to-file")).unwrap();
            let mut found = folders_in(dir.path());
            found.sort();
            assert_eq!(found, names(&["sub", "to-sub"]));
        }
    }
}
