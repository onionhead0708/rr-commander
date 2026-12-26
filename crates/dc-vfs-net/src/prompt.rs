// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What connecting may have to ask the user. As with operation questions
//! ([`dc_core::ask`]) the worker thread waits for the reply, never the UI.

use std::{
    fmt,
    sync::mpsc::{self, RecvTimeoutError, Sender},
};

use dc_core::Control;

use crate::{runtime::POLL, server::Server};

/// A question about a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// A password, passphrase or one-time code.
    Secret {
        /// Where to.
        server: Server,
        /// What the server (or key) wants, e.g. `Password`.
        what: String,
        /// Whether this is the account's password, which may be stored; a
        /// passphrase or one-time code is not.
        is_password: bool,
        /// How many replies were wrong already: with 0 a stored password
        /// can be tried, later ones have to come from the user.
        attempt: u32,
    },
    /// The SSH server is not in `known_hosts`.
    UnknownHost {
        /// Where to.
        server: Server,
        /// The key's type, e.g. `ssh-ed25519`.
        key_type: String,
        /// `SHA256:…`, as `ssh` shows it.
        fingerprint: String,
    },
    /// The TLS certificate cannot be verified.
    BadCertificate {
        /// Where to.
        server: Server,
        /// Why not.
        reason: String,
        /// SHA-256 of the certificate, hexadecimal.
        fingerprint: String,
    },
}

impl Prompt {
    /// The server it is about.
    pub fn server(&self) -> &Server {
        match self {
            Self::Secret { server, .. }
            | Self::UnknownHost { server, .. }
            | Self::BadCertificate { server, .. } => server,
        }
    }
}

/// The user's reply.
#[derive(Clone, PartialEq, Eq)]
pub enum Reply {
    /// The secret asked for.
    Secret(String),
    /// Connect this time.
    Once,
    /// Connect, and do not ask about this key or certificate again.
    Always,
    /// Do not connect.
    Cancel,
}

/// Never shows the secret.
impl fmt::Debug for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Secret(_) => "Secret(…)",
            Self::Once => "Once",
            Self::Always => "Always",
            Self::Cancel => "Cancel",
        })
    }
}

/// Something that can ask the user.
pub trait Prompter: Send + Sync {
    /// Asks and waits for the reply, or until `control` is cancelled
    /// ([`Reply::Cancel`] then).
    fn ask(&self, prompt: Prompt, control: &Control) -> Reply;
}

/// Refuses everything: for tests and before the UI is there.
pub(crate) struct NoPrompter;

impl Prompter for NoPrompter {
    fn ask(&self, _: Prompt, _: &Control) -> Reply {
        Reply::Cancel
    }
}

/// A question on its way to the UI.
pub struct PendingPrompt {
    /// The question.
    pub prompt: Prompt,
    control: Control,
    reply: Sender<Reply>,
}

impl PendingPrompt {
    /// Answers it. Dropping it unanswered is [`Reply::Cancel`].
    pub fn reply(self, reply: Reply) {
        // The connection attempt may be gone; nothing to do then.
        let _ = self.reply.send(reply);
    }

    /// Whether nobody waits for the answer any more (Esc in the panel).
    pub fn is_cancelled(&self) -> bool {
        self.control.is_cancelled()
    }
}

/// A [`Prompter`] that hands the questions to `deliver`.
pub struct ChannelPrompter<F>(
    /// Gets each question, on the asking thread; must not block.
    pub F,
);

impl<F: Fn(PendingPrompt) + Send + Sync> Prompter for ChannelPrompter<F> {
    fn ask(&self, prompt: Prompt, control: &Control) -> Reply {
        let (reply, answer) = mpsc::channel();
        (self.0)(PendingPrompt {
            prompt,
            control: control.clone(),
            reply,
        });
        loop {
            match answer.recv_timeout(POLL) {
                Ok(reply) => return reply,
                Err(RecvTimeoutError::Disconnected) => return Reply::Cancel,
                Err(RecvTimeoutError::Timeout) if control.is_cancelled() => return Reply::Cancel,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn prompt() -> Prompt {
        Prompt::Secret {
            server: Server::new(crate::Protocol::Ftp, "h", 0, "u"),
            what: "Password".into(),
            is_password: true,
            attempt: 0,
        }
    }

    #[test]
    fn cancelling_stops_waiting_for_the_user() {
        let kept = Mutex::new(Vec::new());
        let prompter = ChannelPrompter(|pending| kept.lock().unwrap().push(pending));
        let control = Control::new();
        control.cancel();
        assert_eq!(prompter.ask(prompt(), &control), Reply::Cancel);
        assert!(kept.lock().unwrap()[0].is_cancelled());
    }

    #[test]
    fn an_unanswered_question_is_a_no() {
        let prompter = ChannelPrompter(drop);
        assert_eq!(prompter.ask(prompt(), &Control::new()), Reply::Cancel);
    }

    #[test]
    fn secrets_are_not_logged() {
        let shown = format!("{:?}", Reply::Secret("hunter2".into()));
        assert!(!shown.contains("hunter2"));
    }
}
