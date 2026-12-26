// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What archive plugins ask (passwords, messages, the next part of a split
//! archive), as dialogs of the main window. The thread that runs the plugin
//! waits for the reply, never the UI.

use std::{
    path::PathBuf,
    sync::{Arc, Weak, mpsc as std_mpsc},
    time::Duration,
};

use dc_core::Control;
use dc_plugins::{
    PluginPrompts,
    prompts::{Button, ChoicePrompt, InputPrompt, MessagePrompt, VolumePrompt},
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    AppContext as _, ClickEvent, Context, Entity, SharedString, Task, Window, div, prelude::*,
};
use gpui_component::{
    ActiveTheme as _,
    input::{Input, InputEvent, InputState},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, Role, icon_button},
    dialog::{Dialog, button},
    i18n::tr,
    workspace::Workspace,
};

/// How often a waiting plugin looks whether it was cancelled, and an open
/// dialog whether it is still wanted.
const WATCH: Duration = Duration::from_millis(100);

/// The user's reply; no reply at all means "cancelled".
enum Reply {
    Text(String),
    Button(usize),
}

/// A button of a question: its text, and what it does unless a plugin or a
/// script made it up.
struct AskButton {
    label: String,
    standard: Option<Button>,
}

/// A question as the dialog shows it.
struct Ask {
    title: String,
    text: String,
    /// The field: its text and whether it is a secret.
    field: Option<(String, bool)>,
    /// The buttons; a field has OK and Cancel instead.
    buttons: Vec<AskButton>,
    /// The button for Enter.
    default: Option<usize>,
}

/// A question of a plugin on its way to the screen.
pub(crate) struct Pending {
    ask: Ask,
    reply: std_mpsc::Sender<Reply>,
    /// Gone once nobody waits for the reply any more.
    waiting: Weak<()>,
}

impl Pending {
    fn is_stale(&self) -> bool {
        self.waiting.strong_count() == 0
    }
}

/// A plugin's question on the screen.
pub(crate) struct PluginQuestion {
    pending: Pending,
    input: Entity<InputState>,
}

/// Hands the plugins' questions to the workspace.
struct Prompter(mpsc::UnboundedSender<Pending>);

impl Prompter {
    fn ask(&self, ask: Ask, control: &Control) -> Option<Reply> {
        let (reply, receiver) = std_mpsc::channel();
        let here = Arc::new(());
        let pending = Pending {
            ask,
            reply,
            waiting: Arc::downgrade(&here),
        };
        self.0.unbounded_send(pending).ok()?;
        loop {
            match receiver.recv_timeout(WATCH) {
                Ok(reply) => return Some(reply),
                Err(std_mpsc::RecvTimeoutError::Timeout) if !control.is_cancelled() => {}
                Err(_) => return None,
            }
        }
    }
}

fn title(plugin: &str, caption: &str) -> String {
    match caption.trim() {
        "" => plugin.to_owned(),
        caption => format!("{caption} ({plugin})"),
    }
}

fn label(button: Button) -> &'static str {
    match button {
        Button::Ok => tr("OK"),
        Button::Cancel => tr("Cancel"),
        Button::Abort => tr("Abort"),
        Button::Retry => tr("Retry"),
        Button::Ignore => tr("Ignore"),
        Button::Yes => tr("Yes"),
        Button::No => tr("No"),
    }
}

/// Icon and place of a standard button.
fn look(button: Button) -> (ButtonIcon, Role) {
    match button {
        Button::Ok | Button::Yes => (ButtonIcon::Check, Role::Accept),
        Button::Retry => (ButtonIcon::Again, Role::Accept),
        Button::Ignore => (ButtonIcon::Skip, Role::Other),
        Button::No => (ButtonIcon::No, Role::Other),
        Button::Cancel => (ButtonIcon::Cross, Role::Cancel),
        Button::Abort => (ButtonIcon::Stop, Role::Cancel),
    }
}

impl PluginPrompts for Prompter {
    fn input(&self, prompt: InputPrompt, control: &Control) -> Option<String> {
        let ask = Ask {
            title: title(&prompt.plugin, &prompt.caption),
            text: prompt.prompt,
            field: Some((prompt.value, prompt.masked)),
            buttons: Vec::new(),
            default: None,
        };
        match self.ask(ask, control)? {
            Reply::Text(text) => Some(text),
            Reply::Button(_) => None,
        }
    }

    fn message(&self, prompt: MessagePrompt, control: &Control) -> Button {
        let ask = Ask {
            title: title(&prompt.plugin, &prompt.caption),
            text: prompt.text,
            field: None,
            buttons: prompt
                .buttons
                .iter()
                .map(|&b| AskButton {
                    label: label(b).into(),
                    standard: Some(b),
                })
                .collect(),
            default: prompt.buttons.iter().position(|b| *b == prompt.default),
        };
        match self.ask(ask, control) {
            Some(Reply::Button(i)) => prompt.buttons.get(i).copied().unwrap_or(prompt.on_close),
            _ => prompt.on_close,
        }
    }

    fn choice(&self, prompt: ChoicePrompt, control: &Control) -> Option<usize> {
        let ask = Ask {
            title: title(&prompt.plugin, &prompt.caption),
            text: prompt.text,
            field: None,
            buttons: prompt
                .buttons
                .into_iter()
                .map(|label| AskButton {
                    label,
                    standard: None,
                })
                .collect(),
            default: prompt.default,
        };
        match self.ask(ask, control)? {
            Reply::Button(i) => Some(i),
            Reply::Text(_) => None,
        }
    }

    fn next_volume(&self, prompt: VolumePrompt, control: &Control) -> Option<PathBuf> {
        let shown = prompt.path.to_string_lossy().into_owned();
        let ask = Ask {
            title: title(&prompt.plugin, ""),
            text: tr("The next part of the archive is needed. Where is it?").into(),
            field: Some((shown.clone(), false)),
            buttons: Vec::new(),
            default: None,
        };
        match self.ask(ask, control)? {
            // Unchanged text: the path itself, which may not be UTF-8.
            Reply::Text(text) if text == shown => Some(prompt.path),
            Reply::Text(text) => Some(text.into()),
            Reply::Button(_) => None,
        }
    }
}

impl Workspace {
    /// Takes the questions of all plugins from now on.
    pub(crate) fn answer_plugins(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let (sender, mut receiver) = mpsc::unbounded();
        crate::archives::set_prompts(Arc::new(Prompter(sender)));
        cx.spawn_in(window, async move |this, cx| {
            while let Some(pending) = receiver.next().await {
                let alive = this.update_in(cx, |this, window, cx| {
                    this.plugin_questions.push_back(pending);
                    this.watch_plugin_questions(window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
    }

    /// Shows the waiting questions one after the other, and takes them away
    /// when the plugin was cancelled.
    fn watch_plugin_questions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_plugin_question(window, cx);
        if self.plugin_watch.is_some() {
            return;
        }
        self.set_plugin_asking(true, cx);
        self.plugin_watch = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH).await;
                let go_on = this.update_in(cx, |this, window, cx| {
                    this.plugin_questions.retain(|p| !p.is_stale());
                    if matches!(&this.dialog, Some(Dialog::Plugin(q)) if q.pending.is_stale()) {
                        this.cancel_dialog(window, cx);
                    }
                    this.show_plugin_question(window, cx);
                    let go_on = matches!(&this.dialog, Some(Dialog::Plugin(_)))
                        || !this.plugin_questions.is_empty();
                    if !go_on {
                        this.plugin_watch = None;
                        this.set_plugin_asking(false, cx);
                    }
                    go_on
                });
                if !matches!(go_on, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn show_plugin_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let Some(pending) = self.plugin_questions.pop_front() else {
            return;
        };
        let (value, masked) = pending.ask.field.clone().unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(masked)
                .default_value(value)
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.plugin_question_enter(window, cx);
                }
            },
        );
        self.keep(subscription);
        // The operation may have been started from another window.
        window.activate_window();
        if pending.ask.field.is_some() {
            input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            window.focus(&self.dialog_focus, cx);
        }
        self.dialog = Some(Dialog::Plugin(Box::new(PluginQuestion { pending, input })));
        cx.notify();
    }

    /// Enter in the dialog: OK, or the default button.
    pub(crate) fn plugin_question_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Plugin(question)) = &self.dialog else {
            return;
        };
        let ask = &question.pending.ask;
        let reply = if ask.field.is_some() {
            Reply::Text(question.input.read(cx).value().to_string())
        } else if let Some(i) = ask.default {
            Reply::Button(i)
        } else {
            return;
        };
        self.reply_plugin(reply, window, cx);
    }

    fn reply_plugin(&mut self, reply: Reply, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Plugin(_)) = &self.dialog else {
            return;
        };
        let Some(Dialog::Plugin(question)) = self.dialog.take() else {
            return;
        };
        // The plugin may be gone (cancelled); nothing to do then.
        let _ = question.pending.reply.send(reply);
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(crate) fn render_plugin_question(
        &self,
        question: &PluginQuestion,
        body: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.theme().clone();
        let ask = &question.pending.ask;
        let mut body = body
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(ask.title.clone()),
            )
            .children(
                ask.text
                    .lines()
                    .map(|line| div().child(line.to_owned()))
                    .collect::<Vec<_>>(),
            );
        let mut buttons = ButtonRow::new();
        if ask.field.is_some() {
            body = body.child(Input::new(&question.input));
            buttons = buttons
                .accept(
                    icon_button(&theme, "plugin-ok", ButtonIcon::Check, tr("OK"), true).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.plugin_question_enter(window, cx)
                        }),
                    ),
                )
                .cancel(
                    icon_button(
                        &theme,
                        "plugin-cancel",
                        ButtonIcon::Cross,
                        tr("Cancel"),
                        false,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.cancel_dialog(window, cx);
                        },
                    )),
                );
        }
        for (i, choice) in ask.buttons.iter().enumerate() {
            let id = SharedString::from(format!("plugin-button-{i}"));
            let primary = ask.default == Some(i);
            // Made-up buttons stay in the order given.
            let (role, button) = match choice.standard.map(look) {
                Some((icon, role)) => (role, icon_button(&theme, id, icon, &choice.label, primary)),
                None => (
                    Role::Other,
                    button(&theme, id, choice.label.clone().into(), primary),
                ),
            };
            buttons = buttons.button(
                role,
                button.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.reply_plugin(Reply::Button(i), window, cx)
                })),
            );
        }
        body.child(buttons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt() -> InputPrompt {
        InputPrompt {
            plugin: "x.wcx".into(),
            caption: String::new(),
            prompt: "Password".into(),
            masked: true,
            value: String::new(),
        }
    }

    #[test]
    fn replies_reach_the_plugin() {
        let (sender, mut receiver) = mpsc::unbounded();
        let ui = std::thread::spawn(move || {
            let pending: Pending = futures::executor::block_on(receiver.next()).unwrap();
            assert_eq!(pending.ask.title, "x.wcx");
            assert!(!pending.is_stale());
            pending.reply.send(Reply::Text("secret".into())).unwrap();
        });
        let got = Prompter(sender).input(prompt(), &Control::new());
        assert_eq!(got.as_deref(), Some("secret"));
        ui.join().unwrap();
    }

    #[test]
    fn closing_and_cancelling_end_the_wait() {
        let (sender, mut receiver) = mpsc::unbounded();
        let prompter = Prompter(sender);
        let ui = std::thread::spawn(move || {
            // Closing the dialog drops the question.
            drop(futures::executor::block_on(receiver.next()));
            receiver
        });
        assert_eq!(prompter.input(prompt(), &Control::new()), None);
        let mut receiver = ui.join().unwrap();

        let control = Control::new();
        control.cancel();
        assert_eq!(prompter.input(prompt(), &control), None);
        let pending: Pending = futures::executor::block_on(receiver.next()).unwrap();
        assert!(pending.is_stale());
    }
}
