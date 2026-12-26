// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Favorite Tabs: saved sets of tabs for both panels (upstream
//! `TFavoriteTabsList`, `doublecmd/src/ufavoritetabs.pas`, the
//! `cm_*FavoriteTabs` commands in `doublecmd/src/umaincommands.pas:5103`
//! and `TfrmMain.LoadTheseTabsWithThisConfig`, `doublecmd/src/fmain.pas`).

use dc_config::{
    FavoriteItem, FavoriteTabs, TabsTarget,
    tree::{self, ItemPath},
};
use gpui::{BorrowAppContext as _, Context, Window};

use crate::{
    config::Config,
    i18n::{tr, trf},
    workspace::{SavedPlaces, SideId, Workspace},
};

/// What a row of the Favorite Tabs popup does.
#[derive(Clone)]
enum Row {
    /// Load an entry.
    Load(ItemPath),
    /// Save the current tabs over an entry.
    SaveOver(ItemPath),
    /// Open a sub-menu: its path, and whether it saves over.
    Submenu(ItemPath, bool),
    /// "Save current tabs over existing Favorite Tabs entry".
    SaveOverMenu,
    Reload,
    Resave,
    SaveNew,
    Configure,
    /// A separator.
    None,
}

/// The rows of one level of the list (upstream `CompleteMenu`): no
/// separator twice in a row or at the end of a menu, empty sub-menus left
/// out; the entry loaded last is checked.
fn level_rows(fav: &FavoriteTabs, menu: &[usize], save_over: bool) -> Vec<(String, Row)> {
    let items = if menu.is_empty() {
        Some(&fav.items)
    } else {
        match tree::get(&fav.items, menu) {
            Some(FavoriteItem::Menu { items, .. }) => Some(items),
            _ => None,
        }
    };
    let mut rows: Vec<(String, Row)> = Vec::new();
    for (index, item) in items.into_iter().flatten().enumerate() {
        let mut path = menu.to_vec();
        path.push(index);
        match item {
            FavoriteItem::Tabs(setup) => {
                let check = if setup.id == fav.last_loaded && !save_over {
                    "✓ "
                } else {
                    ""
                };
                let label = format!("{check}{}", setup.name);
                rows.push((
                    label,
                    if save_over {
                        Row::SaveOver(path)
                    } else {
                        Row::Load(path)
                    },
                ));
            }
            FavoriteItem::Separator => {
                if rows.last().is_some_and(|(_, r)| !matches!(r, Row::None)) {
                    rows.push(("-".into(), Row::None));
                }
            }
            FavoriteItem::Menu { name, .. } => {
                if !level_rows(fav, &path, save_over).is_empty() {
                    rows.push((format!("{name} ▸"), Row::Submenu(path, save_over)));
                }
            }
        }
    }
    if rows.last().is_some_and(|(_, r)| matches!(r, Row::None)) {
        rows.pop();
    }
    rows
}

/// The full popup of `cm_LoadFavoriteTabs` (upstream
/// `ftmp_FAVTABSWITHCONFIG`): the list, Reload/Resave when an entry was
/// loaded, Save, Save over, Configuration.
fn popup_rows(fav: &FavoriteTabs) -> Vec<(String, Row)> {
    let mut rows = level_rows(fav, &[], false);
    let any = !fav.setups().is_empty();
    let sep = || ("-".to_owned(), Row::None);
    if any && fav.last().is_some() {
        rows.push(sep());
        rows.push((
            tr("Reload the last Favorite Tabs loaded").into(),
            Row::Reload,
        ));
        rows.push((
            tr("Resave on the last Favorite Tabs loaded").into(),
            Row::Resave,
        ));
    }
    if any {
        rows.push(sep());
    }
    rows.push((
        tr("Save current tabs to a New Favorite Tabs").into(),
        Row::SaveNew,
    ));
    if any {
        rows.push((
            tr("Save current tabs over existing Favorite Tabs entry ▸").into(),
            Row::SaveOverMenu,
        ));
        rows.push(sep());
    }
    rows.push((tr("Configuration of Favorite Tabs").into(), Row::Configure));
    rows
}

impl Workspace {
    /// `cm_LoadFavoriteTabs`: with `setup=Name` loads that entry (an empty
    /// name forgets which one was loaded), else shows the popup.
    pub(crate) fn load_favorite_tabs(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match crate::actions::param(params, "setup") {
            Some("") => {
                self.update_favorites(cx, |fav| fav.last_loaded.clear());
            }
            Some(name) => {
                let found = Config::get(cx).settings.favorite_tabs.find_name(name);
                match found {
                    Some(path) => {
                        self.save_current_favorite_if_needed(cx);
                        self.load_favorite(&path, window, cx);
                    }
                    None => {
                        self.show_message(trf!("Favorite Tabs \"{name}\" do not exist", name), cx)
                    }
                }
            }
            None => self.open_favorites_level(Vec::new(), false, window, cx),
        }
    }

    fn open_favorites_level(
        &mut self,
        menu: ItemPath,
        save_over: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fav = &Config::get(cx).settings.favorite_tabs;
        let rows = if menu.is_empty() && !save_over {
            popup_rows(fav)
        } else {
            level_rows(fav, &menu, save_over)
        };
        let title = match tree::get(&fav.items, &menu) {
            Some(FavoriteItem::Menu { name, .. }) => name.clone(),
            _ if save_over => tr("Save over existing").to_owned(),
            _ => tr("Favorite Tabs").to_owned(),
        };
        let (labels, actions): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .map(|(label, row)| ((label, String::new()), row))
            .unzip();
        let at = self.at_list(self.active);
        self.open_menu_with(
            title,
            labels,
            0,
            Some(at),
            false,
            Box::new(move |this, index, window, cx| {
                let Some(row) = actions.get(index).cloned() else {
                    return;
                };
                this.favorites_chosen(row, window, cx);
            }),
            window,
            cx,
        );
    }

    fn favorites_chosen(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        match row {
            Row::None => {}
            Row::Load(path) => {
                self.save_current_favorite_if_needed(cx);
                self.load_favorite(&path, window, cx);
            }
            Row::SaveOver(path) => self.resave_favorite(&path, window, cx),
            Row::Submenu(path, save_over) => self.open_favorites_level(path, save_over, window, cx),
            Row::SaveOverMenu => self.open_favorites_level(Vec::new(), true, window, cx),
            Row::Reload => self.reload_favorite_tabs(window, cx),
            Row::Resave => self.resave_last_favorite(window, cx),
            Row::SaveNew => self.save_favorite_tabs(window, cx),
            Row::Configure => self.open_favorites_editor(None, window, cx),
        }
    }

    /// Changes the Favorite Tabs, saves the settings and refreshes the main
    /// menu.
    pub(crate) fn update_favorites(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut FavoriteTabs),
    ) {
        let result = cx.update_global::<Config, _>(|config, _| {
            change(&mut config.settings.favorite_tabs);
            config.save()
        });
        if let Err(err) = result {
            self.show_message(trf!("Favorite Tabs not saved: {err}", err), cx);
        }
        self.refresh_main_menu(cx);
    }

    /// Rebuilds the main menu: its Favorites menu lists the entries.
    pub(crate) fn refresh_main_menu(&mut self, cx: &mut Context<Self>) {
        crate::menubar::install(cx);
        // Our menu row builds each menu when it opens; only the titles
        // can change.
        self.menu_bar.update(cx, |bar, cx| bar.reload(cx));
    }

    /// Upstream `LoadTabsFromXmlEntry`: each side's saved tabs go to their
    /// target; a target side is emptied first, once, unless it is the side
    /// that keeps its tabs.
    fn load_favorite(&mut self, path: &[usize], window: &mut Window, cx: &mut Context<Self>) {
        let fav = &Config::get(cx).settings.favorite_tabs;
        let Some(setup) = fav.setup(path).cloned() else {
            return;
        };
        let left_active = self.active == SideId::Left;
        let (left_to, right_to, keep) = fav.targets(&setup, left_active);
        let targets = (left_to, right_to, keep);
        self.show_saved_tabs(setup.tabs, targets, Some(setup.id), window, cx);
    }

    /// Shows saved tabs: those of the left side at the first target, those
    /// of the right at the second; the sides of the third keep their own.
    /// `favorite` is the entry they come from.
    pub(crate) fn show_saved_tabs(
        &mut self,
        tabs: dc_config::SavedTabs,
        (left_to, right_to, keep): (TabsTarget, TabsTarget, TabsTarget),
        favorite: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let empty = [&tabs.left, &tabs.right].map(|side| side.tabs.is_empty());
        let sides = (tabs.left, tabs.right);
        let places = crate::location::off_ui(move || {
            (SavedPlaces::find(sides.0), SavedPlaces::find(sides.1))
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok((left, right)) = places.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                let mut emptied = [false, false];
                let original = this.active;
                let saved_tabs = [(&left, empty[0], left_to), (&right, empty[1], right_to)];
                for (saved, is_empty, target) in saved_tabs {
                    if target == TabsTarget::None || is_empty {
                        continue;
                    }
                    for (side, covered, kept) in [
                        (SideId::Left, target.has_left(), keep.has_left()),
                        (SideId::Right, target.has_right(), keep.has_right()),
                    ] {
                        if !covered {
                            continue;
                        }
                        let replace = !kept && !emptied[side as usize];
                        this.restore_tabs(side, saved, replace, window, cx);
                        emptied[side as usize] |= replace;
                    }
                }
                if let Some(id) = favorite {
                    this.update_favorites(cx, |fav| fav.last_loaded = id);
                }
                this.activate_side(original, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Upstream `SaveCurrentFavoriteTabsIfAnyPriorToChange`: an entry that
    /// keeps its directory history is re-saved before another is loaded.
    pub(crate) fn save_current_favorite_if_needed(&mut self, cx: &mut Context<Self>) {
        let fav = &Config::get(cx).settings.favorite_tabs;
        let Some(path) = fav.last() else {
            return;
        };
        if fav.setup(&path).is_some_and(|s| fav.saves_history(s)) {
            self.store_favorite(&path, cx);
        }
    }

    /// Writes the current tabs into the entry at `path`.
    fn store_favorite(&mut self, path: &[usize], cx: &mut Context<Self>) -> bool {
        let fav = &Config::get(cx).settings.favorite_tabs;
        let Some(setup) = fav.setup(path) else {
            return false;
        };
        let tabs = self.saved_tabs(fav.saves_history(setup), cx);
        let path = path.to_vec();
        self.update_favorites(cx, move |fav| {
            if let Some(setup) = fav.setup_mut(&path) {
                setup.tabs = tabs;
                fav.last_loaded = setup.id.clone();
            }
        });
        true
    }

    /// `cm_SaveFavoriteTabs`: asks for a name (the active tab's, as
    /// upstream suggests it) and adds the current tabs.
    pub(crate) fn save_favorite_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.active_panel().read(cx).title();
        let suggested = Config::get(cx).settings.favorite_tabs.suggest_name(&title);
        self.open_prompt(
            tr("Enter a name for this new Favorite Tabs"),
            &suggested,
            false,
            |this, name, _, window, cx| {
                let name = name.trim().to_owned();
                if name.is_empty() {
                    return;
                }
                let fav = &Config::get(cx).settings.favorite_tabs;
                let history = fav.default_save_history;
                let goto = fav.config_after_save;
                let tabs = this.saved_tabs(history, cx);
                let id = format!("{{{}}}", uuid::Uuid::new_v4().to_string().to_uppercase());
                let mut added = None;
                this.update_favorites(cx, |fav| {
                    let setup = fav.new_setup(name, id, tabs);
                    added = Some(fav.add(setup));
                });
                if goto {
                    this.open_favorites_editor(added, window, cx);
                }
            },
            window,
            cx,
        );
    }

    fn resave_favorite(&mut self, path: &[usize], window: &mut Window, cx: &mut Context<Self>) {
        if self.store_favorite(path, cx)
            && Config::get(cx).settings.favorite_tabs.config_after_resave
        {
            self.open_favorites_editor(Some(path.to_vec()), window, cx);
        }
    }

    /// `cm_ResaveFavoriteTabs`.
    pub(crate) fn resave_last_favorite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match Config::get(cx).settings.favorite_tabs.last() {
            Some(path) => self.resave_favorite(&path, window, cx),
            None => self.show_message(tr("No Favorite Tabs loaded yet").into(), cx),
        }
    }

    /// `cm_ReloadFavoriteTabs`: the current tabs are not saved first — the
    /// user wants the saved ones back.
    pub(crate) fn reload_favorite_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match Config::get(cx).settings.favorite_tabs.last() {
            Some(path) => self.load_favorite(&path, window, cx),
            None => self.show_message(tr("No Favorite Tabs loaded yet").into(), cx),
        }
    }

    /// `cm_PreviousFavoriteTabs` / `cm_NextFavoriteTabs`.
    pub(crate) fn step_favorite_tabs(
        &mut self,
        up: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_current_favorite_if_needed(cx);
        if let Some(path) = Config::get(cx).settings.favorite_tabs.neighbour(up) {
            self.load_favorite(&path, window, cx);
        }
    }
}

/// The Favorite Tabs entries for the main menu's Favorites menu (upstream
/// `RefreshAssociatedMainMenu`, `ftmp_JUSTFAVTABS`): each loads its entry
/// through `cm_LoadFavoriteTabs setup=<name>`.
pub(crate) fn main_menu_items(
    fav: &FavoriteTabs,
    action: &dyn Fn(&str) -> Option<Box<dyn gpui::Action>>,
) -> Vec<gpui::MenuItem> {
    fn level(
        fav: &FavoriteTabs,
        items: &[FavoriteItem],
        action: &dyn Fn(&str) -> Option<Box<dyn gpui::Action>>,
    ) -> Vec<gpui::MenuItem> {
        let mut out: Vec<gpui::MenuItem> = Vec::new();
        for item in items {
            match item {
                FavoriteItem::Tabs(setup) => {
                    if let Some(action) = action(&setup.name) {
                        out.push(gpui::MenuItem::Action {
                            name: setup.name.clone().into(),
                            action,
                            os_action: None,
                            checked: setup.id == fav.last_loaded,
                            disabled: false,
                        });
                    }
                }
                FavoriteItem::Separator => {
                    if out
                        .last()
                        .is_some_and(|m| !matches!(m, gpui::MenuItem::Separator))
                    {
                        out.push(gpui::MenuItem::Separator);
                    }
                }
                FavoriteItem::Menu { name, items } => {
                    let inner = level(fav, items, action);
                    if !inner.is_empty() {
                        out.push(gpui::MenuItem::Submenu(gpui::Menu {
                            name: name.clone().into(),
                            items: inner,
                            disabled: false,
                        }));
                    }
                }
            }
        }
        if matches!(out.last(), Some(gpui::MenuItem::Separator)) {
            out.pop();
        }
        out
    }
    level(fav, &fav.items, action)
}

#[cfg(test)]
mod tests {
    use dc_config::{FavoriteSetup, SavedTabs};

    use super::*;

    fn setup(name: &str) -> FavoriteItem {
        FavoriteItem::Tabs(FavoriteSetup {
            name: name.into(),
            id: format!("id-{name}"),
            left_to: TabsTarget::Left,
            right_to: TabsTarget::Right,
            keep: TabsTarget::None,
            save_history: false,
            tabs: SavedTabs::default(),
        })
    }

    fn labels(rows: &[(String, Row)]) -> Vec<&str> {
        rows.iter().map(|(l, _)| l.as_str()).collect()
    }

    #[test]
    fn popup_follows_upstream() {
        let mut fav = FavoriteTabs::default();
        assert_eq!(
            labels(&popup_rows(&fav)),
            [
                "Save current tabs to a New Favorite Tabs",
                "Configuration of Favorite Tabs"
            ]
        );
        fav.items = vec![
            FavoriteItem::Separator,
            setup("a"),
            FavoriteItem::Separator,
            FavoriteItem::Separator,
            FavoriteItem::Menu {
                name: "empty".into(),
                items: vec![FavoriteItem::Separator],
            },
            FavoriteItem::Menu {
                name: "m".into(),
                items: vec![setup("b"), FavoriteItem::Separator],
            },
            FavoriteItem::Separator,
        ];
        fav.last_loaded = "id-a".into();
        assert_eq!(
            labels(&popup_rows(&fav)),
            [
                "✓ a",
                "-",
                "m ▸",
                "-",
                "Reload the last Favorite Tabs loaded",
                "Resave on the last Favorite Tabs loaded",
                "-",
                "Save current tabs to a New Favorite Tabs",
                "Save current tabs over existing Favorite Tabs entry ▸",
                "-",
                "Configuration of Favorite Tabs"
            ]
        );
        assert_eq!(labels(&level_rows(&fav, &[5], false)), ["b"]);
        assert!(matches!(level_rows(&fav, &[], true)[0].1, Row::SaveOver(_)));
    }
}
