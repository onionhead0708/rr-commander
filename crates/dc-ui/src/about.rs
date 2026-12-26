// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_About`: version, build and credits (ADR-000147; upstream
//! `TfrmAbout`, `doublecmd/src/fAbout.pas`).

use std::sync::{Arc, LazyLock};

use gpui::{
    AppContext as _, ClickEvent, ClipboardItem, Context, Entity, Image, ImageFormat, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _,
    input::{Textarea, TextareaState},
    link::Link,
};

use crate::{
    APP_NAME,
    buttons::{ButtonIcon, icon_button},
    dialog::Dialog,
    i18n::tr,
    location::off_ui,
    workspace::Workspace,
};

static ICON: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../../assets/icon/dblcmdr-512.png").to_vec(),
    ))
});

/// The project's public page (ADR-000159).
const HOMEPAGE: &str = env!("CARGO_PKG_REPOSITORY");

/// Upstream's developers without their addresses: nobody should write to
/// them about this program.
const CREDITS: &str = "\
Copyright (C) 2026 Raymond Chiu

This program is free software under the GNU General Public License, \
version 3 or later. It comes without any warranty.

RR Commander (dblcmdr) is an independent project, not made or supported \
by the Double Commander team. It follows the design of Double Commander, and \
uses its toolbar icons and translations. Double Commander is by:
  Alexander Koblov - author, core developer
  Rich Chang - developer
  Denis Bisson - developer
  Przemysław Nagay - core developer
  Dmitry Kolomiets - developer
  Radek Cervinka - author of Seksi Commander
  and its contributors and translators

Built with:
  GPUI by Zed Industries
  gpui-component by Longbridge
  and many other Rust libraries

Icons:
  Double Commander's own theme
  Lucide (https://lucide.dev)";

/// The dialog's state.
pub(crate) struct About {
    credits: Entity<TextareaState>,
    /// Name and version of the system, once known.
    system: String,
}

impl About {
    /// The lines under the name.
    fn facts(&self) -> Vec<String> {
        let mut facts = vec![format!("{} {}", tr("Version"), env!("CARGO_PKG_VERSION"))];
        let line =
            |label: &str, value: &str| (!value.is_empty()).then(|| format!("{label} {value}"));
        facts.extend(line("Commit", env!("DBLCMDR_COMMIT")));
        facts.extend(line(tr("Date"), env!("DBLCMDR_COMMIT_DATE")));
        facts.extend(line("Rust", env!("DBLCMDR_RUSTC")));
        facts.push(format!(
            "{}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
        facts.extend((!self.system.is_empty()).then(|| self.system.clone()));
        facts
    }
}

impl Workspace {
    pub(crate) fn open_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let credits = cx.new(|cx| TextareaState::new(window, cx).default_value(CREDITS));
        self.dialog = Some(Dialog::About(About {
            credits,
            system: String::new(),
        }));
        let system = off_ui(dc_platform::system::version);
        cx.spawn(async move |this, cx| {
            let Ok(system) = system.await else { return };
            this.update(cx, |this, cx| {
                if let Some(Dialog::About(about)) = &mut this.dialog {
                    about.system = system;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        window.focus(&self.dialog_focus, cx);
        // The main menu gives the focus back after it closed.
        let focus = self.dialog_focus.clone();
        window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        cx.notify();
    }

    pub(crate) fn render_about(
        &self,
        about: &About,
        body: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.theme().clone();
        let facts = about.facts();
        let copied = format!("{APP_NAME} (dblcmdr)\n{}\n", facts.join("\n"));
        let left = div()
            .w(px(200.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .child(gpui::img(ICON.clone()).size(px(80.0)))
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(APP_NAME),
            )
            .children(facts.into_iter().map(|line| div().text_sm().child(line)))
            .child(div().flex_1())
            .child(
                icon_button(
                    &theme,
                    "about-copy",
                    ButtonIcon::CopyText,
                    tr("Copy to clipboard"),
                    false,
                )
                .on_click(move |_: &ClickEvent, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                }),
            )
            .child(
                icon_button(&theme, "about-close", ButtonIcon::Cross, tr("Close"), true).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.cancel_dialog(window, cx);
                    }),
                ),
            );
        let right = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(Textarea::new(&about.credits).readonly(true).h(px(320.0)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .text_sm()
                    .child(format!("{APP_NAME}:"))
                    .child(Link::new("about-homepage").href(HOMEPAGE).child(HOMEPAGE)),
            );
        body.w(px(720.0))
            .child(tr("About"))
            .child(div().flex().flex_row().gap_4().child(left).child(right))
    }
}
