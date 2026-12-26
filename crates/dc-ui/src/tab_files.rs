// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Tabs in files (`cm_SaveTabs`, `cm_LoadTabs`; ADR-000123), in Double
//! Commander's format, and the commands around the Find Files windows.

use std::path::{Path, PathBuf};

use dc_config::TabsTarget;
use gpui::{Context, PathPromptOptions, Window};

use crate::{
    actions::param,
    config::Config,
    i18n::{tr, trf},
    location::{Location, file_task, home_dir},
    workspace::Workspace,
};

/// The file a command was given: `filename=…`, or a single parameter.
fn file_param(params: &[String]) -> Option<&str> {
    param(params, "filename")
        .or_else(|| params.first().map(String::as_str))
        .filter(|name| {
            !name.is_empty() && (!name.contains('=') || param(params, "filename").is_some())
        })
}

/// `text` as typed or configured: `~` is the home folder, and a relative
/// name is in `dir`.
fn file_path(text: &str, dir: &Path) -> PathBuf {
    match (text.strip_prefix("~/"), home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => dir.join(text),
    }
}

/// With the ending upstream's file dialogs look for.
fn with_ending(path: PathBuf) -> PathBuf {
    match path.extension() {
        Some(_) => path,
        None => path.with_extension("tab"),
    }
}

impl Workspace {
    /// The active panel's folder, or home.
    fn files_dir(&self, cx: &Context<Self>) -> PathBuf {
        match self.active_panel().read(cx).location() {
            Location::Local(dir) => dir.clone(),
            _ => home_dir().unwrap_or_else(|| "/".into()),
        }
    }

    /// `cm_SaveTabs [FILE]`, `filename=`, `savedirhistory=`.
    pub(crate) fn save_tabs_file(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = self.files_dir(cx);
        let history = match param(params, "savedirhistory") {
            Some(value) => matches!(value, "1" | "true" | "on" | "yes"),
            None => Config::get(cx).settings.session.history,
        };
        if let Some(name) = file_param(params) {
            return self.write_tabs_file(file_path(name, &dir), history, cx);
        }
        let chosen = cx.prompt_for_new_path(&dir, Some("tabs.tab"));
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            this.update_in(cx, |this, window, cx| match chosen {
                Ok(Ok(Some(path))) => this.write_tabs_file(with_ending(path), history, cx),
                Ok(Ok(None)) | Err(_) => {}
                // No file chooser here.
                Ok(Err(_)) => {
                    let suggested = dir.join("tabs.tab").display().to_string();
                    this.open_prompt(
                        tr("Save the tabs in the file:"),
                        &suggested,
                        false,
                        move |this, text, _, window, cx| {
                            let path = with_ending(file_path(text.trim(), &dir));
                            this.ask_and_write_tabs(path, history, window, cx);
                        },
                        window,
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    /// The system's file chooser asks before it replaces a file; here we do.
    fn ask_and_write_tabs(
        &mut self,
        path: PathBuf,
        history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let look = path.clone();
        let there = file_task(move || look.try_exists());
        cx.spawn_in(window, async move |this, cx| {
            let there = there.await.unwrap_or(true);
            this.update_in(cx, |this, window, cx| {
                if !there {
                    return this.write_tabs_file(path, history, cx);
                }
                this.open_confirm(
                    trf!("{} exists. Replace it?", path.display()),
                    move |this, _, cx| this.write_tabs_file(path.clone(), history, cx),
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    fn write_tabs_file(&mut self, path: PathBuf, history: bool, cx: &mut Context<Self>) {
        let tabs = self.saved_tabs(history, cx);
        let file = path.clone();
        let written = file_task(move || {
            dc_config::export_tabs_file(&file, &tabs).map_err(std::io::Error::other)
        });
        cx.spawn(async move |this, cx| {
            let message = match written.await {
                Ok(()) => trf!("Tabs saved in {}", path.display()),
                Err(err) => trf!("Tabs not saved: {err}", err),
            };
            this.update(cx, |this, cx| this.show_message(message, cx))
                .ok();
        })
        .detach();
    }

    /// `cm_LoadTabs [FILE]`, `filename=`, `loadleftto=`, `loadrightto=`,
    /// `keep=` (`left`, `right`, `active`, `inactive`, `both`, `none`).
    pub(crate) fn load_tabs_file(
        &mut self,
        params: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = |key: &str, default| {
            param(params, key)
                .and_then(TabsTarget::from_name)
                .unwrap_or(default)
        };
        let targets = [
            target("loadleftto", TabsTarget::Left),
            target("loadrightto", TabsTarget::Right),
            target("keep", TabsTarget::None),
        ];
        let dir = self.files_dir(cx);
        if let Some(name) = file_param(params) {
            return self.read_tabs_file(file_path(name, &dir), targets, window, cx);
        }
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Load").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            this.update_in(cx, |this, window, cx| match chosen {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        this.read_tabs_file(path, targets, window, cx);
                    }
                }
                Ok(Ok(None)) | Err(_) => {}
                Ok(Err(_)) => {
                    let suggested = dir.join("tabs.tab").display().to_string();
                    this.open_prompt(
                        tr("Load the tabs of the file:"),
                        &suggested,
                        false,
                        move |this, text, _, window, cx| {
                            let path = file_path(text.trim(), &dir);
                            this.read_tabs_file(path, targets, window, cx);
                        },
                        window,
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    fn read_tabs_file(
        &mut self,
        path: PathBuf,
        targets: [TabsTarget; 3],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = path.display().to_string();
        let read =
            file_task(move || dc_config::import_tabs_file(&path).map_err(std::io::Error::other));
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            this.update_in(cx, |this, window, cx| match read {
                Ok(tabs) if tabs.left.tabs.is_empty() && tabs.right.tabs.is_empty() => {
                    this.show_message(tr("There are no tabs in this file").into(), cx)
                }
                Ok(tabs) => {
                    // An entry that keeps its history would lose it.
                    this.save_current_favorite_if_needed(cx);
                    let left_active = this.active == crate::workspace::SideId::Left;
                    let [left, right, keep] = targets.map(|t| t.resolve(left_active));
                    this.show_saved_tabs(tabs, (left, right, keep), None, window, cx);
                    this.show_message(trf!("Tabs loaded from {}", shown), cx);
                }
                Err(err) => this.show_message(trf!("Tabs not loaded: {err}", err), cx),
            })
            .ok();
        })
        .detach();
    }

    // --- Find Files windows ---------------------------------------------------

    /// Forgets the windows that were closed.
    fn open_searches(&mut self, cx: &mut Context<Self>) -> usize {
        self.find_windows
            .retain(|(handle, _)| handle.update(cx, |_, _, _| ()).is_ok());
        self.find_windows.len()
    }

    /// `cm_ViewSearches`: the Find Files windows, one to be chosen.
    pub(crate) fn view_searches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_searches(cx) == 0 {
            return self.show_message(tr("Sorry, no \"Find files\" window yet...").into(), cx);
        }
        let (rows, handles): (Vec<_>, Vec<_>) = self
            .find_windows
            .iter()
            .filter_map(|(handle, view)| Some((view.upgrade()?.read(cx).summary(cx), *handle)))
            .unzip();
        let at = self.at_list(self.active);
        self.open_menu(
            tr("List of \"Find files\" windows"),
            rows,
            0,
            Some(at),
            move |_, index, _, cx| {
                if let Some(handle) = handles.get(index) {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                }
            },
            window,
            cx,
        );
    }

    /// `cm_DeleteSearches`: stops the searches and closes their windows.
    pub(crate) fn close_searches(&mut self, cx: &mut Context<Self>) {
        if self.open_searches(cx) == 0 {
            return self.show_message(tr("Sorry, no \"Find files\" window yet...").into(), cx);
        }
        for (handle, _) in self.find_windows.drain(..) {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        let params = |list: &[&str]| list.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
        assert_eq!(file_param(&params(&["my.tab"])), Some("my.tab"));
        assert_eq!(
            file_param(&params(&["keep=left", "filename=a=b.tab"])),
            Some("a=b.tab")
        );
        // Only settings: a file is asked for.
        assert_eq!(file_param(&params(&["keep=left"])), None);
        assert_eq!(file_param(&[]), None);
        let dir = Path::new("/work");
        assert_eq!(file_path("a.tab", dir), Path::new("/work/a.tab"));
        assert_eq!(file_path("/x/a.tab", dir), Path::new("/x/a.tab"));
        assert_eq!(with_ending("/x/a".into()), Path::new("/x/a.tab"));
        assert_eq!(with_ending("/x/a.xml".into()), Path::new("/x/a.xml"));
    }
}
