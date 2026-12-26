// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File system (WFX) plugins in panels (ADR-000070): which there are, the
//! session each has while the program runs, their passwords in the system's
//! keyring, and what the user does with them apart from file operations
//! (upstream `TWfxPluginFileSource` and `TVfsFileSource`,
//! `doublecmd/src/filesources/`).

use std::{
    collections::HashMap,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc as std_mpsc},
    time::Duration,
};

use dc_core::{
    Capabilities, Control, EntryKind, FileEntry, FileSource, SourceError, source::Listing,
};
use dc_plugins::{
    PluginError, Secret,
    wdx::{DetectString, FileFacts, Value},
    wfx::{
        Executed, Icon, LogKind, PasswordError, PluginPasswords, WfxFileSource, WfxInfo, WfxPlugin,
        WfxSession,
    },
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{Context, Entity, Task, Window};

use crate::{
    config::Config,
    content::PATIENCE,
    i18n::{tr, trf},
    location::{Location, home_dir, off_ui},
    panel::FilePanel,
    workspace::Workspace,
};

/// How often a plugin that waits for the keyring looks whether it was
/// cancelled.
const WATCH: Duration = Duration::from_millis(100);
/// How long a plugin in the middle of something may take before
/// disconnecting ends it.
const DISCONNECT_WAIT: Duration = Duration::from_secs(3);

/// The configured plugins.
#[derive(Default)]
struct Registry {
    /// Name and file.
    plugins: Vec<(String, PathBuf)>,
    /// Where they keep their settings.
    config_dir: PathBuf,
    /// Those used so far, by name.
    sessions: HashMap<String, WfxSession>,
    /// The files their fields are for; `None` fits nothing.
    detect: HashMap<String, Arc<Option<DetectString>>>,
    /// How often their values or icons failed.
    failures: HashMap<String, u32>,
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

fn registry() -> MutexGuard<'static, Registry> {
    REGISTRY
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Takes the plugins of `config` from now on. One that is gone or has
/// another file ends with the last thing that still uses it.
pub fn configure(config: &Config) {
    let mut plugins = Vec::new();
    config.with_path_vars(|vars| {
        for plugin in config.settings.plugins.enabled_file_systems() {
            let path = dc_config::hotlist::expand_path(&plugin.path, vars);
            plugins.push((plugin.name.clone(), PathBuf::from(path)));
        }
    });
    let mut registry = registry();
    registry.plugins = plugins;
    registry.config_dir = config.plugin_dir();
    let Registry {
        plugins, sessions, ..
    } = &mut *registry;
    let gone: Vec<(String, WfxSession)> = sessions
        .extract_if(|name, session| {
            let file = plugins.iter().find(|(n, _)| n == name).map(|(_, f)| f);
            file.map(PathBuf::as_path) != Some(session.plugin().path())
        })
        .collect();
    for (name, _) in &gone {
        registry.detect.remove(name);
    }
    registry.failures.clear();
    // Ending one may take seconds.
    if !gone.is_empty() {
        std::thread::spawn(move || drop(gone));
    }
}

/// The name of the plugin `name` as configured, which may differ in case.
pub fn configured_name(name: &str) -> Option<String> {
    let name = name.to_lowercase();
    registry()
        .plugins
        .iter()
        .find(|(n, _)| n.to_lowercase() == name)
        .map(|(n, _)| n.clone())
}

/// The session of the plugin `name`. Starts nothing yet.
pub fn session(name: &str) -> Result<WfxSession, String> {
    let mut registry = registry();
    if let Some(session) = registry.sessions.get(name) {
        return Ok(session.clone().with_prompts(crate::archives::prompts()));
    }
    if name.is_empty() {
        return Err(tr("Open one of the plugins first").into());
    }
    let Some((_, path)) = registry.plugins.iter().find(|(n, _)| n == name) else {
        return Err(trf!("There is no file system plugin called {name}", name));
    };
    // Plugins may want to write their settings.
    if let Err(err) = std::fs::create_dir_all(&registry.config_dir) {
        tracing::warn!("plugin settings directory: {err}");
    }
    let plugin = WfxPlugin::new(path.clone(), registry.config_dir.clone(), name);
    let session = WfxSession::new(plugin);
    session.set_passwords(Arc::new(Keyring(name.to_owned())));
    let label = name.to_owned();
    session.set_log(Arc::new(move |kind, text: &str| match kind {
        LogKind::Error => tracing::warn!(plugin = label, "{text}"),
        _ => tracing::debug!(plugin = label, ?kind, "{text}"),
    }));
    registry.sessions.insert(name.to_owned(), session.clone());
    Ok(session.with_prompts(crate::archives::prompts()))
}

/// Whether the plugin `name` runs.
pub fn is_running(name: &str) -> bool {
    let session = registry().sessions.get(name).cloned();
    session.is_some_and(|session| session.is_running())
}

/// The file source of the plugin `name`, or the list of them all.
pub fn open(name: &str) -> Result<Arc<dyn FileSource>, SourceError> {
    if name.is_empty() {
        return Ok(Arc::new(PluginList));
    }
    match session(name) {
        Ok(session) => Ok(Arc::new(WfxFileSource::new(session))),
        Err(message) => Err(SourceError::Io {
            path: name.into(),
            source: io::Error::other(message),
        }),
    }
}

// --- columns and icons (ADR-000075) ---------------------------------------------

/// What the plugin `name` offers, if it was used already.
pub fn known_info(name: &str) -> Option<WfxInfo> {
    let session = registry().sessions.get(name).cloned();
    session?.known_info()
}

/// After so many failures a plugin is not asked for values and icons any more:
/// each crash costs its connections.
const MAX_FAILURES: u32 = 3;

/// Calls the plugin `name` in the background: only if it runs already, and
/// its questions are not answered, so that no dialog comes from drawing.
fn background<T>(
    name: &str,
    control: &Control,
    call: impl FnOnce(&WfxSession) -> Result<T, PluginError>,
) -> Result<Option<T>, PluginError> {
    let session = {
        let registry = registry();
        let failures = registry.failures.get(name).copied().unwrap_or(0);
        let session = registry.sessions.get(name).cloned();
        session.filter(|_| failures < MAX_FAILURES)
    };
    let Some(session) = session.filter(WfxSession::is_running) else {
        return Ok(None);
    };
    let result = call(&session);
    if let Err(err) = &result
        && !control.is_cancelled()
        && !(err.is_cancelled() && session.is_running())
    {
        let mut registry = registry();
        let failures = registry.failures.entry(name.to_owned()).or_default();
        *failures += 1;
        if *failures == MAX_FAILURES {
            tracing::warn!(plugin = name, "no more columns and icons: {err}");
        }
    }
    result.map(Some)
}

/// The values of the plugin's fields (name and unit) for `entry` of `dir`,
/// empty where there are none; `None` if the plugin does not run. Blocking.
pub fn values(
    name: &str,
    dir: &Path,
    entry: &FileEntry,
    fields: &[(&str, &str)],
    control: &Control,
) -> Result<Option<Vec<Value>>, PluginError> {
    let mut values = vec![Value::Empty; fields.len()];
    let Some(info) = known_info(name).and_then(|info| info.content) else {
        return Ok(Some(values));
    };
    let known = registry().detect.get(name).cloned();
    let detect = known.unwrap_or_else(|| {
        let detect = DetectString::parse(&info.detect);
        let detect = Arc::new(match detect {
            Ok(detect) => Some(detect),
            Err(err) => {
                tracing::warn!(plugin = name, "{err}");
                None
            }
        });
        (registry().detect).insert(name.to_owned(), detect.clone());
        detect
    });
    let path = dir.join(&entry.name);
    let mut facts = FileFacts::new(&path, entry.size, entry.is_dir_like());
    // There may be a local file of that name, which is another one.
    facts.path = PathBuf::new();
    if !detect.as_ref().as_ref().is_some_and(|d| d.matches(&facts)) {
        return Ok(Some(values));
    }
    let (mut places, mut wanted) = (Vec::new(), Vec::new());
    for (place, (field, unit)) in fields.iter().enumerate() {
        if let Some(index) = info.field_index(field) {
            places.push(place);
            wanted.push((index, info.fields[index].unit_index(unit)));
        }
    }
    let found = background(name, control, |session| {
        session.values(&path, &wanted, PATIENCE, control)
    })?;
    let Some(found) = found else {
        return Ok(None);
    };
    for (place, value) in places.into_iter().zip(found) {
        values[place] = value;
    }
    Ok(Some(values))
}

/// The plugin's icon for `path`; `None` if it does not run. Blocking.
pub fn icon(
    name: &str,
    path: &Path,
    is_dir: bool,
    size: u32,
    control: &Control,
) -> Result<Option<Icon>, PluginError> {
    background(name, control, |session| {
        session.icon(path, is_dir, size, PATIENCE, control)
    })
}

/// The plugins that run.
fn running() -> Vec<WfxSession> {
    let sessions: Vec<_> = registry().sessions.values().cloned().collect();
    sessions.into_iter().filter(|s| s.is_running()).collect()
}

/// Whether there is something to end before the program does.
pub fn any_running() -> bool {
    !running().is_empty() || crate::content::any_running() || crate::copies::any()
}

/// Ends all plugins, side by side, content plugins too, and removes opened
/// copies. Blocking.
pub fn shut_down() {
    std::thread::scope(|scope| {
        for session in running() {
            scope.spawn(move || session.shutdown());
        }
        scope.spawn(crate::content::shut_down);
        scope.spawn(crate::copies::clean_up);
    });
}

/// `wfx://`: the plugins as folders (upstream `TVfsFileSource`).
struct PluginList;

impl FileSource for PluginList {
    fn capabilities(&self) -> Capabilities {
        Capabilities::LIST
    }

    fn list(&self, dir: &Path, _: usize) -> Result<Listing, SourceError> {
        if dir.parent().is_some() {
            return Err(SourceError::Io {
                path: dir.to_owned(),
                source: io::ErrorKind::NotFound.into(),
            });
        }
        let mut entries: Vec<FileEntry> = Vec::new();
        for (name, _) in &registry().plugins {
            // Of several with one name the first counts.
            if entries.iter().any(|e| e.name == OsStr::new(name)) {
                continue;
            }
            entries.push(FileEntry {
                name: name.into(),
                kind: EntryKind::Dir,
                size: 0,
                modified: None,
                accessed: None,
                created: None,
                mode: None,
                uid: None,
                gid: None,
                attributes: None,
            });
        }
        Ok(Box::new(std::iter::once(Ok(entries))))
    }

    fn real_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }
}

// --- passwords -----------------------------------------------------------------

/// What a plugin wants of the keyring.
enum KeyringCall {
    Load,
    Save(Secret),
    Delete,
}

type KeyringReply = Result<Secret, PasswordError>;

struct KeyringRequest {
    /// `wfx://Plugin/connection`.
    url: String,
    call: KeyringCall,
    reply: std_mpsc::Sender<KeyringReply>,
}

static KEYRING: OnceLock<mpsc::UnboundedSender<KeyringRequest>> = OnceLock::new();

/// The passwords of one plugin. It only reaches its own.
struct Keyring(String);

impl Keyring {
    fn ask(&self, connection: &str, call: KeyringCall, control: &Control) -> KeyringReply {
        let (reply, receiver) = std_mpsc::channel();
        let request = KeyringRequest {
            url: format!("wfx://{}/{connection}", self.0),
            call,
            reply,
        };
        KEYRING
            .get()
            .and_then(|sender| sender.unbounded_send(request).ok())
            .ok_or(PasswordError::Failed)?;
        loop {
            match receiver.recv_timeout(WATCH) {
                Ok(reply) => return reply,
                Err(std_mpsc::RecvTimeoutError::Timeout) if !control.is_cancelled() => {}
                Err(_) => return Err(PasswordError::Failed),
            }
        }
    }
}

impl PluginPasswords for Keyring {
    fn load(&self, connection: &str, may_ask: bool, control: &Control) -> KeyringReply {
        if !may_ask {
            // The system may ask to unlock the keyring; nobody can tell.
            return Err(PasswordError::NotFound);
        }
        self.ask(connection, KeyringCall::Load, control)
    }

    fn save(
        &self,
        connection: &str,
        password: &Secret,
        control: &Control,
    ) -> Result<(), PasswordError> {
        self.ask(connection, KeyringCall::Save(password.clone()), control)
            .map(|_| ())
    }

    fn delete(&self, connection: &str, control: &Control) -> Result<(), PasswordError> {
        self.ask(connection, KeyringCall::Delete, control)
            .map(|_| ())
    }
}

impl Workspace {
    /// Serves the plugins' passwords from now on; the keyring is only
    /// reached from the main thread.
    pub(crate) fn serve_keyring(cx: &mut Context<Self>) -> Task<()> {
        let (sender, mut receiver) = mpsc::unbounded::<KeyringRequest>();
        let _ = KEYRING.set(sender);
        cx.spawn(async move |_, cx| {
            while let Some(KeyringRequest { url, call, reply }) = receiver.next().await {
                cx.update(|cx| {
                    let failed = |err: anyhow::Error| {
                        tracing::warn!("keyring: {err:#}");
                        PasswordError::Failed
                    };
                    match call {
                        KeyringCall::Load => {
                            let task = cx.read_credentials(&url);
                            cx.spawn(async move |_| {
                                let found = task.await.map_err(failed).and_then(|found| {
                                    let (_, secret) = found.ok_or(PasswordError::NotFound)?;
                                    let text = String::from_utf8(secret);
                                    text.map(Secret::new).map_err(|_| PasswordError::Failed)
                                });
                                let _ = reply.send(found);
                            })
                            .detach();
                        }
                        KeyringCall::Save(password) => {
                            let text = password.expose().as_bytes();
                            let task = cx.write_credentials(&url, "plugin", text);
                            cx.spawn(async move |_| {
                                let done = task.await.map_err(failed);
                                let _ = reply.send(done.map(|()| Secret::default()));
                            })
                            .detach();
                        }
                        KeyringCall::Delete => {
                            let task = cx.delete_credentials(&url);
                            cx.spawn(async move |_| {
                                let done = task.await.map_err(failed);
                                let _ = reply.send(done.map(|()| Secret::default()));
                            })
                            .detach();
                        }
                    }
                });
            }
        })
    }

    // --- commands --------------------------------------------------------------

    /// `cm_OpenVirtualFileSystemList`: the list of plugins in the active
    /// panel, or the plugin of the parameter `plugin`.
    pub(crate) fn open_plugin_list(&mut self, params: &[String], cx: &mut Context<Self>) {
        let wanted = params.iter().find_map(|p| {
            let (key, value) = p.split_once('=')?;
            key.eq_ignore_ascii_case("plugin").then_some(value)
        });
        let location = match wanted.filter(|name| !name.is_empty()) {
            None => Location::plugin_list(),
            Some(name) => match configured_name(name) {
                Some(name) => Location::plugin_root(name),
                None => {
                    let message = trf!("There is no file system plugin called {name}", name);
                    return self.show_message(message, cx);
                }
            },
        };
        self.update_active(cx, |panel, cx| panel.navigate(location, None, cx));
    }

    /// Has the plugin open the file at `path` (`FsExecuteFile`, upstream
    /// `uFileSourceUtil.ChooseFile`).
    pub(crate) fn open_in_plugin(
        &mut self,
        panel: Entity<FilePanel>,
        name: String,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let session = match session(&name) {
            Ok(session) => session,
            Err(message) => return self.show_message(message, cx),
        };
        let before = panel.read(cx).generation();
        let file_name = path.file_name().map(OsStr::to_owned);
        let file = path.clone();
        let run = off_ui(move || {
            let control = Control::new();
            let done = session.execute(&file, "open", &control)?;
            let local = match done {
                Executed::OpenYourself => session.local_name(&file, &control)?,
                _ => None,
            };
            Ok::<_, dc_plugins::PluginError>((done, local))
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = run.await else { return };
            this.update(cx, |this, cx| {
                let shown = path.file_name().unwrap_or_default().to_string_lossy();
                match result {
                    Ok((Executed::Done, _)) => {
                        if panel.read(cx).generation() == before {
                            panel.update(cx, |panel, cx| panel.refresh(cx));
                        }
                    }
                    Ok((Executed::GoTo(path), _)) => {
                        // Unless the user went elsewhere meanwhile.
                        if panel.read(cx).generation() == before {
                            let location = Location::Plugin { name, path };
                            panel.update(cx, |panel, cx| panel.navigate(location, None, cx));
                        }
                    }
                    Ok((Executed::OpenYourself, Some(local))) => this.open_file(local, cx),
                    Ok((Executed::OpenYourself, None)) => {
                        // Unless the user went elsewhere meanwhile.
                        if panel.read(cx).generation() == before
                            && let Some(name) = file_name
                        {
                            this.open_copy(panel, &name, crate::workspace::Purpose::Launch, cx);
                        }
                    }
                    Ok((Executed::Failed(reason), _)) => {
                        let reason = reason.unwrap_or_else(|| "the plugin cannot open it".into());
                        this.show_message(format!("{shown}: {reason}"), cx)
                    }
                    Err(err) => this.show_message(format!("{shown}: {err}"), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Alt+Enter in a plugin: its own window or message about `path`, or
    /// ours if it has none.
    pub(crate) fn plugin_properties(
        &mut self,
        name: String,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = match session(&name) {
            Ok(session) => session,
            Err(message) => return self.show_message(message, cx),
        };
        let run = off_ui(move || session.execute(&path, "properties", &Control::new()));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = run.await else { return };
            this.update_in(cx, |this, window, cx| match result {
                Ok(Executed::Done) => {}
                Err(err) if err.is_cancelled() => {}
                // A question of the plugin may have come up since.
                _ if this.dialog.is_some() => {}
                _ => this.show_properties(window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// `cm_NetworkDisconnect` in a plugin: ends it; panels in it go home.
    pub(crate) fn disconnect_plugin(&mut self, name: &str, path: &Path, cx: &mut Context<Self>) {
        let session = match session(name) {
            Ok(session) => session,
            Err(message) => return self.show_message(message, cx),
        };
        let home = Location::Local(home_dir().unwrap_or_else(|| "/".into()));
        for panel in self.all_panels() {
            if panel.read(cx).location().plugin() == Some(name) {
                panel.update(cx, |panel, cx| panel.navigate(home.clone(), None, cx));
            }
        }
        self.show_message(trf!("Disconnecting from {name}…", name), cx);
        let path = path.to_owned();
        let ended = off_ui(move || {
            let control = Control::new();
            let (done, wait) = std_mpsc::channel::<()>();
            std::thread::scope(|scope| {
                let control = &control;
                scope.spawn(move || {
                    let late = wait.recv_timeout(DISCONNECT_WAIT);
                    if late == Err(std_mpsc::RecvTimeoutError::Timeout) {
                        control.cancel();
                    }
                });
                let result = session.disconnect(&path, control);
                drop(done);
                if let Err(err) = result {
                    tracing::debug!("disconnect: {err}");
                }
            });
            session.shutdown();
        });
        let name = name.to_owned();
        cx.spawn(async move |this, cx| {
            let _ = ended.await;
            this.update(cx, |this, cx| {
                this.show_message(trf!("Disconnected from {name}", name), cx)
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{Target, Transfer, plan_delete, plan_mkdir, plan_transfer};

    /// The registry is one for the whole program, so this is one test.
    #[test]
    fn plugins_as_locations() {
        let plugin = |name: &str| dc_config::FileSystemPlugin {
            name: name.into(),
            path: format!("/none/{name}.wfx"),
            ..Default::default()
        };
        let mut settings = dc_config::Settings::default();
        settings.plugins.file_systems = vec![plugin("My Net"), plugin("my net"), plugin("Two")];
        let config_dir = tempfile::tempdir().unwrap();
        let file = config_dir.path().join("settings.toml");
        configure(&Config::new(settings, Some(file)));

        let parse = |text: &str| Location::parse_url(text).map(|l| l.to_string());
        assert_eq!(parse("WFX://my net").unwrap(), "wfx://My Net/");
        assert_eq!(parse("wfx://My Net/a/../b c/").unwrap(), "wfx://My Net/b c");
        assert_eq!(parse("wfx://").unwrap(), "wfx://");
        assert!(parse("wfx://other/x").unwrap_err().contains("other"));

        let list = Location::plugin_list();
        assert!(list.parent().is_none() && list.plugin().is_none());
        let sub = list.child(OsStr::new("Two")).child(OsStr::new("a"));
        assert_eq!(sub.to_string(), "wfx://Two/a");
        let (root, name) = sub.parent().unwrap();
        assert_eq!(
            (root.to_string().as_str(), name.to_str()),
            ("wfx://Two/", Some("a"))
        );
        assert_eq!(root.parent().unwrap(), (list.clone(), "Two".into()));
        let labels: Vec<_> = sub.segments().into_iter().map(|(t, _)| t).collect();
        assert_eq!(labels, ["wfx://", "Two", "a"]);
        assert_eq!(
            Location::parse("../b", &sub).unwrap().to_string(),
            "wfx://Two/b"
        );
        let local = if cfg!(windows) { "C:\\" } else { "/" };
        assert_eq!(
            Location::parse(local, &sub),
            Some(Location::Local(local.into()))
        );
        assert!(sub.same_source(&root) && !sub.same_source(&list));

        let source = list.open_source().unwrap();
        let mut batches = source.list(list.source_path(), 10).unwrap();
        let names: Vec<_> = batches.next().unwrap().unwrap();
        let names: Vec<_> = names.iter().map(|e| e.name.to_str().unwrap()).collect();
        assert_eq!(names, ["My Net", "my net", "Two"]);

        // Nothing is started for planning.
        let files = dc_config::FileOperations::default();
        let names = ["x".into()];
        let local = Location::Local("/tmp".into());
        let zip = Location::archive_root("/d/a.zip".into());
        let net = Location::plugin_root("My Net".into());
        let plan = |transfer, from: &Location, to: &Location| {
            plan_transfer(transfer, from, &names, &Target::Into(to.clone()), &files).is_ok()
        };
        for transfer in [Transfer::Copy, Transfer::Move] {
            assert!(plan(transfer, &root, &local) && plan(transfer, &local, &root));
            assert!(plan(transfer, &sub, &root));
            assert!(!plan(transfer, &list, &local) && !plan(transfer, &local, &list));
            assert!(!plan(transfer, &list, &zip) && !plan(transfer, &zip, &list));
        }
        for (a, b) in [(&root, &zip), (&zip, &root), (&root, &net)] {
            assert!(plan(Transfer::Copy, a, b) && !plan(Transfer::Move, a, b));
        }
        assert!(plan_delete(&sub, &names, true, &files).is_ok());
        assert!(plan_delete(&list, &names, true, &files).is_err());
        assert_eq!(plan_mkdir(&sub, "n/m").unwrap().1, "n");
        assert!(plan_mkdir(&list, "n").is_err());
        // Not `any_running`: it counts the work of other tests too.
        assert!(running().is_empty());
    }
}
