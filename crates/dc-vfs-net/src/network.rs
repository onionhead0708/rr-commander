// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The open connections, shared by panels and operations (upstream
//! `ActiveConnectionList`, `ftpfunc.pas`).

use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

use dc_core::Control;

use crate::{
    ftp,
    prompt::{NoPrompter, Prompt, Prompter, Reply},
    proxy::{Proxy, Tunnel},
    remote::Remote,
    runtime::{POLL, cancelled, runtime},
    server::{Profile, Protocol, Server},
    session::{Lease, Session},
    sftp::{self, Login, Sftp},
    shell, smb,
};

/// A connection nobody used this long is tried out before it is trusted:
/// the server or a router may have dropped it without a word.
const STALE: Duration = Duration::from_secs(15);
/// How long that trial may take.
const PROBE: Duration = Duration::from_secs(5);
/// Exclusive connections kept for the next use.
const MAX_IDLE: usize = 3;

/// All servers of this process. Cheap to clone.
#[derive(Clone)]
pub struct Network(Arc<Inner>);

struct Inner {
    servers: Mutex<HashMap<Server, Arc<Account>>>,
    prompter: Mutex<Arc<dyn Prompter>>,
    ssh_dir: Option<PathBuf>,
}

/// What is known about one server.
#[derive(Default)]
pub(crate) struct Account {
    state: Mutex<State>,
    /// Signalled when a connection attempt ended.
    connected: Condvar,
}

#[derive(Default)]
struct State {
    profile: Profile,
    password: Option<String>,
    proxy_password: Option<String>,
    certificates: HashSet<String>,
    sftp: Option<(Arc<Sftp>, Instant)>,
    idle: Vec<ftp::Ftp>,
    /// The other protocols, and when they were used last.
    others: Vec<(Box<dyn Remote>, Instant)>,
    /// One attempt at a time, so the user is asked once.
    connecting: bool,
    /// Bumped by a disconnect: older connections are not taken back.
    generation: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Network {
    /// No connections yet. `ssh_dir` holds `known_hosts` and the default
    /// keys; without it nothing is remembered.
    pub fn new(ssh_dir: Option<PathBuf>) -> Self {
        Self(Arc::new(Inner {
            servers: Mutex::default(),
            prompter: Mutex::new(Arc::new(NoPrompter)),
            ssh_dir,
        }))
    }

    /// The one the program uses, with the user's `~/.ssh`.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<Network> = OnceLock::new();
        GLOBAL.get_or_init(|| {
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
            Self::new(
                home.filter(|h| !h.is_empty())
                    .map(|h| Path::new(&h).join(".ssh")),
            )
        })
    }

    /// Who answers questions from now on.
    pub fn set_prompter(&self, prompter: Arc<dyn Prompter>) {
        *lock(&self.0.prompter) = prompter;
    }

    fn account(&self, server: &Server) -> Arc<Account> {
        lock(&self.0.servers)
            .entry(server.clone())
            .or_default()
            .clone()
    }

    /// How to log in to `server` from the next connection on.
    pub fn set_profile(&self, server: &Server, profile: Profile) {
        lock(&self.account(server).state).profile = profile;
    }

    /// Accepts a TLS certificate by its fingerprint.
    pub fn trust_certificate(&self, server: &Server, fingerprint: &str) {
        lock(&self.account(server).state)
            .certificates
            .insert(fingerprint.to_owned());
    }

    /// Whether a connection to `server` was made and not closed.
    pub fn is_connected(&self, server: &Server) -> bool {
        let account = lock(&self.0.servers).get(server).cloned();
        account.is_some_and(|account| {
            let state = lock(&account.state);
            state.sftp.as_ref().is_some_and(|(s, _)| !s.is_closed())
                || !state.idle.is_empty()
                || state.others.iter().any(|(other, _)| !other.is_closed())
        })
    }

    /// Closes the connections to `server` and forgets its password.
    /// Operations that still use one finish first. Does not wait for the
    /// server.
    pub fn disconnect(&self, server: &Server) {
        let account = self.account(server);
        let mut state = lock(&account.state);
        state.generation += 1;
        state.password = None;
        state.proxy_password = None;
        let old = (
            state.sftp.take(),
            std::mem::take(&mut state.idle),
            std::mem::take(&mut state.others),
        );
        drop(state);
        let _runtime = runtime().enter();
        drop(old);
    }

    /// The directory `server` starts in. Connects if needed.
    pub fn home(&self, server: &Server, control: &Control) -> io::Result<PathBuf> {
        Ok(self.lease(server, control)?.home().to_owned())
    }

    /// A working connection to `server`: an open one, or a new one after
    /// asking what is needed. Blocks, but not longer than the time limits,
    /// the user's answers and `control` allow.
    pub(crate) fn lease(&self, server: &Server, control: &Control) -> io::Result<Lease> {
        let account = self.account(server);
        let wrap = |session, generation, profile: &Profile| Lease {
            account: account.clone(),
            charset: encoding_rs::Encoding::for_label(profile.encoding.as_bytes()),
            generation,
            session: Some(session),
            control: control.clone(),
            broken: false,
        };
        loop {
            if control.is_cancelled() {
                return Err(cancelled());
            }
            let mut state = lock(&account.state);
            let generation = state.generation;
            let found = match server.protocol {
                Protocol::Sftp => state
                    .sftp
                    .clone()
                    .map(|(sftp, used)| (used.elapsed(), Session::Sftp(sftp))),
                Protocol::Scp | Protocol::Smb => state
                    .others
                    .pop()
                    .map(|(other, used)| (used.elapsed(), Session::Other(other))),
                _ => state
                    .idle
                    .pop()
                    .map(|ftp| (ftp.idle(), Session::Ftp(Box::new(ftp)))),
            };
            if let Some((idle, session)) = found {
                let mut lease = wrap(session, generation, &state.profile);
                drop(state);
                // A refused probe drops the connection; look again.
                if idle < STALE || lease.probe(PROBE).is_ok() {
                    return Ok(lease);
                }
                lease.broken = true;
                continue;
            }
            if state.connecting {
                // Another thread connects: wait for it, but stay
                // cancellable.
                let _ = account
                    .connected
                    .wait_timeout(state, POLL)
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            }
            state.connecting = true;
            let profile = state.profile.clone();
            let mut certificates = state.certificates.clone();
            let password = state.password.clone();
            let proxy_password = state.proxy_password.clone();
            drop(state);

            let attempt = Attempt(&account);
            let prompter = lock(&self.0.prompter).clone();
            let known_hosts = self.0.ssh_dir.as_ref().map(|dir| dir.join("known_hosts"));
            let mut login = Login {
                profile: &profile,
                prompter: &*prompter,
                control,
                known_hosts: known_hosts.as_deref(),
                ssh_dir: self.0.ssh_dir.as_deref(),
                password,
                tunnel: tunnel(server, &profile.proxy, proxy_password, &*prompter, control)?,
            };
            tracing::info!(%server, "connecting");
            let result = match server.protocol {
                Protocol::Sftp => {
                    sftp::connect(server, &mut login).map(|sftp| Session::Sftp(Arc::new(sftp)))
                }
                Protocol::Scp => {
                    shell::connect(server, &mut login).map(|shell| Session::Other(Box::new(shell)))
                }
                Protocol::Smb => {
                    smb::connect(server, &mut login).map(|smb| Session::Other(Box::new(smb)))
                }
                _ => ftp::connect(server, &mut login, &mut certificates)
                    .map(|ftp| Session::Ftp(Box::new(ftp))),
            };
            let proxy_password = login.tunnel.take().map(|tunnel| tunnel.password);
            let password = login.password.take();
            let mut state = lock(&account.state);
            match result {
                Ok(session) => {
                    state.password = password;
                    state.proxy_password = proxy_password;
                    state.certificates.extend(certificates);
                    if let Session::Sftp(sftp) = &session {
                        state.sftp = Some((sftp.clone(), Instant::now()));
                    }
                    let generation = state.generation;
                    drop(state);
                    drop(attempt);
                    return Ok(wrap(session, generation, &profile));
                }
                Err(err) => {
                    tracing::info!(%server, "not connected: {err}");
                    // Never a wrong password twice.
                    state.password = None;
                    state.proxy_password = None;
                    drop(state);
                    return Err(err);
                }
            }
        }
    }
}

/// The way through the proxy at `url`, asking for its password; `None` when
/// there is no proxy.
fn tunnel(
    server: &Server,
    url: &str,
    password: Option<String>,
    prompter: &dyn Prompter,
    control: &Control,
) -> io::Result<Option<Tunnel>> {
    if url.trim().is_empty() {
        return Ok(None);
    }
    // Never past a proxy somebody asked for.
    let proxy = Proxy::parse_url(url)
        .ok_or_else(|| io::Error::other(format!("{url}: not a proxy's address")))?;
    let password = match password {
        Some(password) => password,
        None if proxy.needs_password() => {
            let prompt = Prompt::Secret {
                server: server.clone(),
                what: format!("Password of the proxy {proxy}"),
                is_password: false,
                attempt: 0,
            };
            match prompter.ask(prompt, control) {
                Reply::Secret(secret) => secret,
                _ => return Err(cancelled()),
            }
        }
        None => String::new(),
    };
    Ok(Some(Tunnel { proxy, password }))
}

/// Ends `connecting`, also when the attempt panics.
struct Attempt<'a>(&'a Account);

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).connecting = false;
        self.0.connected.notify_all();
    }
}

impl Account {
    /// Takes a connection back after use.
    pub(crate) fn give_back(&self, session: Session, generation: u64, broken: bool) {
        // Closing one may have something to send.
        let _runtime = runtime().enter();
        let mut state = lock(&self.state);
        let current = state.generation == generation;
        match session {
            Session::Sftp(sftp) => {
                let Some((shared, used)) = &mut state.sftp else {
                    return;
                };
                if !Arc::ptr_eq(shared, &sftp) {
                    return;
                }
                if broken || sftp.is_closed() {
                    state.sftp = None;
                } else {
                    *used = Instant::now();
                }
            }
            Session::Ftp(mut ftp) => {
                if current && !broken && !ftp.is_busy() && state.idle.len() < MAX_IDLE {
                    ftp.touch();
                    state.idle.push(*ftp);
                }
            }
            Session::Other(other) => {
                if current && !broken && !other.is_closed() && state.others.len() < MAX_IDLE {
                    state.others.push((other, Instant::now()));
                }
            }
        }
    }
}
