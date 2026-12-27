// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The workspace's modal dialogs: a one-line prompt (copy target, new
//! directory, mask), a yes/no confirmation, and an operation's question
//! (upstream `fFileOpDlg`, `uShowMsg.MsgBox` with the operation's choice
//! list).

use dc_core::{
    Choice,
    ask::{PendingQuestion, QuestionKind},
};
use std::{cell::RefCell, rc::Rc};

use gpui::{
    Anchor, AppContext as _, Bounds, ClickEvent, Context, Entity, KeyDownEvent, MouseButton,
    Pixels, Point, SharedString, Window, anchored, canvas, deferred, div, point, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};

use crate::{
    actions::dialog::ToggleCheck,
    buttons::{ButtonIcon, ButtonRow, Role, icon_button},
    file_box::{self, FileBox},
    format,
    i18n::{self, tr, trf},
    workspace::Workspace,
};

/// What a prompt does with the text: `(workspace, text, queued, checks)`.
pub(crate) type OnSubmit =
    Box<dyn Fn(&mut Workspace, String, bool, &[bool], &mut Window, &mut Context<Workspace>)>;
/// How long the pointer rests on a row before its sub-menu opens.
const SUBMENU_DELAY: std::time::Duration = std::time::Duration::from_millis(200);

/// A menu row (level, row), and what waits to open or close a sub-menu.
pub(crate) type MenuHover = ((usize, usize), Option<gpui::Task<()>>);

/// What a list does with the chosen row.
pub(crate) type OnChoose = Box<dyn Fn(&mut Workspace, usize, &mut Window, &mut Context<Workspace>)>;
/// A popup menu that opened the one shown now and stays visible beside it
/// (cascading sub-menus).
pub(crate) struct ParentMenu {
    title: SharedString,
    rows: Vec<(String, String)>,
    /// The row whose sub-menu is open.
    selected: usize,
    at: MenuAt,
    mnemonics: bool,
    on_choose: OnChoose,
}

/// Where the popup menus were drawn, for placing a sub-menu beside its
/// row and for telling clicks into a parent menu from clicks outside.
#[derive(Default)]
pub(crate) struct MenuGeometry {
    /// Each menu level, parents first.
    levels: Vec<Option<Bounds<Pixels>>>,
    /// The rows of each level.
    rows: Vec<Vec<Option<Bounds<Pixels>>>>,
}

pub(crate) type SharedGeometry = Rc<RefCell<MenuGeometry>>;

/// A row that opens a sub-menu: `▸` as its detail or at the end of its
/// label.
pub(crate) fn is_submenu(row: &(String, String)) -> bool {
    row.1 == "▸" || row.0.ends_with(" ▸")
}

/// What a confirmation does on Yes.
pub(crate) type OnYes = Box<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// Where a popup menu goes: `point` in window coordinates, and which
/// corner of the menu sits on it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MenuAt {
    pub point: Point<Pixels>,
    pub corner: Anchor,
}

impl MenuAt {
    /// The menu's top left corner at `point` (the pointer).
    pub fn below(point: Point<Pixels>) -> Self {
        Self {
            point,
            corner: Anchor::TopLeft,
        }
    }
}

/// An open dialog.
pub(crate) enum Dialog {
    /// One line of text.
    Prompt {
        title: SharedString,
        input: Entity<InputState>,
        /// Offer "Queue" (Shift+Enter): run in operation queue 1.
        queue: bool,
        /// Options under the line (label, checked); Alt+1… toggles them.
        checks: Vec<(SharedString, bool)>,
        /// A second line above the main one, with its label; the main line
        /// then gets `label`.
        above: Option<(SharedString, Entity<InputState>)>,
        label: Option<SharedString>,
        /// The copy dialog's options.
        options: Option<Entity<crate::transfer_options::TransferForm>>,
        /// More to choose, under the line.
        form: Option<gpui::AnyView>,
        on_submit: OnSubmit,
    },
    /// Yes / No.
    Confirm {
        title: SharedString,
        /// The files it is about, and what is said below them.
        files: Option<(FileBox, SharedString)>,
        on_yes: OnYes,
    },
    /// Pick one row (drive list); with `at`, a popup menu there (context
    /// menu, drop menu, histories) instead of a centred list.
    Choose {
        title: SharedString,
        rows: Vec<(String, String)>,
        selected: usize,
        at: Option<MenuAt>,
        /// Labels carry `&` mnemonics (upstream menu captions): the letter
        /// is underlined and typing it picks the row.
        mnemonics: bool,
        on_choose: OnChoose,
    },
    /// The list of drives under the drive button.
    Drives(crate::drive_bar::DriveList),
    /// `cm_About`.
    About(crate::about::About),
    /// `cm_DoAnyCmCommand`.
    Commands(crate::command_list::CommandList),
    /// A long list.
    Pick(crate::pick_list::PickList),
    /// `cm_OpenTrash`.
    #[cfg(not(target_os = "macos"))]
    Trash(crate::trash_view::TrashList),
    /// `cm_FileProperties`.
    Properties(Box<crate::properties::Properties>),
    /// A connection asks.
    Server(Box<crate::network::ServerQuestion>),
    /// An archive plugin asks.
    Plugin(Box<crate::plugin_prompts::PluginQuestion>),
    /// A running operation asks.
    Question {
        operation: String,
        /// Which operation asks (Cancel in a progress window answers).
        op_id: dc_core::OperationId,
        pending: Option<PendingQuestion>,
        /// New name for `Choice::RenameSource`.
        rename: Entity<InputState>,
    },
}

/// A dialog button.
pub(crate) fn button(
    theme: &gpui_component::Theme,
    id: SharedString,
    label: SharedString,
    primary: bool,
) -> gpui::Stateful<gpui::Div> {
    button_frame(theme, id, primary).child(label)
}

/// A dialog button without its text.
pub(crate) fn button_frame(
    theme: &gpui_component::Theme,
    id: SharedString,
    primary: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(theme.border)
        .cursor_pointer()
        .when(primary, |b| {
            b.bg(theme.primary).text_color(theme.primary_foreground)
        })
        .when(!primary, |b| {
            b.bg(theme.secondary).hover(|b| b.bg(theme.secondary_hover))
        })
}

/// The place of `choice` among the buttons of `question`: the default goes on,
/// Cancel and Abort leave, or No where there is neither.
fn choice_role(choice: Choice, question: &dc_core::ask::Question) -> Role {
    let leaves = |c: &Choice| matches!(c, Choice::Cancel | Choice::Abort);
    match choice {
        c if c == question.default => Role::Accept,
        c if leaves(&c) => Role::Cancel,
        Choice::No if !question.choices.iter().any(leaves) => Role::Cancel,
        _ => Role::Other,
    }
}

/// Upstream button captions (`rsDlgButton*`).
pub fn choice_label(choice: Choice) -> &'static str {
    match choice {
        Choice::Yes => tr("Yes"),
        Choice::All => tr("All"),
        Choice::No => tr("No"),
        Choice::Cancel => tr("Cancel"),
        Choice::Abort => tr("Abort"),
        Choice::Overwrite => tr("Overwrite"),
        Choice::OverwriteAll => tr("Overwrite All"),
        Choice::OverwriteOlder => tr("Overwrite All Older"),
        Choice::OverwriteSmaller => tr("Overwrite All Smaller"),
        Choice::OverwriteLarger => tr("Overwrite All Larger"),
        Choice::Append => tr("Append"),
        Choice::Resume => tr("Resume"),
        Choice::AutoRenameSource => tr("Auto-rename"),
        Choice::AutoRenameTarget => tr("Rename existing"),
        Choice::RenameSource => tr("Rename"),
        Choice::Skip => tr("Skip"),
        Choice::SkipAll => tr("Skip All"),
        Choice::CopyInto => tr("Merge"),
        Choice::CopyIntoAll => tr("Merge All"),
        Choice::Retry => tr("Retry"),
        Choice::Ignore => tr("Ignore"),
        Choice::IgnoreAll => tr("Ignore All"),
    }
}

/// The question's text (upstream `rsMsg*` messages).
pub fn question_text(kind: &QuestionKind) -> String {
    let facts = |f: &dc_core::ask::FileFacts| {
        format!(
            "{}  ({} bytes, {})",
            f.path.display(),
            format::exact_size(f.size),
            format::time(f.modified)
        )
    };
    match kind {
        // Upstream's words, where there are translations.
        QuestionKind::FileExists { source, target } if i18n::has("With file:") => format!(
            "{}\n{}\n{}\n{}",
            tr("Overwrite:"),
            facts(target),
            tr("With file:"),
            facts(source)
        ),
        QuestionKind::FileExists { source, target } => trf!(
            "The file exists. Overwrite\n{}\nwith\n{}?",
            facts(target),
            facts(source)
        ),
        QuestionKind::DirExists {
            target, can_merge, ..
        } => {
            if *can_merge {
                trf!("Folder {} exists. Merge into it?", target.display())
            } else {
                trf!("Cannot overwrite folder {} with a file", target.display())
            }
        }
        QuestionKind::SameFile { path } => {
            trf!("Cannot copy or move a file onto itself: {}", path.display())
        }
        QuestionKind::FollowSymlink { link } => {
            trf!("Copy what the symbolic link {} points to?", link.display())
        }
        QuestionKind::NoFreeSpace { path, needed, free } => format!(
            "{}\n{}",
            tr("There is not enough free space. Copy it anyway?"),
            trf!(
                "{}: {} needed, {} free",
                path.display(),
                format::size(*needed),
                format::size(*free)
            )
        ),
        QuestionKind::SpecialFile { path } => {
            trf!("Cannot copy the special file {}", path.display())
        }
        QuestionKind::DeleteReadOnlyOrHidden { path } => {
            trf!("{} is read-only or hidden. Delete it?", path.display())
        }
        QuestionKind::TrashFailed { path, message } => trf!(
            "Cannot move {} to the trash: {message}\nDelete it directly?",
            path.display(),
            message
        ),
        QuestionKind::SetPropertiesFailed { path, failed } => {
            let list: Vec<String> = failed
                .iter()
                .map(|(property, message)| format!("{property:?}: {message}"))
                .collect();
            trf!("Could not set on {}:\n{}", path.display(), list.join("\n"))
        }
        QuestionKind::Error {
            path,
            action,
            message,
        } => trf!(
            "Cannot {action} {}:\n{message}",
            action,
            path.display(),
            message
        ),
    }
}

impl Workspace {
    /// Opens a prompt; `on_submit` gets the text on Enter (`queued` on
    /// Shift+Enter or the Queue button when `queue`).
    pub(crate) fn open_prompt(
        &mut self,
        title: impl Into<SharedString>,
        initial: &str,
        queue: bool,
        on_submit: impl Fn(&mut Workspace, String, bool, &mut Window, &mut Context<Workspace>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt_with_checks(
            title,
            initial,
            queue,
            Vec::new(),
            move |this, text, queued, _, window, cx| on_submit(this, text, queued, window, cx),
            window,
            cx,
        );
    }

    /// A prompt with checkboxes under the line; `on_submit` gets their
    /// states in order.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_prompt_with_checks(
        &mut self,
        title: impl Into<SharedString>,
        initial: &str,
        queue: bool,
        checks: Vec<(SharedString, bool)>,
        on_submit: impl Fn(&mut Workspace, String, bool, &[bool], &mut Window, &mut Context<Workspace>)
        + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |input, cx| {
            input.set_value(initial.to_owned(), window, cx);
            input.select_all(window, cx);
            input.focus(window, cx);
        });
        // A command chosen in the main menu gets the focus back to the panel
        // after it ran: take it again once the menu has closed.
        let refocus = input.downgrade();
        window.on_next_frame(move |window, cx| {
            if let Some(input) = refocus.upgrade() {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift, .. } = event {
                    this.submit_prompt(*shift, window, cx);
                }
            },
        );
        self.keep(subscription);
        self.dialog = Some(Dialog::Prompt {
            title: title.into(),
            input,
            queue,
            checks,
            above: None,
            label: None,
            options: None,
            form: None,
            on_submit: Box::new(on_submit),
        });
        cx.notify();
    }

    /// A prompt with two lines (upstream's link forms): `above` (label,
    /// text) over the main line (label, text), which has the focus and its
    /// text selected. `on_submit` gets the above text, then the main one.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_prompt_pair(
        &mut self,
        title: impl Into<SharedString>,
        above: (SharedString, &str),
        main: (SharedString, &str),
        checks: Vec<(SharedString, bool)>,
        on_submit: impl Fn(
            &mut Workspace,
            String,
            String,
            &[bool],
            &mut Window,
            &mut Context<Workspace>,
        ) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let above_input = cx.new(|cx| InputState::new(window, cx));
        above_input.update(cx, |input, cx| {
            input.set_value(above.1.to_owned(), window, cx)
        });
        let subscription = cx.subscribe_in(
            &above_input,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_prompt(false, window, cx);
                }
            },
        );
        self.keep(subscription);
        let read_above = above_input.clone();
        self.open_prompt_with_checks(
            title,
            main.1,
            false,
            checks,
            move |this, text, _, checks, window, cx| {
                let above = read_above.read(cx).value().to_string();
                on_submit(this, above, text, checks, window, cx);
            },
            window,
            cx,
        );
        if let Some(Dialog::Prompt {
            above: slot, label, ..
        }) = &mut self.dialog
        {
            *slot = Some((above.0, above_input));
            *label = Some(main.0);
        }
    }

    pub(crate) fn submit_prompt(
        &mut self,
        queued: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(Dialog::Prompt {
            input,
            on_submit,
            queue,
            checks,
            ..
        }) = self.dialog.take()
        {
            let text = input.read(cx).value().to_string();
            let checks: Vec<bool> = checks.iter().map(|(_, on)| *on).collect();
            self.focus_active(window, cx);
            on_submit(self, text, queued && queue, &checks, window, cx);
            cx.notify();
        }
    }

    /// Asks Yes/No; `on_yes` runs on Yes.
    pub(crate) fn open_confirm(
        &mut self,
        title: impl Into<SharedString>,
        on_yes: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog = Some(Dialog::Confirm {
            title: title.into(),
            files: None,
            on_yes: Box::new(on_yes),
        });
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    /// [`Self::open_confirm`] with a list of files, and `note` below it.
    pub(crate) fn open_confirm_files(
        &mut self,
        title: impl Into<SharedString>,
        files: FileBox,
        note: impl Into<SharedString>,
        on_yes: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog = Some(Dialog::Confirm {
            title: title.into(),
            files: Some((files, note.into())),
            on_yes: Box::new(on_yes),
        });
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    fn confirm(&mut self, yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Dialog::Confirm { on_yes, .. }) = self.dialog.take() {
            self.focus_active(window, cx);
            if yes {
                on_yes(self, window, cx);
            }
            cx.notify();
        }
    }

    /// Shows a list; `on_choose` gets the row on Enter or click.
    pub(crate) fn open_choose(
        &mut self,
        title: impl Into<SharedString>,
        rows: Vec<(String, String)>,
        selected: usize,
        on_choose: impl Fn(&mut Workspace, usize, &mut Window, &mut Context<Workspace>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu(title, rows, selected, None, on_choose, window, cx);
    }

    /// Like [`Self::open_choose`], but as a popup menu at `at` (usually the
    /// pointer), as upstream pops up its menus.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_menu(
        &mut self,
        title: impl Into<SharedString>,
        rows: Vec<(String, String)>,
        selected: usize,
        at: Option<MenuAt>,
        on_choose: impl Fn(&mut Workspace, usize, &mut Window, &mut Context<Workspace>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu_with(
            title,
            rows,
            selected,
            at,
            false,
            Box::new(on_choose),
            window,
            cx,
        );
    }

    /// [`Self::open_menu`] with all options: `mnemonics` reads `&` in the
    /// labels (see [`mnemonic`]). A row labelled `-` with no detail is a
    /// separator.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_menu_with(
        &mut self,
        title: impl Into<SharedString>,
        rows: Vec<(String, String)>,
        selected: usize,
        at: Option<MenuAt>,
        mnemonics: bool,
        on_choose: OnChoose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut selected = selected.min(rows.len().saturating_sub(1));
        if rows.get(selected).is_some_and(is_separator) {
            selected = first_row(&rows, false);
        }
        // Opened from a sub-menu row: beside that row, parents kept.
        let at = match self.submenu_at.take() {
            Some(beside) => Some(beside),
            None => {
                self.menu_parents.clear();
                self.menu_hover = None;
                at
            }
        };
        self.choose_scroll.scroll_to_item(selected);
        self.dialog = Some(Dialog::Choose {
            title: title.into(),
            selected,
            rows,
            at,
            mnemonics,
            on_choose,
        });
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    fn choose(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Dialog::Choose { rows, .. }) = &self.dialog
            && rows.get(row).is_none_or(is_separator)
        {
            return;
        }
        let Some(Dialog::Choose {
            title,
            rows,
            at,
            mnemonics,
            on_choose,
            ..
        }) = self.dialog.take()
        else {
            return;
        };
        let beside = at
            .filter(|_| rows.get(row).is_some_and(is_submenu))
            .and_then(|_| {
                let level = self.menu_parents.len();
                let g = self.menu_geometry.borrow();
                g.rows
                    .get(level)
                    .and_then(|r| r.get(row))
                    .copied()
                    .flatten()
            })
            .map(|b| MenuAt {
                // Past the menu's padding and border, level with the row.
                point: point(b.right() + px(6.0), b.top() - px(5.0)),
                corner: Anchor::TopLeft,
            });
        match beside {
            Some(beside) => {
                self.submenu_at = Some(beside);
                on_choose(self, row, window, cx);
                if self.submenu_at.take().is_none() && self.dialog.is_some() {
                    // The callback opened the sub-menu: keep this one.
                    self.menu_parents.push(ParentMenu {
                        title,
                        rows,
                        selected: row,
                        at: at.expect("a popup menu"),
                        mnemonics,
                        on_choose,
                    });
                } else {
                    self.menu_parents.clear();
                    if self.dialog.is_none() {
                        self.focus_active(window, cx);
                    }
                }
            }
            None => {
                self.menu_parents.clear();
                self.focus_active(window, cx);
                on_choose(self, row, window, cx);
            }
        }
        cx.notify();
    }

    /// The pointer moves over row `row` of the menu `level`. A sub-menu
    /// opens, or one of another row closes, after a moment: the way into a
    /// sub-menu may cross other rows.
    fn hover_menu(
        &mut self,
        level: usize,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let top = level == self.menu_parents.len();
        let Some(Dialog::Choose { selected, rows, .. }) = &mut self.dialog else {
            return;
        };
        if top && *selected != row {
            *selected = row;
            cx.notify();
        }
        if self
            .menu_hover
            .as_ref()
            .is_some_and(|h| h.0 == (level, row))
        {
            return;
        }
        let change = match self.menu_parents.get(level) {
            Some(parent) => parent.selected != row,
            None => rows.get(row).is_some_and(is_submenu),
        };
        let wait = change.then(|| {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(SUBMENU_DELAY).await;
                this.update_in(cx, |this, window, cx| this.hovered(level, row, window, cx))
                    .ok();
            })
        });
        self.menu_hover = Some(((level, row), wait));
    }

    /// The pointer stayed on a row for a moment.
    fn hovered(&mut self, level: usize, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.back_to_menu(level, window, cx);
        let Some(Dialog::Choose {
            selected,
            rows,
            at: Some(_),
            ..
        }) = &mut self.dialog
        else {
            return;
        };
        *selected = row;
        if rows.get(row).is_some_and(is_submenu) {
            self.choose(row, window, cx);
        }
        cx.notify();
    }

    /// Closes the menus above `level` and makes that one active again.
    fn back_to_menu(&mut self, level: usize, window: &mut Window, cx: &mut Context<Self>) {
        if level >= self.menu_parents.len() {
            return;
        }
        self.menu_parents.truncate(level + 1);
        let Some(parent) = self.menu_parents.pop() else {
            return;
        };
        self.dialog = Some(Dialog::Choose {
            title: parent.title,
            rows: parent.rows,
            selected: parent.selected,
            at: Some(parent.at),
            mnemonics: parent.mnemonics,
            on_choose: parent.on_choose,
        });
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    /// Shows the next waiting question of an operation, if no dialog is
    /// open.
    pub(crate) fn show_next_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let Some((op_id, operation, pending)) = self.questions.pop_front() else {
            return;
        };
        let rename = cx.new(|cx| InputState::new(window, cx));
        if let QuestionKind::FileExists { source, .. } = &pending.question.kind {
            let name = source
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            rename.update(cx, |input, cx| input.set_value(name, window, cx));
        }
        self.dialog = Some(Dialog::Question {
            operation,
            op_id,
            pending: Some(pending),
            rename,
        });
        // The operation may have been started from another window (Sync
        // dirs, Find Files): the question must not wait unseen behind it.
        window.activate_window();
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    fn answer(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Dialog::Question {
            pending: Some(pending),
            rename,
            ..
        }) = self.dialog.take()
        {
            let new_name = (choice == Choice::RenameSource)
                .then(|| rename.read(cx).value().to_string())
                .filter(|name| !name.is_empty());
            pending.answer(dc_core::Answer { choice, new_name });
        }
        self.focus_active(window, cx);
        self.show_next_question(window, cx);
        cx.notify();
    }

    /// Esc on a dialog: the prompt and confirmation close, a question gets
    /// its close answer.
    pub(crate) fn cancel_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match &self.dialog {
            None => false,
            Some(Dialog::Question {
                pending: Some(pending),
                ..
            }) => {
                let choice = pending.question.on_close;
                self.answer(choice, window, cx);
                true
            }
            Some(_) => {
                self.dialog = None;
                self.menu_parents.clear();
                self.focus_active(window, cx);
                cx.notify();
                true
            }
        }
    }

    pub(crate) fn on_dialog_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        // A key the dialog uses must not also run a binding afterwards:
        // closing the dialog focuses the panel, and Enter would then open
        // the cursor's file there (`panel::Activate`). A prompt's field
        // submits Enter through a binding of its own, so a prompt stops
        // only Escape.
        let stop = match &self.dialog {
            None => false,
            Some(Dialog::Prompt { .. } | Dialog::Server(_)) => key == "escape",
            Some(Dialog::Commands(_) | Dialog::Pick(_) | Dialog::Drives(_)) => true,
            #[cfg(not(target_os = "macos"))]
            Some(Dialog::Trash(_)) => true,
            // With buttons only, Enter comes here and not from the field.
            Some(Dialog::Plugin(_) | Dialog::About(_)) => matches!(key, "enter" | "escape"),
            Some(Dialog::Confirm { files, .. }) => {
                matches!(key, "enter" | "escape" | "y" | "n")
                    || files.is_some() && file_box::is_key(key)
            }
            Some(_) => matches!(key, "enter" | "escape" | "up" | "down" | "home" | "end"),
        };
        if stop {
            cx.stop_propagation();
        }
        match &self.dialog {
            Some(Dialog::Commands(_)) => self.on_command_key(event, window, cx),
            Some(Dialog::Pick(_)) => self.on_pick_key(event, window, cx),
            Some(Dialog::Drives(_)) => self.on_drives_key(event, window, cx),
            #[cfg(not(target_os = "macos"))]
            Some(Dialog::Trash(_)) => self.on_trash_key(event, window, cx),
            Some(Dialog::Confirm { files, .. }) => match key {
                "enter" | "y" => self.confirm(true, window, cx),
                "escape" | "n" => self.confirm(false, window, cx),
                _ => {
                    if let Some((files, _)) = files {
                        files.on_key(key);
                        cx.notify();
                    }
                }
            },
            Some(Dialog::Question {
                pending: Some(pending),
                ..
            }) => match key {
                "enter" => {
                    let choice = pending.question.default;
                    self.answer(choice, window, cx);
                }
                "escape" => {
                    self.cancel_dialog(window, cx);
                }
                _ => {}
            },
            Some(Dialog::Choose {
                rows,
                selected,
                mnemonics,
                ..
            }) => {
                let selected = *selected;
                // A typed letter: the only row with that mnemonic is
                // chosen; with several, the next one gets the cursor (GTK).
                let letter = (*mnemonics && !event.keystroke.modifiers.modified())
                    .then_some(event.keystroke.key_char.as_deref())
                    .flatten()
                    .and_then(|k| {
                        let mut chars = k.chars();
                        let c = chars.next()?;
                        chars
                            .next()
                            .is_none()
                            .then(|| c.to_lowercase().collect::<String>())
                    });
                if let Some(letter) = letter {
                    let matching: Vec<usize> = rows
                        .iter()
                        .enumerate()
                        .filter(|(_, row)| {
                            !is_separator(row)
                                && mnemonic(&row.0).1.is_some_and(|at| {
                                    let label = mnemonic(&row.0).0;
                                    label[at..].chars().next().is_some_and(|c| {
                                        c.to_lowercase().collect::<String>() == letter
                                    })
                                })
                        })
                        .map(|(index, _)| index)
                        .collect();
                    if !matching.is_empty() {
                        cx.stop_propagation();
                    }
                    match matching.as_slice() {
                        [] => {}
                        [only] => self.choose(*only, window, cx),
                        many => {
                            let next = many
                                .iter()
                                .copied()
                                .find(|&i| i > selected)
                                .unwrap_or(many[0]);
                            if let Some(Dialog::Choose { selected, .. }) = &mut self.dialog {
                                *selected = next;
                            }
                            cx.notify();
                        }
                    }
                    return;
                }
                let in_submenu = !self.menu_parents.is_empty();
                match key {
                    "enter" => self.choose(selected, window, cx),
                    "right" if rows.get(selected).is_some_and(is_submenu) => {
                        self.choose(selected, window, cx)
                    }
                    "escape" | "left" if in_submenu => {
                        let level = self.menu_parents.len() - 1;
                        self.back_to_menu(level, window, cx);
                    }
                    "escape" => {
                        self.cancel_dialog(window, cx);
                    }
                    "up" | "down" | "home" | "end" => {
                        let next = match key {
                            "up" => step(rows, selected, false),
                            "down" => step(rows, selected, true),
                            "home" => first_row(rows, false),
                            _ => first_row(rows, true),
                        };
                        if let Some(Dialog::Choose { selected, .. }) = &mut self.dialog {
                            *selected = next;
                        }
                        self.choose_scroll.scroll_to_item(next);
                        cx.notify();
                    }
                    _ => {}
                }
            }
            Some(Dialog::About(_)) => {
                if matches!(key, "enter" | "escape") {
                    self.cancel_dialog(window, cx);
                }
            }
            Some(Dialog::Properties(_)) => match key {
                "enter" => self.apply_properties(window, cx),
                "escape" => {
                    self.cancel_dialog(window, cx);
                }
                _ => {}
            },
            // In the field, Enter comes as the field's own event.
            Some(Dialog::Server(_)) if key == "enter" => self.server_question_enter(window, cx),
            Some(Dialog::Plugin(_)) if key == "enter" => self.plugin_question_enter(window, cx),
            Some(Dialog::Prompt { .. } | Dialog::Server(_) | Dialog::Plugin(_))
                if key == "escape" =>
            {
                self.cancel_dialog(window, cx);
            }
            _ => {}
        }
    }

    fn toggle_check(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(Dialog::Prompt { checks, .. }) = &mut self.dialog
            && let Some((_, on)) = checks.get_mut(index)
        {
            *on = !*on;
            cx.notify();
        }
    }

    pub(crate) fn render_dialog(
        &self,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let dialog = self.dialog.as_ref()?;
        let theme = cx.theme().clone();
        let body =
            div()
                .id("dialog")
                .track_focus(&self.dialog_focus)
                .key_context(crate::keymap::DIALOG)
                .on_action(cx.listener(|this, action: &ToggleCheck, _, cx| {
                    this.toggle_check(action.index, cx)
                }))
                .on_action(
                    cx.listener(|this, _: &crate::actions::dialog::ToggleOptions, _, cx| {
                        if let Some(Dialog::Prompt {
                            options: Some(options),
                            ..
                        }) = &this.dialog
                        {
                            options.clone().update(cx, |options, cx| options.toggle(cx));
                        }
                    }),
                )
                .on_key_down(cx.listener(Self::on_dialog_key))
                .w(px(560.0))
                .max_w_full()
                .p_3()
                .gap_2()
                .flex()
                .flex_col()
                .bg(theme.popover)
                .text_color(theme.popover_foreground)
                .border_1()
                .border_color(theme.border)
                .rounded_md()
                .shadow_lg();
        let body = match dialog {
            Dialog::Prompt {
                title,
                input,
                queue,
                checks,
                above,
                label,
                options,
                form,
                ..
            } => {
                let mut buttons = ButtonRow::new().accept(
                    icon_button(&theme, "ok", ButtonIcon::Check, tr("OK"), true).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.submit_prompt(false, window, cx)
                        }),
                    ),
                );
                if *queue {
                    buttons = buttons.other(
                        icon_button(
                            &theme,
                            "queue",
                            ButtonIcon::Queue,
                            tr("Queue (Shift+Enter)"),
                            false,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.submit_prompt(true, window, cx),
                        )),
                    );
                }
                body.child(title.clone())
                    .when_some(above.as_ref(), |body, (label, above)| {
                        body.child(div().text_sm().child(label.clone()))
                            .child(Input::new(above))
                    })
                    .when_some(label.clone(), |body, label| {
                        body.child(div().text_sm().child(label))
                    })
                    .child(Input::new(input))
                    .children(checks.iter().enumerate().map(|(index, (label, on))| {
                        Checkbox::new(("check", index))
                            .label(format!("{label} (Alt+{})", index + 1))
                            .checked(*on)
                            .on_click(cx.listener(move |this, _: &bool, _, cx| {
                                this.toggle_check(index, cx)
                            }))
                    }))
                    .children(options.clone())
                    .children(form.clone())
                    .child(
                        buttons.cancel(
                            icon_button(&theme, "cancel", ButtonIcon::Cross, tr("Cancel"), false)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.cancel_dialog(window, cx);
                                })),
                        ),
                    )
            }
            Dialog::Choose {
                rows,
                selected,
                at: Some(at),
                mnemonics,
                ..
            } => {
                let top = self.menu_parents.len();
                self.menu_geometry.borrow_mut().levels.resize(top + 1, None);
                let mut menus: Vec<gpui::AnyElement> = self
                    .menu_parents
                    .iter()
                    .enumerate()
                    .map(|(level, p)| {
                        self.render_menu(level, &p.rows, p.selected, p.at, p.mnemonics, cx)
                    })
                    .collect();
                menus.push(self.render_menu(top, rows, *selected, *at, *mnemonics, cx));
                return Some(div().children(menus).into_any_element());
            }
            Dialog::Choose {
                title,
                rows,
                selected,
                at: None,
                ..
            } => body.child(title.clone()).child(
                div()
                    .id("choose-rows")
                    .max_h(px(400.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.choose_scroll)
                    .children(rows.iter().enumerate().map(|(index, (label, detail))| {
                        let current = index == *selected;
                        div()
                            .id(("choose", index))
                            .flex()
                            .flex_row()
                            .gap_3()
                            .px_2()
                            .cursor_pointer()
                            .when(current, |row| {
                                row.bg(theme.list_active)
                                    .border_1()
                                    .border_color(theme.list_active_border)
                            })
                            .when(!current, |row| row.hover(|row| row.bg(theme.list_hover)))
                            .child(
                                div()
                                    .w(px(240.0))
                                    .flex_none()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(label.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(theme.muted_foreground)
                                    .child(detail.clone()),
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.choose(index, window, cx)
                            }))
                    })),
            ),
            Dialog::Drives(list) => return Some(self.render_drive_list(list, scale, cx)),
            Dialog::About(about) => self.render_about(about, body, cx),
            Dialog::Commands(list) => self.render_commands(list, body, cx),
            Dialog::Pick(list) => self.render_pick_list(list, body, cx),
            #[cfg(not(target_os = "macos"))]
            Dialog::Trash(list) => self.render_trash(list, body, cx),
            Dialog::Properties(p) => self.render_properties(p, body, cx),
            Dialog::Server(question) => self.render_server_question(question, body, cx),
            Dialog::Plugin(question) => self.render_plugin_question(question, body, cx),
            Dialog::Confirm { title, files, .. } => {
                body.child(title.clone())
                    .children(files.as_ref().map(|(files, _)| files.render(&theme)))
                    .children(files.as_ref().map(|(_, note)| note.clone()))
                    .child(
                        ButtonRow::new()
                            .accept(
                                icon_button(&theme, "yes", ButtonIcon::Check, tr("Yes"), true)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.confirm(true, window, cx)
                                    })),
                            )
                            .cancel(
                                icon_button(&theme, "no", ButtonIcon::No, tr("No"), false)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.confirm(false, window, cx)
                                    })),
                            ),
                    )
            }
            Dialog::Question {
                operation,
                pending,
                rename,
                ..
            } => {
                let Some(pending) = pending else {
                    return None;
                };
                let question = &pending.question;
                let offers_rename = question.choices.contains(&Choice::RenameSource);
                let mut buttons = ButtonRow::new();
                for &choice in &question.choices {
                    let primary = choice == question.default;
                    buttons = buttons.button(
                        choice_role(choice, question),
                        icon_button(
                            &theme,
                            format!("choice-{choice:?}"),
                            ButtonIcon::of_choice(choice),
                            choice_label(choice),
                            primary,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| this.answer(choice, window, cx),
                        )),
                    );
                }
                body.child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(operation.clone()),
                )
                .children(
                    question_text(&question.kind)
                        .lines()
                        .map(|line| div().child(line.to_owned()))
                        .collect::<Vec<_>>(),
                )
                .when(offers_rename, |body| {
                    body.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(tr("New name:"))
                            .child(div().flex_1().child(Input::new(rename))),
                    )
                })
                .child(buttons)
            }
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::hsla(0.0, 0.0, 0.0, 0.25))
                // Modal: clicks must not reach (and focus) the panels below.
                // `occlude` stops hover; plain mouse-down listeners only
                // check bounds, so they are stopped here (the dialog's own
                // controls get the event first).
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .child(body)
                .into_any_element(),
        )
    }

    /// A list dialog placed at `at`: no title, no dimming; a click outside
    /// closes it.
    /// A parent (`level` below the top) shows the row whose sub-menu is
    /// open; a click on one of its rows goes back to it.
    fn render_menu(
        &self,
        level: usize,
        rows: &[(String, String)],
        selected: usize,
        at: MenuAt,
        mnemonics: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let top = level == self.menu_parents.len();
        let geometry = self.menu_geometry.clone();
        {
            let mut g = geometry.borrow_mut();
            if g.rows.len() <= level {
                g.rows.resize(level + 1, Vec::new());
            }
            g.rows[level] = vec![None; rows.len()];
        }
        let record = move |geometry: SharedGeometry, row: Option<usize>| {
            canvas(
                move |bounds, _, _| {
                    let mut g = geometry.borrow_mut();
                    let slot = match row {
                        Some(row) => g.rows.get_mut(level).and_then(|r| r.get_mut(row)),
                        None => g.levels.get_mut(level),
                    };
                    if let Some(slot) = slot {
                        *slot = Some(bounds);
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        let menu = crate::fonts::font(crate::fonts::Place::TreeViewMenu, cx)
            .apply(div())
            .id(("menu", level))
            .relative()
            // Clicks on a menu never reach the panels under it.
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(record(geometry.clone(), None))
            .when(top, |menu| {
                menu.track_focus(&self.dialog_focus)
                    .on_key_down(cx.listener(Self::on_dialog_key))
                    .on_mouse_down_out(cx.listener(
                        |this, event: &gpui::MouseDownEvent, window, cx| {
                            // A click into a parent menu is handled there.
                            let in_parent = this.menu_geometry.borrow().levels
                                [..this.menu_parents.len()]
                                .iter()
                                .flatten()
                                .any(|b| b.contains(&event.position));
                            if !in_parent {
                                this.cancel_dialog(window, cx);
                            }
                        },
                    ))
            })
            .min_w(px(180.0))
            .max_w(px(560.0))
            .p_1()
            .flex()
            .flex_col()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .shadow_lg()
            .children(rows.iter().enumerate().map(|(index, row)| {
                let (label, detail) = row;
                if is_separator(row) {
                    return div()
                        .id(("choose", index))
                        .my_1()
                        .h(px(1.0))
                        .bg(theme.border);
                }
                let current = index == selected;
                let label: gpui::AnyElement = if mnemonics {
                    let (text, at) = mnemonic(label);
                    let highlights = at
                        .and_then(|at| {
                            let len = text[at..].chars().next()?.len_utf8();
                            Some(vec![(
                                at..at + len,
                                gpui::HighlightStyle {
                                    underline: Some(gpui::UnderlineStyle {
                                        thickness: px(1.0),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                            )])
                        })
                        .unwrap_or_default();
                    gpui::StyledText::new(text)
                        .with_highlights(highlights)
                        .into_any_element()
                } else {
                    label.clone().into_any_element()
                };
                div()
                    .id(("choose", index))
                    .relative()
                    .child(record(geometry.clone(), Some(index)))
                    .flex()
                    .flex_row()
                    .gap_4()
                    .px_2()
                    .py(px(3.0))
                    .rounded_sm()
                    .cursor_pointer()
                    .when(current, |row| {
                        row.bg(theme.accent).text_color(theme.accent_foreground)
                    })
                    .when(!current, |row| {
                        row.hover(|row| row.bg(theme.accent.opacity(0.5)))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label),
                    )
                    .when(!detail.is_empty(), |row| {
                        row.child(
                            div()
                                .max_w(px(200.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(theme.muted_foreground)
                                .child(detail.clone()),
                        )
                    })
                    .on_mouse_move(cx.listener(move |this, _, window, cx| {
                        this.hover_menu(level, index, window, cx)
                    }))
                    .on_hover(cx.listener(move |this, over: &bool, _, _| {
                        let left = !over;
                        if left
                            && this
                                .menu_hover
                                .as_ref()
                                .is_some_and(|h| h.0 == (level, index))
                        {
                            this.menu_hover = None;
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if !top {
                                // Another row of a parent: back there first.
                                if this
                                    .menu_parents
                                    .get(level)
                                    .is_some_and(|p| p.selected == index)
                                {
                                    return;
                                }
                                this.back_to_menu(level, window, cx);
                            }
                            this.choose(index, window, cx)
                        }),
                    )
            }));
        deferred(
            anchored()
                .position(at.point)
                .anchor(at.corner)
                .snap_to_window_with_margin(px(8.0))
                .child(menu),
        )
        .with_priority(1)
        .into_any_element()
    }
}

/// A separator row of a menu: label `-`, no detail.
pub(crate) fn is_separator(row: &(String, String)) -> bool {
    row.0 == "-" && row.1.is_empty()
}

/// The next row after `from` that is not a separator, down or up; stays
/// put when there is none.
fn step(rows: &[(String, String)], from: usize, down: bool) -> usize {
    let found = if down {
        (from + 1..rows.len()).find(|&i| !is_separator(&rows[i]))
    } else {
        (0..from.min(rows.len()))
            .rev()
            .find(|&i| !is_separator(&rows[i]))
    };
    found.unwrap_or(from)
}

/// The first (or last) row that is not a separator.
fn first_row(rows: &[(String, String)], last: bool) -> usize {
    let mut indices: Box<dyn Iterator<Item = usize>> = if last {
        Box::new((0..rows.len()).rev())
    } else {
        Box::new(0..rows.len())
    };
    indices.find(|&i| !is_separator(&rows[i])).unwrap_or(0)
}

/// A menu caption with `&` mnemonics (LCL style): the text to show (`&&`
/// is a literal `&`) and the byte offset in it of the mnemonic letter, if
/// any.
pub(crate) fn mnemonic(caption: &str) -> (String, Option<usize>) {
    let mut text = String::with_capacity(caption.len());
    let mut at = None;
    let mut chars = caption.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            match chars.peek() {
                Some('&') => {
                    chars.next();
                    text.push('&');
                }
                Some(_) => {
                    if at.is_none() {
                        at = Some(text.len());
                    }
                }
                None => text.push('&'),
            }
        } else {
            text.push(c);
        }
    }
    (text, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(labels: &[&str]) -> Vec<(String, String)> {
        labels
            .iter()
            .map(|l| (l.to_string(), String::new()))
            .collect()
    }

    #[test]
    fn mnemonics_are_read_like_lcl() {
        assert_eq!(mnemonic("&Home"), ("Home".into(), Some(0)));
        assert_eq!(mnemonic("Tom && &Jerry"), ("Tom & Jerry".into(), Some(6)));
        assert_eq!(mnemonic("plain"), ("plain".into(), None));
        assert_eq!(mnemonic("a&"), ("a&".into(), None));
        assert_eq!(mnemonic("&é&x"), ("éx".into(), Some(0)));
    }

    #[test]
    fn steps_skip_separators() {
        let r = rows(&["a", "-", "b", "-"]);
        assert_eq!(step(&r, 0, true), 2);
        assert_eq!(step(&r, 2, true), 2);
        assert_eq!(step(&r, 2, false), 0);
        assert_eq!(step(&r, 0, false), 0);
        assert_eq!(first_row(&r, true), 2);
        assert_eq!(first_row(&rows(&["-", "x"]), false), 1);
    }
}
