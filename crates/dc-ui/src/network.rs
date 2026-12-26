// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Servers in the main window: the questions a connection asks (password,
//! unknown host key or certificate), stored passwords, and the `cm_Network*`
//! commands. The connections themselves are `dc_vfs_net`'s; nothing here
//! waits for a server.

use std::{path::PathBuf, sync::Arc, time::Duration};

use dc_config::network::{Certificate, Site};
use dc_vfs_net::{ChannelPrompter, Network, PendingPrompt, Profile, Prompt, Reply, Server};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, BorrowAppContext as _, ClickEvent, Context, Entity, Task, Window, div,
    prelude::*,
};
use gpui_component::{
    ActiveTheme as _,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, Role, icon_button},
    config::Config,
    dialog::Dialog,
    i18n::{tr, trf},
    location::{Location, home_dir},
    panel::FilePanel,
    workspace::Workspace,
};

/// How often an open question looks whether it is still wanted.
const WATCH: Duration = Duration::from_millis(150);

/// A connection's question on the screen.
pub(crate) struct ServerQuestion {
    pending: PendingPrompt,
    input: Entity<InputState>,
    /// Keep the password in the keyring.
    remember: bool,
}

/// How to log in to `site`.
pub(crate) fn profile(site: &Site) -> Profile {
    let key = match site.private_key.strip_prefix("~/") {
        Some(rest) => home_dir().map(|home| home.join(rest)),
        None => Some(PathBuf::from(&site.private_key)).filter(|p| !p.as_os_str().is_empty()),
    };
    Profile {
        private_key: key,
        use_agent: site.use_agent,
        passive: site.passive,
        encoding: site.encoding.clone(),
        init_commands: site.init_commands.clone(),
        show_hidden: site.show_hidden,
        proxy: site.proxy.clone(),
    }
}

/// Tells the connections what the settings say.
pub(crate) fn apply_settings(cx: &App) {
    let settings = &Config::get(cx).settings.network;
    let network = Network::global();
    // The first site of a server wins, as in the list.
    for site in settings.sites.iter().rev() {
        if let Some((server, _)) = Server::parse_url(&site.url) {
            network.set_profile(&server, profile(site));
        }
    }
    for certificate in &settings.certificates {
        if let Some((server, _)) = Server::parse_url(&certificate.server) {
            network.trust_certificate(&server, &certificate.fingerprint);
        }
    }
}

/// What the dialog says, and its buttons with their replies; a secret has
/// none of the latter.
fn describe(prompt: &Prompt) -> (String, Vec<(&'static str, Reply)>) {
    let both = vec![
        (tr("Connect once"), Reply::Once),
        (tr("Always trust it"), Reply::Always),
    ];
    match prompt {
        Prompt::Secret {
            server,
            what,
            attempt,
            ..
        } => {
            let what = what.trim().trim_end_matches(':');
            let again = if *attempt > 0 {
                tr("That was not accepted.\n")
            } else {
                ""
            };
            (format!("{again}{what} for {server}:"), Vec::new())
        }
        Prompt::UnknownHost {
            server,
            key_type,
            fingerprint,
        } => (
            format!(
                "{server}\nThis server is not known yet. Its {key_type} key has the fingerprint\n\
                 {fingerprint}\nConnect only if this is the right one."
            ),
            both,
        ),
        Prompt::BadCertificate {
            server,
            reason,
            fingerprint,
        } => {
            let pairs: Vec<String> = fingerprint
                .as_bytes()
                .chunks(8)
                .map(|c| String::from_utf8_lossy(c).into_owned())
                .collect();
            (
                format!(
                    "{server}\nThe server's certificate cannot be verified:\n{reason}\n\
                     SHA-256 {}\nConnect only if this is the right one.",
                    pairs.join(" ")
                ),
                both,
            )
        }
    }
}

impl Workspace {
    /// Takes the questions of all connections from now on.
    pub(crate) fn answer_servers(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        apply_settings(cx);
        let (sender, mut receiver) = mpsc::unbounded::<PendingPrompt>();
        Network::global().set_prompter(Arc::new(ChannelPrompter(move |pending| {
            let _ = sender.unbounded_send(pending);
        })));
        cx.spawn_in(window, async move |this, cx| {
            while let Some(pending) = receiver.next().await {
                let alive = this.update_in(cx, |this, window, cx| {
                    this.on_server_question(pending, window, cx)
                });
                if alive.is_err() {
                    break;
                }
            }
        })
    }

    fn on_server_question(
        &mut self,
        pending: PendingPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let server = pending.prompt.server().to_string();
        let stored = Config::get(cx)
            .settings
            .network
            .stored_passwords
            .contains(&server);
        let try_stored = stored
            && matches!(
                pending.prompt,
                Prompt::Secret {
                    is_password: true,
                    attempt: 0,
                    ..
                }
            );
        if !try_stored {
            self.server_questions.push_back(pending);
            self.watch_server_questions(window, cx);
            return;
        }
        let read = cx.read_credentials(&server);
        cx.spawn_in(window, async move |this, cx| {
            let password = match read.await {
                Ok(found) => found.and_then(|(_, secret)| String::from_utf8(secret).ok()),
                Err(err) => {
                    tracing::warn!("keyring: {err:#}");
                    None
                }
            };
            match password {
                Some(password) => pending.reply(Reply::Secret(password)),
                None => {
                    this.update_in(cx, |this, window, cx| {
                        this.server_questions.push_back(pending);
                        this.watch_server_questions(window, cx);
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    /// Shows the waiting questions one after the other, and takes them away
    /// when nobody waits for the answer any more (Esc in the panel).
    fn watch_server_questions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_server_question(window, cx);
        if self.server_watch.is_some() {
            return;
        }
        self.server_watch = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH).await;
                let go_on = this.update_in(cx, |this, window, cx| {
                    this.server_questions.retain(|p| !p.is_cancelled());
                    let stale = matches!(&this.dialog, Some(Dialog::Server(q))
                        if q.pending.is_cancelled());
                    if stale {
                        this.cancel_dialog(window, cx);
                    }
                    this.show_server_question(window, cx);
                    let open = matches!(&this.dialog, Some(Dialog::Server(_)));
                    let go_on = open || !this.server_questions.is_empty();
                    if !go_on {
                        this.server_watch = None;
                    }
                    go_on
                });
                if !matches!(go_on, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn show_server_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let Some(pending) = self.server_questions.pop_front() else {
            return;
        };
        let secret = matches!(pending.prompt, Prompt::Secret { .. });
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_secret(window, cx);
                }
            },
        );
        self.keep(subscription);
        let server = pending.prompt.server().to_string();
        let remember = Config::get(cx)
            .settings
            .network
            .stored_passwords
            .contains(&server);
        // It may have been started from another window.
        window.activate_window();
        if secret {
            input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            window.focus(&self.dialog_focus, cx);
        }
        self.dialog = Some(Dialog::Server(Box::new(ServerQuestion {
            pending,
            input,
            remember,
        })));
        cx.notify();
    }

    fn submit_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(&self.dialog, Some(Dialog::Server(_))) {
            return;
        }
        let Some(Dialog::Server(question)) = self.dialog.take() else {
            return;
        };
        let secret = question.input.read(cx).value().to_string();
        if let Prompt::Secret {
            server,
            is_password: true,
            ..
        } = &question.pending.prompt
        {
            self.store_password(server, &secret, question.remember, cx);
        }
        question.pending.reply(Reply::Secret(secret));
        self.focus_active(window, cx);
        cx.notify();
    }

    fn reply_server(&mut self, reply: Reply, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Server(question)) = self.dialog.take() else {
            return;
        };
        if let (
            Reply::Always,
            Prompt::BadCertificate {
                server,
                fingerprint,
                ..
            },
        ) = (&reply, &question.pending.prompt)
        {
            let certificate = Certificate {
                server: server.to_string(),
                fingerprint: fingerprint.clone(),
            };
            self.change_network(cx, |network| network.certificates.push(certificate));
        }
        question.pending.reply(reply);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Changes the network settings and saves them.
    fn change_network(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut dc_config::network::Network),
    ) {
        let saved = cx.update_global::<Config, _>(|config, _| {
            change(&mut config.settings.network);
            config.save()
        });
        if let Err(err) = saved {
            self.show_message(trf!("Settings not saved: {err}", err), cx);
        }
    }

    /// Puts the password in the system's keyring, or takes an old one out.
    fn store_password(
        &mut self,
        server: &Server,
        password: &str,
        remember: bool,
        cx: &mut Context<Self>,
    ) {
        let url = server.to_string();
        let known = Config::get(cx)
            .settings
            .network
            .stored_passwords
            .contains(&url);
        if !remember && !known {
            return;
        }
        let task = if remember {
            cx.write_credentials(&url, &server.user, password.as_bytes())
        } else {
            cx.delete_credentials(&url)
        };
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if let Err(err) = &result {
                    this.show_message(format!("The keyring did not work: {err:#}"), cx);
                }
                let keep = remember && result.is_ok();
                if keep != known {
                    this.change_network(cx, |network| {
                        network.stored_passwords.retain(|u| *u != url);
                        if keep {
                            network.stored_passwords.push(url);
                        }
                    });
                }
            })
            .ok();
        })
        .detach();
    }

    /// Enter in the dialog.
    pub(crate) fn server_question_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let secret = matches!(&self.dialog, Some(Dialog::Server(q))
            if matches!(q.pending.prompt, Prompt::Secret { .. }));
        // Trusting a server takes a decision, not an Enter out of habit.
        if secret {
            self.submit_secret(window, cx);
        }
    }

    pub(crate) fn render_server_question(
        &self,
        question: &ServerQuestion,
        body: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.theme().clone();
        let (text, replies) = describe(&question.pending.prompt);
        let mut body = body.children(
            text.lines()
                .map(|line| div().child(line.to_owned()))
                .collect::<Vec<_>>(),
        );
        let mut buttons = ButtonRow::new();
        if let Prompt::Secret { is_password, .. } = &question.pending.prompt {
            body = body
                .child(Input::new(&question.input))
                .when(*is_password, |body| {
                    body.child(
                        Checkbox::new("remember-password")
                            .label(tr("Keep it in the system's keyring"))
                            .checked(question.remember)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                if let Some(Dialog::Server(question)) = &mut this.dialog {
                                    question.remember = *on;
                                    cx.notify();
                                }
                            })),
                    )
                });
            buttons = buttons.accept(
                icon_button(&theme, "server-ok", ButtonIcon::Check, tr("OK"), true).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.submit_secret(window, cx)),
                ),
            );
        }
        for (label, reply) in replies {
            let (role, icon) = match reply {
                Reply::Once => (Role::Accept, ButtonIcon::Connect),
                _ => (Role::Other, ButtonIcon::Trust),
            };
            buttons = buttons.button(
                role,
                icon_button(&theme, label, icon, label, false).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        this.reply_server(reply.clone(), window, cx)
                    },
                )),
            );
        }
        body.child(
            buttons.cancel(
                icon_button(
                    &theme,
                    "server-cancel",
                    ButtonIcon::Cross,
                    tr("Cancel"),
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.cancel_dialog(window, cx);
                })),
            ),
        )
    }

    // --- commands ---------------------------------------------------------------

    /// `cm_NetworkQuickConnect`: an address, without saving it.
    pub(crate) fn quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_prompt(
            tr("Connect to (sftp://, scp://, ftp://, ftpes://, ftps:// or smb://user@host:port/folder):"),
            "sftp://",
            false,
            |this, text, _, _, cx| {
                let panel = this.active_panel().clone();
                this.go_to_text(panel, text, None, cx);
            },
            window,
            cx,
        );
    }

    /// Goes to a saved site in the active panel.
    pub(crate) fn connect_site(&mut self, site: &Site, cx: &mut Context<Self>) {
        match Location::parse_url(&site.url) {
            Ok(location) => {
                if let Some(server) = location.server() {
                    Network::global().set_profile(server, profile(site));
                }
                self.update_active(cx, |panel, cx| panel.navigate(location, None, cx));
            }
            Err(message) => self.show_message(format!("{}: {message}", site.name), cx),
        }
    }

    /// `cm_NetworkDisconnect` (upstream `CloseNetworkConnection`): closes
    /// the active panel's connection; panels on that server go home.
    pub(crate) fn disconnect(&mut self, cx: &mut Context<Self>) {
        let location = self.active_panel().read(cx).location().clone();
        if let (Some(name), path) = (location.plugin(), location.source_path()) {
            return self.disconnect_plugin(name, path, cx);
        }
        let Some(server) = location.server().cloned() else {
            self.show_message(
                tr("The active panel is not on a server or in a plugin").into(),
                cx,
            );
            return;
        };
        Network::global().disconnect(&server);
        let home = Location::Local(home_dir().unwrap_or_else(|| "/".into()));
        for panel in self.all_panels() {
            if panel.read(cx).location().server() == Some(&server) {
                panel.update(cx, |panel, cx| panel.navigate(home.clone(), None, cx));
            }
        }
        self.show_message(trf!("Disconnected from {server}", server), cx);
    }

    /// Shows the place `text` names (a path or a URL) in `panel`. Paths are
    /// looked up off the UI thread: a dead network mount may take forever.
    pub(crate) fn go_to_text(
        &mut self,
        panel: Entity<FilePanel>,
        text: String,
        sort: Option<crate::model::Sort>,
        cx: &mut Context<Self>,
    ) {
        let go = move |panel: &Entity<FilePanel>, location: Location, cx: &mut Context<Self>| {
            panel.update(cx, |panel, cx| panel.navigate_sorted(location, sort, cx))
        };
        if crate::location::is_url(&text) {
            match Location::parse_url(&text) {
                Ok(location) => go(&panel, location, cx),
                Err(message) => self.show_message(message, cx),
            }
            return;
        }
        let base = panel.read(cx).location().clone();
        let before = panel.read(cx).generation();
        let typed = text.clone();
        let mut lookup = crate::location::off_ui(move || Location::parse(&typed, &base));
        cx.spawn(async move |this, cx| {
            let timer = cx.background_executor().timer(Duration::from_secs(1));
            let found = match futures::future::select(&mut lookup, timer).await {
                futures::future::Either::Left((found, _)) => found,
                futures::future::Either::Right(_) => {
                    this.update(cx, |this, cx| {
                        this.show_panel_message(&panel, trf!("Waiting for {text}…", text), cx)
                    })
                    .ok();
                    lookup.await
                }
            };
            this.update(cx, |this, cx| {
                // The panel went elsewhere meanwhile.
                if panel.read(cx).generation() != before {
                    return;
                }
                match found.ok().flatten() {
                    Some(location) => go(&panel, location, cx),
                    None => this.show_message(format!("{text}: no such directory"), cx),
                }
            })
            .ok();
        })
        .detach();
    }
}
