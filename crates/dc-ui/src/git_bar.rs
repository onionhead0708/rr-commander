// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The bar with git's commands under the toolbar (ADR-000173). It works on
//! the active panel. A button with nothing to do for the selected files or
//! the repository is grey; outside of a repository all are, so that the
//! panels do not jump up and down from folder to folder.

use dc_git::State;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, tooltip::Tooltip};

use crate::{
    config::Config,
    git::no_repository,
    i18n::tr,
    line_icons::device_pixels,
    panel::{FilePanel, actions, comparisons},
    toolbar::{build_command, command_hint, tool_icon},
    workspace::Workspace,
};

/// The buttons in their groups.
const GROUPS: &[&[&str]] = &[
    &["cm_GitFetch", "cm_GitPull", "cm_GitPush"],
    &["cm_GitStage", "cm_GitUnstage", "cm_GitDiscard"],
    &["cm_GitCommit"],
    &["cm_GitSwitch", "cm_GitStashSave", "cm_GitStashList"],
    &["cm_GitDiffHead", "cm_GitHistory", "cm_GitShowChanged"],
    &["cm_GitOpenVersion"],
    &["cm_GitClone"],
];

/// Only while a merge or the like is not finished.
const UNFINISHED: &[&str] = &["cm_GitResolve", "cm_GitContinue", "cm_GitAbort"];

/// What the buttons go by.
#[derive(Default)]
struct Situation {
    /// The selected files together.
    selection: State,
    /// The file under the cursor; `None` on a folder.
    file: Option<State>,
    /// Nothing changed in the whole repository.
    clean: bool,
    conflicts: bool,
    /// Commits the server does not have; `None` if it has no such branch.
    ahead: Option<u32>,
    unfinished: bool,
}

/// Why `command` has nothing to do now.
fn idle(command: &str, now: &Situation) -> Option<&'static str> {
    let without = |why| (!actions(now.selection).contains(&command)).then_some(why);
    match command {
        "cm_GitStage" => without(tr("nothing to stage")),
        "cm_GitUnstage" => without(tr("nothing staged")),
        "cm_GitDiscard" => without(tr("no changes to discard")),
        "cm_GitDiffHead" | "cm_GitHistory" | "cm_GitResolve" => {
            let Some(file) = now.file else {
                return Some(tr("only for a file"));
            };
            let (works, why) = match command {
                "cm_GitDiffHead" => (comparisons(file).contains(&command), tr("not changed")),
                "cm_GitHistory" => (!file.untracked && !file.ignored, tr("not in git")),
                _ => (file.conflict, tr("no conflict")),
            };
            (!works).then_some(why)
        }
        "cm_GitStashSave" if now.unfinished => Some(tr("a merge or rebase is not finished")),
        "cm_GitStashSave" | "cm_GitShowChanged" => now.clean.then(|| tr("no changes")),
        "cm_GitPush" => (now.ahead == Some(0)).then(|| tr("nothing to push")),
        "cm_GitContinue" => now.conflicts.then(|| tr("there are conflicts")),
        // Commit can also amend; what the server or the stash has is not
        // known without asking.
        _ => None,
    }
}

/// Why `command` cannot be used in `panel` now.
fn missing(
    command: &str,
    panel: &FilePanel,
    now: Option<&Situation>,
    cx: &gpui::App,
) -> Option<&'static str> {
    if command == "cm_GitClone" {
        return None;
    }
    if panel.location().git().is_some() {
        let works = matches!(command, "cm_GitOpenVersion" | "cm_GitHistory");
        return (!works).then(|| tr("not in an old version"));
    }
    match panel.repository() {
        // Back from the list, whatever became of the files.
        _ if command == "cm_GitShowChanged" && panel.shows_changed() => None,
        None => Some(no_repository(cx)),
        Some(repository) if repository.read(cx).is_untrusted() => Some(tr("git: not trusted")),
        // Without a status yet, the command finds out itself.
        Some(_) => now.and_then(|now| idle(command, now)),
    }
}

fn situation(panel: &FilePanel, cx: &gpui::App) -> Option<Situation> {
    let status = panel.repository()?.read(cx).status()?;
    let row = panel.model().cursor_or_gone();
    let on_file = row.is_some_and(|row| !row.entry.is_dir_like());
    Some(Situation {
        selection: panel.selection_state(cx),
        file: panel
            .git_file(cx)
            .filter(|_| on_file)
            .map(|(_, state)| state),
        clean: status.is_clean(),
        conflicts: status.has_conflicts(),
        ahead: status.head.ahead_behind.map(|(ahead, _)| ahead),
        unfinished: status.activity.is_some(),
    })
}

impl Workspace {
    /// The bar, unless it or all of git is switched off.
    pub(crate) fn render_git_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let settings = &Config::get(cx).settings;
        if !settings.git.enabled || !settings.git.toolbar {
            return None;
        }
        let (icon_size, flat) = (settings.toolbar.icon_size, settings.toolbar.flat);
        let size = settings.toolbar.button_size.max(icon_size + 4) as f32;
        let scale = window.scale_factor();
        let theme = cx.theme().clone();
        let panel = self.active_panel().clone();
        let now = situation(panel.read(cx), cx);
        let unfinished = now.as_ref().is_some_and(|now| now.unfinished);
        let mut row = div()
            .id("git-bar")
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .px_1()
            .py(px(1.0))
            .flex_none();
        let groups = unfinished.then_some(UNFINISHED);
        // At the end: the other buttons keep their places.
        let groups = GROUPS.iter().copied().chain(groups);
        for (index, group) in groups.enumerate() {
            if index > 0 {
                row = row.child(
                    div()
                        .mx(px(3.0))
                        .w(px(1.0))
                        .h(px(size * 0.7))
                        .bg(crate::style::frame(&theme)),
                );
            }
            for &command in group {
                let missing = missing(command, panel.read(cx), now.as_ref(), cx);
                let on = command == "cm_GitShowChanged" && panel.read(cx).shows_changed();
                let hint = match on {
                    true => tr("Back from the changed files to the folder").to_owned(),
                    false => command_hint(command),
                };
                let hint = match missing {
                    Some(why) => format!("{hint} ({why})"),
                    None => hint,
                };
                let action = build_command(command, &[], cx);
                let icon = tool_icon(command, icon_size, scale, cx);
                // Whole device pixels, as the icons are drawn for them.
                let shown = device_pixels(icon_size as f32, scale) as f32 / scale;
                let button = div()
                    .id(command)
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(size))
                    .rounded_sm()
                    .when(on, |b| b.bg(crate::style::pressed(&theme)))
                    .when(!flat, |b| b.border_1().border_color(theme.border))
                    .children(icon.map(|icon| icon.element(shown)))
                    .tooltip(move |window, cx| {
                        let tip = Tooltip::new(hint.clone());
                        match &action {
                            Some(action) => tip.action(action.as_ref(), None),
                            None => tip,
                        }
                        .build(window, cx)
                    });
                row = row.child(match missing {
                    Some(_) => button.opacity(0.35),
                    None => button
                        .cursor_pointer()
                        .hover(|b| b.bg(crate::style::hovered(&theme)))
                        .active(|b| b.bg(crate::style::pressed(&theme)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_tool_command(command, &[], window, cx)
                        })),
                });
            }
        }
        Some(row.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_button_has_an_icon_and_a_command() {
        for command in GROUPS.iter().copied().flatten().chain(UNFINISHED) {
            assert!(crate::toolbar::implemented(command), "{command}");
            assert!(
                crate::line_icons::line_icon(command, false, 16).is_some(),
                "{command}"
            );
        }
    }

    #[test]
    fn buttons_follow_the_status() {
        let grey = |now: &Situation| -> Vec<&str> {
            let all = GROUPS.iter().copied().flatten().chain(UNFINISHED);
            all.copied().filter(|c| idle(c, now).is_some()).collect()
        };
        let file = |state: State| Situation {
            selection: state,
            file: Some(state),
            ahead: Some(1),
            ..Default::default()
        };
        let changed = State {
            changed: true,
            ..Default::default()
        };
        let staged = State {
            staged: true,
            ..Default::default()
        };
        assert_eq!(grey(&file(changed)), ["cm_GitUnstage", "cm_GitResolve"]);
        assert_eq!(
            grey(&file(staged)),
            ["cm_GitStage", "cm_GitDiscard", "cm_GitResolve"]
        );
        let both = State {
            changed: true,
            ..staged
        };
        assert_eq!(grey(&file(both)), ["cm_GitResolve"]);
        // Everything committed and pushed, on a folder.
        let done = Situation {
            clean: true,
            ahead: Some(0),
            ..Default::default()
        };
        let left = ["cm_GitFetch", "cm_GitPull", "cm_GitCommit", "cm_GitSwitch"];
        assert!(left.iter().all(|c| idle(c, &done).is_none()));
        for command in ["cm_GitPush", "cm_GitStashSave", "cm_GitHistory"] {
            assert!(idle(command, &done).is_some(), "{command}");
        }
    }

    /// Writes the pictures of `docs/git.md`, as the program draws them:
    /// `cargo test -p dc-ui pictures_for_the_docs -- --ignored`
    #[test]
    #[ignore = "writes into docs/"]
    fn pictures_for_the_docs() {
        use crate::git::Sign;
        use dc_git::Mark;
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/images/git");
        std::fs::create_dir_all(dir).unwrap();
        let write = |name: &str, bytes: &[u8]| {
            std::fs::write(format!("{dir}/{name}.svg"), bytes).unwrap();
        };
        for (name, sign) in [
            ("sign-changed", Sign::Status(Mark::Changed)),
            ("sign-staged", Sign::Status(Mark::Staged)),
            ("sign-mixed", Sign::Status(Mark::Mixed)),
            ("sign-untracked", Sign::Status(Mark::Untracked)),
            ("sign-conflict", Sign::Status(Mark::Conflict)),
            ("sign-repository", Sign::Repository),
            ("sign-deleted", Sign::Deleted),
        ] {
            write(name, sign.picture(false, 40).bytes());
        }
        for command in GROUPS.iter().copied().flatten().chain(UNFINISHED) {
            let icon = crate::line_icons::line_icon(command, false, 40).unwrap();
            let name = command.trim_start_matches("cm_Git").to_lowercase();
            write(&format!("button-{name}"), icon.bytes());
        }
    }
}
