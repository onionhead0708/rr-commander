// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What a file system plugin adds to a panel while it is in the plugin: the
//! columns it proposes and icons for its root folder (ADR-000075; upstream
//! `TfrmMain.FileViewBeforeChangeFileSource`, `doublecmd/src/fmain.pas`, and
//! `TWfxPluginFileSource.GetCustomIcon`).

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::Arc,
};

use dc_config::{Align, Column, ColumnSet, PanelView};
use dc_core::Control;
use dc_plugins::wfx::{Icon, ViewColumn};
use gpui::{Context, RenderImage};

use super::{FilePanel, ICON_COLUMN, ROW_PADDING};
use crate::{
    columns::Layout,
    config::Config,
    file_systems,
    i18n::tr,
    icons,
    location::{Location, off_ui},
};

/// The largest image file a plugin may name.
const MAX_FILE: u64 = 1024 * 1024;

/// The plugin a panel is in.
pub(super) struct InPlugin {
    name: String,
    /// Its columns, if it proposes any.
    columns: Option<Proposal>,
    /// Its icons, if it has any.
    icons: Option<PluginIcons>,
}

/// Columns a plugin proposes, and what the tab had before.
struct Proposal {
    set: ColumnSet,
    layout: Arc<Layout>,
    /// The tab's own column set and view.
    own_set: String,
    own_view: PanelView,
}

/// The column set of the plugin `name` from what it proposes; named as
/// upstream's.
fn proposed_set(name: &str, view: &[ViewColumn]) -> ColumnSet {
    let title = |column: &ViewColumn| match (&*column.title, &*column.func) {
        ("", "[DC().GETFILENAMENOEXT{}]") => tr("Name").to_owned(),
        ("", "[DC().GETFILEEXT{}]") => tr("Ext").to_owned(),
        (title, _) => title.to_owned(),
    };
    ColumnSet {
        name: format!("<{name}>"),
        file_system: name.to_owned(),
        columns: view
            .iter()
            .map(|column| Column {
                title: title(column),
                func: column.func.clone(),
                width: column.width,
                align: if column.right {
                    Align::Right
                } else {
                    Align::Left
                },
            })
            .collect(),
    }
}

/// How much wider columns of `widths` become to fill `viewport`.
fn stretch(widths: impl Iterator<Item = f32>, viewport: f32) -> f32 {
    let sum: f32 = widths.sum();
    let room = viewport - ICON_COLUMN - ROW_PADDING;
    if sum > 0.0 && room > sum {
        room / sum
    } else {
        1.0
    }
}

impl FilePanel {
    /// The listing of a plugin's folder has come, so the plugin is known.
    pub(super) fn enter_plugin(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.location.plugin() else {
            return;
        };
        if self.in_plugin.is_some() {
            return;
        }
        let Some(info) = file_systems::known_info(name) else {
            return;
        };
        let name = name.to_owned();
        let columns = (!info.default_view.is_empty()).then(|| {
            let set = proposed_set(&name, &info.default_view);
            Proposal {
                layout: Arc::new(Layout::new(&set)),
                own_set: std::mem::replace(&mut self.column_set, set.name.clone()),
                own_view: self.view,
                set,
            }
        });
        let proposed = columns.is_some();
        self.in_plugin = Some(InPlugin {
            name,
            columns,
            icons: info.icons.then(PluginIcons::default),
        });
        if proposed {
            self.resize = None;
            self.set_view(PanelView::Columns, cx);
        }
    }

    /// The panel goes to `location`: out of the plugin the tab's own columns
    /// come back.
    pub(super) fn leave_plugin(&mut self, location: &Location, cx: &mut Context<Self>) {
        let stays = |plugin: &mut InPlugin| location.plugin() == Some(&plugin.name);
        if self.in_plugin.as_mut().is_none_or(stays) {
            return;
        }
        let columns = self.in_plugin.take().and_then(|plugin| plugin.columns);
        // The fields are the plugin's.
        if self.model.sort().by_plugin() {
            self.model.set_sort(Default::default());
        }
        if let Some(columns) = columns {
            self.column_set = columns.own_set;
            self.resize = None;
            self.set_view(columns.own_view, cx);
        }
    }

    /// Whether a plugin has proposed the columns shown.
    pub(super) fn has_proposal(&self) -> bool {
        self.proposal().is_some()
    }

    fn proposal(&self) -> Option<&Proposal> {
        self.in_plugin.as_ref()?.columns.as_ref()
    }

    /// The tab's own column set and view, whatever a plugin shows.
    pub fn own_columns(&self) -> (&str, PanelView) {
        match self.proposal() {
            Some(columns) => (&columns.own_set, columns.own_view),
            None => (&self.column_set, self.view),
        }
    }

    /// Column sets have other names now (old and new one).
    pub fn rename_column_sets(&mut self, renames: &[(String, String)], cx: &mut Context<Self>) {
        let new = |name: &str| {
            let found = renames.iter().find(|(old, _)| old == name);
            found.map(|(_, new)| new.clone())
        };
        if let Some(name) = new(&self.column_set) {
            self.set_column_set(name, cx);
        }
        let columns = self.in_plugin.as_mut().and_then(|p| p.columns.as_mut());
        if let Some(columns) = columns
            && let Some(name) = new(&columns.own_set)
        {
            columns.own_set = name;
        }
    }

    /// The proposed set if it is shown and not in the settings, as wide as
    /// on the screen.
    pub fn unsaved_column_set(&self, cx: &gpui::App) -> Option<ColumnSet> {
        let columns = self.proposal()?;
        let name = &columns.set.name;
        if self.column_set != *name || Config::get(cx).layouts.find(name).is_some() {
            return None;
        }
        let mut set = columns.set.clone();
        let stretch = self.stretch(&columns.layout);
        for column in &mut set.columns {
            column.width = (column.width as f32 * stretch) as u32;
        }
        Some(set)
    }

    /// The name of the set the plugin proposed, if the panel is in one.
    pub fn proposed_column_set(&self) -> Option<&str> {
        self.proposal().map(|columns| columns.set.name.as_str())
    }

    /// The shown columns, and how much wider they are drawn than they say:
    /// those a plugin proposes fill the panel, as upstream.
    pub(super) fn layout(&self, cx: &gpui::App) -> (Arc<Layout>, f32) {
        let layouts = &Config::get(cx).layouts;
        if let Some(columns) = self.proposal()
            && columns.set.name == self.column_set
            && layouts.find(&self.column_set).is_none()
        {
            let layout = columns.layout.clone();
            let stretch = self.stretch(&layout);
            return (layout, stretch);
        }
        (layouts.get(&self.column_set), 1.0)
    }

    fn stretch(&self, layout: &Layout) -> f32 {
        let viewport = self.scroll.0.borrow().base_handle.bounds().size.width;
        stretch(layout.columns.iter().map(|c| c.width), viewport.into())
    }

    /// The plugin's icon for the file `name`, `size` physical pixels large,
    /// if it has one and it is known by now.
    pub(super) fn plugin_icon(
        &self,
        name: &OsStr,
        is_dir: bool,
        size: u32,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        if !self.location.is_plugin_root() {
            return None;
        }
        let plugin = self.in_plugin.as_ref()?;
        let icons = plugin.icons.as_ref()?;
        let (picture, start) = icons.get(name, is_dir, size);
        if start {
            fetch(plugin.name.clone(), icons.control.clone(), cx);
        }
        picture
    }

    /// The files are listed again: their icons may have changed.
    pub(super) fn refresh_plugin_icons(&self) {
        if let Some(icons) = self.in_plugin.as_ref().and_then(|p| p.icons.as_ref()) {
            icons.state.borrow_mut().round += 1;
        }
    }
}

// --- icons ------------------------------------------------------------------------

/// A file and the size of its icon in physical pixels.
type Key = (OsString, u32);

/// The icons of a plugin's root folder. Dropping it stops fetching them.
#[derive(Default)]
struct PluginIcons {
    state: RefCell<State>,
    control: Control,
}

#[derive(Default)]
struct State {
    /// Counts the listings.
    round: u64,
    /// With the round they were asked for in; `None` is the usual icon.
    known: HashMap<Key, (u64, Option<Arc<RenderImage>>)>,
    /// Pictures by the plugin's name for them.
    named: HashMap<(String, u32), Arc<RenderImage>>,
    /// Still to be asked for, with whether it is a folder. The last ones are
    /// on the screen.
    wanted: Vec<(Key, bool)>,
    running: bool,
}

impl Drop for PluginIcons {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

impl PluginIcons {
    /// The picture known so far, and whether fetching must be started.
    fn get(&self, name: &OsStr, is_dir: bool, size: u32) -> (Option<Arc<RenderImage>>, bool) {
        let state = &mut *self.state.borrow_mut();
        let key = (name.to_owned(), size);
        let known = state.known.get(&key);
        let picture = known.and_then(|(_, picture)| picture.clone());
        if known.is_some_and(|(round, _)| *round == state.round) {
            return (picture, false);
        }
        if !state.wanted.iter().any(|(wanted, _)| *wanted == key) {
            state.wanted.push((key, is_dir));
        }
        (picture, !std::mem::replace(&mut state.running, true))
    }
}

/// What came for a file.
enum Fetched {
    /// The usual icon.
    Usual,
    /// A picture under the plugin's name for it, which may be known already.
    Picture(Option<String>, Option<image::RgbaImage>),
}

/// Gets the wanted icons one after the other. The plugin does one thing at a
/// time anyway.
fn fetch(plugin: String, control: Control, cx: &mut Context<FilePanel>) {
    cx.spawn(async move |this, cx| {
        loop {
            let next = this.update(cx, |this, _| {
                let state = &mut *this.icons_of(&control)?.state.borrow_mut();
                let next = state.wanted.pop();
                state.running = next.is_some();
                next.map(|next| (next, state.round))
            });
            let Ok(Some(((key, is_dir), round))) = next else {
                return;
            };
            let (name, path, size) = (plugin.clone(), Path::new("/").join(&key.0), key.1);
            let worker = control.clone();
            let fetched = off_ui(move || one(&name, &path, is_dir, size, &worker)).await;
            let alive = this.update(cx, |this, cx| {
                let state = &mut *this.icons_of(&control)?.state.borrow_mut();
                let picture = match fetched.unwrap_or(Fetched::Usual) {
                    Fetched::Usual => None,
                    Fetched::Picture(None, image) => image.map(|i| crate::thumbs::picture(i).image),
                    Fetched::Picture(Some(name), image) => {
                        let name = (name, size);
                        match state.named.get(&name) {
                            Some(picture) => Some(picture.clone()),
                            None => image.map(|image| {
                                let picture = crate::thumbs::picture(image).image;
                                state.named.insert(name, picture.clone());
                                picture
                            }),
                        }
                    }
                };
                state.known.insert(key, (round, picture));
                cx.notify();
                Some(())
            });
            if !matches!(alive, Ok(Some(()))) {
                return;
            }
        }
    })
    .detach();
}

impl FilePanel {
    /// The icons that `control` belongs to, if the panel still has them.
    fn icons_of(&self, control: &Control) -> Option<&PluginIcons> {
        let icons = self.in_plugin.as_ref()?.icons.as_ref()?;
        (!control.is_cancelled()).then_some(icons)
    }
}

/// Asks the plugin for one icon. Blocking.
fn one(plugin: &str, path: &Path, is_dir: bool, size: u32, control: &Control) -> Fetched {
    let decode = |bytes: &[u8]| dc_platform::thumbnails::icon(bytes, size);
    match file_systems::icon(plugin, path, is_dir, size, control) {
        Ok(Some(Icon::Picture { name, data })) => Fetched::Picture(name, decode(&data)),
        Ok(Some(Icon::File(file))) => {
            let image = read_image(&file).and_then(|bytes| decode(&bytes));
            Fetched::Picture(Some(file.to_string_lossy().into_owned()), image)
        }
        Ok(Some(Icon::Default | Icon::Delayed) | None) => Fetched::Usual,
        Err(err) => {
            if !control.is_cancelled() {
                tracing::warn!(plugin, path = %path.display(), "icon: {err}");
            }
            Fetched::Usual
        }
    }
}

/// A regular file of a sensible size; a pipe would never end.
fn read_image(file: &PathBuf) -> Option<Vec<u8>> {
    let about = file.metadata().ok()?;
    (about.is_file() && about.len() <= MAX_FILE).then(|| std::fs::read(file).ok())?
}

/// The size in physical pixels for an icon of `size` logical ones.
pub(super) fn icon_pixels((size, scale): (u32, u32)) -> u32 {
    size.max(icons::ICON_SIZE) * scale
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proposal_becomes_a_column_set() {
        let column = |title: &str, func: &str, right| ViewColumn {
            title: title.into(),
            func: func.into(),
            width: 40,
            right,
        };
        let set = proposed_set(
            "Mock",
            &[
                column("", "[DC().GETFILENAMENOEXT{}]", false),
                column("", "[DC().GETFILEEXT{}]", false),
                column("", "[Plugin(FS).Size{}]", true),
            ],
        );
        assert_eq!((&*set.name, &*set.file_system), ("<Mock>", "Mock"));
        let titles: Vec<&str> = set.columns.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Name", "Ext", ""]);
        assert_eq!(set.columns[2].align, Align::Right);
    }

    #[test]
    fn columns_fill_a_wider_panel_only() {
        let room = ICON_COLUMN + ROW_PADDING;
        assert_eq!(stretch([50.0, 50.0].into_iter(), 200.0 + room), 2.0);
        assert_eq!(stretch([50.0, 50.0].into_iter(), 80.0), 1.0);
        // Not drawn yet, or no columns.
        assert_eq!(stretch([50.0].into_iter(), 0.0), 1.0);
        assert_eq!(stretch([].into_iter(), 100.0), 1.0);
    }

    #[test]
    fn icons_are_asked_for_once_per_listing() {
        let icons = PluginIcons::default();
        let name = OsStr::new("a");
        assert!(icons.get(name, true, 16).1);
        // It runs.
        assert!(!icons.get(name, true, 16).1);
        assert_eq!(icons.state.borrow().wanted.len(), 1);
        {
            let state = &mut *icons.state.borrow_mut();
            let (key, _) = state.wanted.pop().unwrap();
            state.known.insert(key, (state.round, None));
            state.running = false;
        }
        assert!(!icons.get(name, true, 16).1);
        assert!(icons.state.borrow().wanted.is_empty());
        icons.state.borrow_mut().round += 1;
        assert!(icons.get(name, true, 16).1);
    }
}
