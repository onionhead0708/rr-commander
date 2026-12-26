// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Network file systems: SFTP, FTP and FTP over TLS (upstream's FTP plugin,
//! `doublecmd/plugins/wfx/ftp/src/`), ADR-000066.
//!
//! Everything here blocks the calling thread, so it must run on a worker
//! thread; nothing blocks forever. Each step on the wire has a time limit
//! and gives up within [`runtime::POLL`] when its
//! [`Control`](dc_core::Control) is cancelled.
//!
//! Must not depend on GPUI or any UI crate. Passwords and unknown host keys
//! are asked through a [`Prompter`].

mod ftp;
pub mod network;
pub mod operations;
pub mod prompt;
mod proxy;
mod remote;
mod runtime;
pub mod server;
mod session;
mod sftp;
mod shell;
mod smb;
pub mod source;
mod tls;

pub use network::Network;
pub use operations::{
    ChangeRemoteModeOperation, DeleteRemoteOperation, MakeRemoteDirOperation, Place,
    RenameRemoteOperation, TransferOperation,
};
pub use prompt::{ChannelPrompter, PendingPrompt, Prompt, Prompter, Reply};
pub use proxy::{Proxy, ProxyKind};
pub use server::{Profile, Protocol, Server};
pub use source::{RemoteFile, RemoteFileSource, download};
