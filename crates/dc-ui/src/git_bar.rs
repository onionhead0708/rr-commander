// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The bar with git's commands under the toolbar (ADR-000173). It works on
//! the active panel; outside of a repository its buttons are grey, so that
//! the panels do not jump up and down from folder to folder.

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
    panel::FilePanel,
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

/// Why `command` cannot be used in `panel` now.
fn missing(command: &str, panel: &FilePanel, cx: &gpui::App) -> Option<&'static str> {
    if command == "cm_GitClone" {
        return None;
    }
    if panel.location().git().is_some() {
        let works = matches!(command, "cm_GitOpenVersion" | "cm_GitHistory");
        return (!works).then(|| tr("Not in an old version"));
    }
    match panel.repository() {
        None => Some(no_repository(cx)),
        Some(repository) if repository.read(cx).is_untrusted() => Some(tr("git: not trusted")),
        Some(_) => None,
    }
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
        let unfinished = panel
            .read(cx)
            .repository()
            .and_then(|repository| repository.read(cx).status()?.activity)
            .is_some();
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
                let missing = missing(command, panel.read(cx), cx);
                let hint = command_hint(command);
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
}
