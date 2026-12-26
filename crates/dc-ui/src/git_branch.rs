// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_GitSwitch`: the branches, to switch to one or make a new one
//! (ADR-000166). Typing narrows the list.

use dc_git::Switch;
use gpui::{Context, Entity, Window};

use crate::{
    config::Config,
    git::{NO_GIT, Repository, error_text, git, no_repository},
    git_remote::Remote,
    i18n::{tr, trf},
    pick_list::Picked,
    workspace::{SideId, Workspace},
};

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
            return self.show_message(no_repository(cx).into(), cx);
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
                let rows = all
                    .iter()
                    .map(|branch| match branch {
                        Switch::From { remote, name } => {
                            (name.clone(), trf!("only on the server {remote}", remote))
                        }
                        branch => (branch.name().to_owned(), String::new()),
                    })
                    .collect();
                this.open_pick_list(
                    trf!("Switch branch (now: {now})", now),
                    rows,
                    tr("New branch..."),
                    move |this, picked, window, cx| match picked {
                        Picked::Row(row) => {
                            let what = Remote::Switch(all[row].clone());
                            this.git_remote_of(repository.clone(), what, window, cx)
                        }
                        Picked::Other(typed) => {
                            this.git_new_branch(repository.clone(), &typed, window, cx)
                        }
                    },
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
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
}
