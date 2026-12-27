// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The buttons that end a dialog: an icon of our own with the text
//! (`assets/buttons`), in the order of the desktop (ADR-000160).

use std::sync::LazyLock;

use dc_core::ask::Choice;
use gpui::{
    AnyElement, App, Div, Hsla, IntoElement, ParentElement as _, RenderOnce, SharedString,
    Stateful, Styled as _, Window, div, px, rgb, svg,
};
use gpui_component::Theme;

use crate::dialog::button_frame;

/// What a button does; gives its icon's colour in a light theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Goes on.
    Go,
    /// Ends, or takes away.
    Stop,
    /// Replaces something.
    Careful,
    /// Anything else.
    Neutral,
}

impl Kind {
    /// The colours of the toolbar's icons (ADR-000088): one light grey in a
    /// dark theme.
    fn colour(self, dark: bool) -> Hsla {
        rgb(match self {
            _ if dark => 0xd6dae2,
            Kind::Go => 0x16a34a,
            Kind::Stop => 0xdc2626,
            Kind::Careful => 0xd97706,
            Kind::Neutral => 0x2563eb,
        })
        .into()
    }
}

macro_rules! icons {
    ($($name:ident => $file:literal, $kind:ident, $doc:literal;)*) => {
        /// The icon of a dialog button.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        // The dialog of the trash is not on macOS.
        #[cfg_attr(target_os = "macos", allow(dead_code))]
        pub(crate) enum ButtonIcon {
            $(#[doc = $doc] $name,)*
        }

        impl ButtonIcon {
            #[cfg(test)]
            const ALL: &[Self] = &[$(Self::$name),*];

            fn svg(self) -> &'static [u8] {
                match self {
                    $(Self::$name => include_bytes!(concat!("../assets/buttons/", $file, ".svg")),)*
                }
            }

            fn kind(self) -> Kind {
                match self {
                    $(Self::$name => Kind::$kind,)*
                }
            }
        }
    };
}

icons! {
    Check => "check", Go, "OK, Yes.";
    Apply => "apply", Go, "Apply and stay.";
    Cross => "cross", Stop, "Cancel, Close.";
    No => "no", Stop, "No, where Cancel is something else.";
    Stop => "stop", Stop, "Abort, Stop.";
    Queue => "queue", Neutral, "Into the queue.";
    Play => "play", Go, "Start, Resume.";
    Pause => "pause", Neutral, "Pause.";
    Skip => "skip", Neutral, "Skip, Ignore.";
    SkipAll => "skip-all", Neutral, "The same for all.";
    Overwrite => "overwrite", Careful, "Overwrite.";
    Rename => "rename", Neutral, "Another name.";
    Plus => "plus", Go, "Append.";
    Merge => "merge", Neutral, "One folder of two.";
    Again => "again", Neutral, "Retry, back to the start.";
    Save => "save", Neutral, "Save.";
    Trash => "trash", Stop, "Delete.";
    PutBack => "put-back", Go, "Out of the trash.";
    Connect => "connect", Go, "Connect.";
    Upload => "upload", Neutral, "To the server.";
    Trust => "trust", Go, "Trust from now on.";
    Compare => "compare", Neutral, "Compare.";
    Sync => "sync", Neutral, "Synchronize.";
    CopyText => "copy-text", Neutral, "To the clipboard.";
    GoTo => "go-to", Neutral, "Go there.";
    Panel => "panel", Neutral, "Into a panel.";
    List => "list", Neutral, "Show the list.";
    Stash => "stash", Neutral, "Into the stash.";
    Search => "search", Neutral, "Search.";
}

impl ButtonIcon {
    /// The icon for an answer to an operation's question.
    pub(crate) fn of_choice(choice: Choice) -> Self {
        match choice {
            Choice::Yes | Choice::All => Self::Check,
            Choice::No => Self::No,
            Choice::Cancel => Self::Cross,
            Choice::Abort => Self::Stop,
            Choice::Overwrite
            | Choice::OverwriteAll
            | Choice::OverwriteOlder
            | Choice::OverwriteSmaller
            | Choice::OverwriteLarger => Self::Overwrite,
            Choice::Append => Self::Plus,
            Choice::Resume => Self::Play,
            Choice::AutoRenameSource | Choice::AutoRenameTarget | Choice::RenameSource => {
                Self::Rename
            }
            Choice::Skip | Choice::Ignore => Self::Skip,
            Choice::SkipAll | Choice::IgnoreAll => Self::SkipAll,
            Choice::CopyInto | Choice::CopyIntoAll => Self::Merge,
            Choice::Retry => Self::Again,
        }
    }
}

/// A dialog button with an icon before its text.
pub(crate) fn icon_button(
    theme: &Theme,
    id: impl Into<SharedString>,
    icon: ButtonIcon,
    label: impl Into<SharedString>,
    primary: bool,
) -> Stateful<Div> {
    let colour = if primary {
        theme.primary_foreground
    } else {
        icon.kind().colour(theme.is_dark())
    };
    button_frame(theme, id.into(), primary)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .justify_center()
        .gap_1p5()
        .child(
            svg()
                .data(icon.svg())
                .size(px(14.0))
                .flex_none()
                .text_color(colour),
        )
        .child(label.into())
}

/// What a button is for in its dialog; gives its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// Does what the dialog is for.
    Accept,
    /// Any other way to go on.
    Other,
    /// Applies the changes and leaves the window open.
    Apply,
    /// Leaves the dialog.
    Cancel,
}

/// Which order the desktop uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    /// macOS and GNOME: what the dialog is for at the right end, Cancel left
    /// of it.
    AcceptLast,
    /// Windows and KDE: OK, others, Cancel, Apply.
    AcceptFirst,
}

/// The environment does not change while the program runs.
static ORDER: LazyLock<Order> = LazyLock::new(|| {
    if cfg!(windows) || (cfg!(target_os = "linux") && dc_platform::apps::is_kde()) {
        Order::AcceptFirst
    } else {
        Order::AcceptLast
    }
});

/// Puts `buttons` in `order`; those of one role stay as they are.
fn arrange<T>(buttons: &mut [(Role, T)], order: Order) {
    buttons.sort_by_key(|(role, _)| match (order, role) {
        (Order::AcceptLast, Role::Other) => 0,
        (Order::AcceptLast, Role::Apply) => 1,
        (Order::AcceptLast, Role::Cancel) => 2,
        (Order::AcceptLast, Role::Accept) => 3,
        (Order::AcceptFirst, Role::Accept) => 0,
        (Order::AcceptFirst, Role::Other) => 1,
        (Order::AcceptFirst, Role::Cancel) => 2,
        (Order::AcceptFirst, Role::Apply) => 3,
    });
}

/// The buttons of a dialog, at its right end, in the order of the desktop
/// whatever the order they are added in.
#[derive(Default, IntoElement)]
pub(crate) struct ButtonRow(Vec<(Role, AnyElement)>);

impl ButtonRow {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn button(mut self, role: Role, button: impl IntoElement) -> Self {
        self.0.push((role, button.into_any_element()));
        self
    }

    pub(crate) fn accept(self, button: impl IntoElement) -> Self {
        self.button(Role::Accept, button)
    }

    pub(crate) fn other(self, button: impl IntoElement) -> Self {
        self.button(Role::Other, button)
    }

    pub(crate) fn others(self, buttons: impl IntoIterator<Item = impl IntoElement>) -> Self {
        buttons.into_iter().fold(self, Self::other)
    }

    pub(crate) fn apply(self, button: impl IntoElement) -> Self {
        self.button(Role::Apply, button)
    }

    pub(crate) fn cancel(self, button: impl IntoElement) -> Self {
        self.button(Role::Cancel, button)
    }
}

impl RenderOnce for ButtonRow {
    fn render(mut self, _: &mut Window, _: &mut App) -> impl IntoElement {
        arrange(&mut self.0, *ORDER);
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .children(self.0.into_iter().map(|(_, button)| button))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arranged(order: Order) -> Vec<&'static str> {
        let mut buttons = vec![
            (Role::Accept, "ok"),
            (Role::Other, "queue"),
            (Role::Cancel, "cancel"),
            (Role::Other, "more"),
            (Role::Apply, "apply"),
        ];
        arrange(&mut buttons, order);
        buttons.into_iter().map(|(_, name)| name).collect()
    }

    #[test]
    fn order_of_the_desktop() {
        assert_eq!(
            arranged(Order::AcceptLast),
            ["queue", "more", "apply", "cancel", "ok"]
        );
        assert_eq!(
            arranged(Order::AcceptFirst),
            ["ok", "queue", "more", "cancel", "apply"]
        );
    }

    #[test]
    fn icons_can_be_drawn() {
        let renderer = gpui::SvgRenderer::new(std::sync::Arc::new(()));
        for icon in ButtonIcon::ALL {
            let image = gpui::Image::from_bytes(gpui::ImageFormat::Svg, icon.svg().to_vec());
            assert!(image.to_image_data(renderer.clone()).is_ok(), "{icon:?}");
        }
    }
}
