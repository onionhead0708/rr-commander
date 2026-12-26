// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The options of the copy/move dialog (ADR-000115; upstream
//! `TfrmCopyDlg`, `doublecmd/src/fcopymovedlg.pas`, with
//! `doublecmd/src/filesources/filesystem/ffilesystemcopymoveoperationoptions.pas`).
//! They start as the settings say and hold for this one operation, unless
//! they are kept as the default.

use dc_config::FileOperations;
use dc_core::options::{DirExists, FileExists, PropertyErrors, Symlinks};
use gpui::{
    App, AppContext as _, BorrowAppContext as _, ClickEvent, Context, Entity, IntoElement, Render,
    SharedString, Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, IndexPath,
    checkbox::Checkbox,
    select::{Select, SelectEvent, SelectState},
};

use crate::{config::Config, i18n::tr, ops::Transfer};

type Choice = Entity<SelectState<Vec<SharedString>>>;

const FILE_EXISTS: [(FileExists, &str); 8] = [
    (FileExists::Ask, "Ask"),
    (FileExists::Overwrite, "Overwrite"),
    (FileExists::OverwriteOlder, "Overwrite Older"),
    (FileExists::OverwriteSmaller, "Overwrite smaller"),
    (FileExists::OverwriteLarger, "Overwrite larger"),
    (FileExists::Skip, "Skip"),
    (FileExists::AutoRenameSource, "Auto-rename"),
    (FileExists::AutoRenameTarget, "Rename existing"),
];
const DIR_EXISTS: [(DirExists, &str); 3] = [
    (DirExists::Ask, "Ask"),
    (DirExists::CopyInto, "Merge"),
    (DirExists::Skip, "Skip"),
];
const SYMLINKS: [(Symlinks, &str); 3] = [
    (Symlinks::Ask, "Ask"),
    (Symlinks::Follow, "Copy what they point to"),
    (Symlinks::DontFollow, "Copy the links"),
];

const PROPERTY_ERRORS: [(PropertyErrors, &str); 3] = [
    (PropertyErrors::Ask, "Ask"),
    (PropertyErrors::DontSet, "Don't set anymore"),
    (PropertyErrors::Ignore, "Ignore errors"),
];

/// The form.
pub(crate) struct TransferForm {
    transfer: Transfer,
    settings: FileOperations,
    /// Whether the options are shown.
    open: bool,
    /// Keep them for the next operations.
    keep: bool,
    file_exists: Choice,
    dir_exists: Choice,
    symlinks: Choice,
    property_errors: Choice,
    _subscriptions: Vec<Subscription>,
}

impl TransferForm {
    pub fn new(transfer: Transfer, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Config::get(cx).settings.file_operations.clone();
        fn state<T: PartialEq>(
            list: &[(T, &'static str)],
            now: T,
            window: &mut Window,
            cx: &mut Context<TransferForm>,
        ) -> Choice {
            let items = list.iter().map(|(_, text)| tr(text).into()).collect();
            let at = list.iter().position(|(value, _)| *value == now);
            let at = IndexPath::new(at.unwrap_or(0));
            cx.new(|cx| SelectState::new(items, Some(at), window, cx))
        }
        let file_exists = state(&FILE_EXISTS, settings.file_exists, window, cx);
        let dir_exists = state(&DIR_EXISTS, settings.dir_exists, window, cx);
        let symlinks = state(&SYMLINKS, settings.symlinks, window, cx);
        let property_errors = state(&PROPERTY_ERRORS, settings.property_errors, window, cx);
        let mut subscriptions = Vec::new();
        for choice in [&file_exists, &dir_exists, &symlinks, &property_errors] {
            subscriptions.push(cx.subscribe(
                choice,
                |this: &mut Self, _, _: &SelectEvent<Vec<SharedString>>, cx| this.read(cx),
            ));
        }
        Self {
            transfer,
            settings,
            open: false,
            keep: false,
            file_exists,
            dir_exists,
            symlinks,
            property_errors,
            _subscriptions: subscriptions,
        }
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let at =
            |choice: &Choice, cx: &App| choice.read(cx).selected_index(cx).map_or(0, |i| i.row);
        self.settings.file_exists = FILE_EXISTS[at(&self.file_exists, cx)].0;
        self.settings.dir_exists = DIR_EXISTS[at(&self.dir_exists, cx)].0;
        self.settings.symlinks = SYMLINKS[at(&self.symlinks, cx)].0;
        self.settings.property_errors = PROPERTY_ERRORS[at(&self.property_errors, cx)].0;
        cx.notify();
    }

    /// What was chosen; kept as the default if that was ticked.
    pub fn settings(&self, cx: &mut App) -> Result<FileOperations, String> {
        if self.keep {
            let chosen = self.settings.clone();
            cx.update_global::<Config, _>(|config, _| {
                config.settings.file_operations = chosen;
                config.save()
            })
            .map_err(|err| err.to_string())?;
        }
        Ok(self.settings.clone())
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        cx.notify();
    }
}

impl Render for TransferForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let head = div()
            .id("transfer-options")
            .cursor_pointer()
            .text_color(theme.muted_foreground)
            .hover(|line| line.text_color(theme.foreground))
            .child(format!(
                "{} {}",
                if self.open { "▾" } else { "▸" },
                tr("Options (F2)")
            ))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle(cx)));
        let form = div().flex().flex_col().gap_1().child(head);
        if !self.open {
            return form;
        }
        let line = |text: &'static str, choice: &Choice| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().w(px(200.0)).flex_none().child(tr(text)))
                .child(div().flex_1().child(Select::new(choice)))
        };
        let check = |id: &'static str,
                     text: &'static str,
                     field: fn(&mut FileOperations) -> &mut bool,
                     cx: &mut Context<Self>| {
            let mut now = self.settings.clone();
            Checkbox::new(id)
                .label(tr(text))
                .checked(*field(&mut now))
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    let on = field(&mut this.settings);
                    *on = !*on;
                    cx.notify();
                }))
        };
        let copy = self.transfer == Transfer::Copy;
        form.child(line("When file exists", &self.file_exists))
            .child(line("When directory exists", &self.dir_exists))
            .when(copy, |form| {
                form.child(line("Symbolic links", &self.symlinks))
            })
            .child(line("When cannot set property", &self.property_errors))
            .child(check(
                "t-links",
                "Correct links",
                |s| &mut s.correct_links,
                cx,
            ))
            .child(check(
                "t-attr",
                "Copy attributes",
                |s| &mut s.copy_attributes,
                cx,
            ))
            .child(check("t-time", "Copy date/time", |s| &mut s.copy_time, cx))
            .child(check(
                "t-owner",
                "Copy ownership",
                |s| &mut s.copy_ownership,
                cx,
            ))
            .child(check(
                "t-xattr",
                "Copy extended attributes",
                |s| &mut s.copy_xattrs,
                cx,
            ))
            .child(
                check(
                    "t-ro",
                    "Drop the read-only flag on copies",
                    |s| &mut s.drop_read_only,
                    cx,
                )
                .disabled(!self.settings.copy_attributes),
            )
            .child(check(
                "t-space",
                "Check free space",
                |s| &mut s.check_free_space,
                cx,
            ))
            .when(cfg!(target_os = "linux"), |form| {
                form.child(check(
                    "t-reserve",
                    "Reserve space",
                    |s| &mut s.reserve_space,
                    cx,
                ))
            })
            .child(check(
                "t-verify",
                "Verify: read each copy back and compare it",
                |s| &mut s.verify,
                cx,
            ))
            .child(
                Checkbox::new("t-keep")
                    .label(tr("Keep these options as the default"))
                    .checked(self.keep)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.keep = !this.keep;
                        cx.notify();
                    })),
            )
    }
}
