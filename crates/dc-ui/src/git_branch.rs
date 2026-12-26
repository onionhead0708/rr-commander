// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_GitSwitch`: the branches, to switch to one or make a new one
//! (ADR-000166). Typing narrows the list.

use dc_git::Switch;
use gpui::{
    ClickEvent, Context, Entity, KeyDownEvent, ScrollStrategy, UniformListScrollHandle, Window,
    div, prelude::*, px, uniform_list,
};
use gpui_component::ActiveTheme as _;

use crate::{
    config::Config,
    dialog::Dialog,
    git::{NO_GIT, NO_REPOSITORY, Repository, error_text, git},
    git_remote::Remote,
    i18n::{tr, trf},
    workspace::{SideId, Workspace},
};

/// The list as it is shown.
pub(crate) struct BranchList {
    repository: Entity<Repository>,
    title: String,
    typed: String,
    all: Vec<Switch>,
    /// Those that fit what was typed; `None` is "New branch...".
    shown: Vec<Option<Switch>>,
    selected: usize,
    scroll: UniformListScrollHandle,
}

/// The branches with every word of `typed` in their name, and the row for a
/// new one.
fn fitting(all: &[Switch], typed: &str) -> Vec<Option<Switch>> {
    let typed = typed.to_lowercase();
    let words: Vec<&str> = typed.split_whitespace().collect();
    let fits = |branch: &&Switch| {
        let name = full_name(branch).to_lowercase();
        words.iter().all(|word| name.contains(word))
    };
    let mut shown: Vec<_> = all.iter().filter(fits).cloned().map(Some).collect();
    shown.push(None);
    shown
}

fn full_name(branch: &Switch) -> String {
    match branch {
        Switch::From { remote, name } => format!("{remote}/{name}"),
        branch => branch.name().to_owned(),
    }
}

impl BranchList {
    fn narrow(&mut self) {
        self.shown = fitting(&self.all, &self.typed);
        self.select(0);
    }

    fn select(&mut self, row: usize) {
        self.selected = row.min(self.shown.len().saturating_sub(1));
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
    }
}

impl Workspace {
    /// A click on the branch under the panel, or on what is wrong there.
    pub(crate) fn git_line_clicked(
        &mut self,
        side: SideId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repository = self.side_panel(side).read(cx).repository().cloned();
        match repository {
            Some(repository) if repository.read(cx).status().is_some() => {
                self.git_switch(Some(repository), window, cx)
            }
            _ => self.show_git_problem(side, window, cx),
        }
    }

    /// `cm_GitSwitch`; for the active panel without `repository`.
    pub(crate) fn git_switch(
        &mut self,
        repository: Option<Entity<Repository>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = || self.active_panel().read(cx).repository().cloned();
        let Some(repository) = repository.or_else(active) else {
            return self.show_message(tr(NO_REPOSITORY).into(), cx);
        };
        let repo = repository.read(cx).repo().clone();
        let program = Config::get(cx).settings.git.program.clone();
        let work = crate::location::file_task(move || {
            let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
            git.branches(&repo).map_err(error_text)
        });
        cx.spawn_in(window, async move |this, cx| {
            let branches = work.await;
            this.update_in(cx, |this, window, cx| {
                let all = match branches {
                    Ok(all) => all,
                    Err(err) => return this.show_message(err, cx),
                };
                // Something else was opened while git was working.
                if this.dialog.is_some() {
                    return;
                }
                let now = repository.read(cx).line().unwrap_or_default();
                let mut list = BranchList {
                    repository,
                    title: trf!("Switch branch (now: {now})", now),
                    typed: String::new(),
                    all,
                    shown: Vec::new(),
                    selected: 0,
                    scroll: UniformListScrollHandle::new(),
                };
                list.narrow();
                this.dialog = Some(Dialog::Branches(list));
                window.focus(&this.dialog_focus, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn on_branch_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Dialog::Branches(list)) = &mut self.dialog else {
            return;
        };
        let now = list.selected;
        match event.keystroke.key.as_str() {
            "escape" => {
                self.cancel_dialog(window, cx);
            }
            "enter" => self.choose_branch(now, window, cx),
            "up" => list.select(now.saturating_sub(1)),
            "down" => list.select(now + 1),
            "pageup" => list.select(now.saturating_sub(10)),
            "pagedown" => list.select(now + 10),
            "home" => list.select(0),
            "end" => list.select(usize::MAX),
            "backspace" => {
                list.typed.pop();
                list.narrow();
            }
            _ => {
                let modifiers = event.keystroke.modifiers;
                if !modifiers.control
                    && !modifiers.alt
                    && !modifiers.platform
                    && let Some(text) = &event.keystroke.key_char
                {
                    list.typed.push_str(text);
                    list.narrow();
                }
            }
        }
        cx.notify();
    }

    fn choose_branch(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Branches(list)) = &self.dialog else {
            return;
        };
        let Some(branch) = list.shown.get(row).cloned() else {
            return;
        };
        let (repository, typed) = (list.repository.clone(), list.typed.trim().to_owned());
        self.dialog = None;
        self.focus_active(window, cx);
        match branch {
            Some(branch) => self.git_remote_of(repository, Remote::Switch(branch), window, cx),
            None => self.git_new_branch(repository, &typed, window, cx),
        }
        cx.notify();
    }

    /// Asks for the name of a new branch.
    pub(crate) fn git_new_branch(
        &mut self,
        repository: Entity<Repository>,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            tr("Name of the new branch, which starts at the current commit"),
            name,
            false,
            move |this, name, _, window, cx| {
                let name = name.trim();
                if !name.is_empty() {
                    let what = Remote::Switch(Switch::New(name.to_owned()));
                    this.git_remote_of(repository.clone(), what, window, cx);
                }
            },
            window,
            cx,
        );
    }

    pub(crate) fn render_branches(
        &self,
        list: &BranchList,
        body: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.theme().clone();
        let rows: Vec<_> = list
            .shown
            .iter()
            .map(|branch| match branch {
                Some(Switch::From { remote, name }) => {
                    (name.clone(), trf!("only on the server {remote}", remote))
                }
                Some(branch) => (branch.name().to_owned(), String::new()),
                None => (tr("New branch...").to_owned(), String::new()),
            })
            .collect();
        let (selected, count) = (list.selected, rows.len());
        let typed = match list.typed.is_empty() {
            true => div()
                .text_color(theme.muted_foreground)
                .child(tr("Type a part of the name")),
            false => div().child(format!("{}▏", list.typed)),
        };
        body.child(list.title.clone())
            .child(
                typed
                    .px_2()
                    .py_1()
                    .border_1()
                    .border_color(theme.border)
                    .rounded_sm(),
            )
            .child(
                uniform_list(
                    "branches",
                    count,
                    cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                        let theme = cx.theme().clone();
                        range
                            .map(|row| {
                                let (name, detail) = &rows[row];
                                div()
                                    .id(("branch", row))
                                    .h(px(22.0))
                                    .w_full()
                                    .px_2()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .whitespace_nowrap()
                                    .cursor_pointer()
                                    .when(row == selected, |line| line.bg(theme.list_active))
                                    .when(row != selected, |line| {
                                        line.hover(|line| line.bg(theme.list_hover))
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .child(name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(theme.muted_foreground)
                                            .child(detail.clone()),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.choose_branch(row, window, cx)
                                        },
                                    ))
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&list.scroll)
                .h(px(22.0 * count.clamp(4, 14) as f32)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_narrows_the_list() {
        let all = [
            Switch::To("main".into()),
            Switch::To("fix/Login".into()),
            Switch::From {
                remote: "origin".into(),
                name: "login-page".into(),
            },
        ];
        assert_eq!(fitting(&all, "").len(), 4);
        assert_eq!(fitting(&all, "login").len(), 3);
        assert_eq!(fitting(&all, "ORIGIN log"), [Some(all[2].clone()), None]);
        assert_eq!(fitting(&all, "new"), [None]);
    }
}
