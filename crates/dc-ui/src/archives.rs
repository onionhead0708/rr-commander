// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Which files are archives and who reads them: our own readers, a
//! configured WCX plugin, or an external archiver of `multiarc.ini` for the
//! rest (ADR-000068, ADR-000109; upstream `GetArchiveFileSource`,
//! `doublecmd/src/filesources/uarchivefilesourceutil.pas`).

use std::{
    collections::HashMap,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, RwLock},
};

use dc_config::Plugins;
use dc_core::{Control, FileSource, OpContext, OpError, OpOutcome, Operation, SourceError};
use dc_plugins::{
    PackerCaps, PluginPrompts, WcxBackend, WcxExtractOperation, WcxFileSource, WcxPlugin,
    WcxTestOperation,
};
use dc_vfs_archive::{
    ArchiveAccess, ArchiveBackend, ArchiveFileSource, ExtractOperation, ExtractOptions, Format,
    TestArchiveOperation,
    multiarc::{
        MultiArcAddon, MultiArcBackend, MultiArcExtractOperation, MultiArcFileSource, MultiArcList,
        MultiArcTestOperation, PasswordPrompt,
    },
};

use crate::config::Config;
use crate::i18n::{tr, trf};

/// The configured plugins, for the threads that open archives.
#[derive(Default)]
struct Registry {
    plugins: Plugins,
    /// Where plugins keep their settings.
    config_dir: PathBuf,
    /// The external archivers, with `%COMMANDER_PATH%`-style variables in
    /// their programs replaced.
    multiarc: Arc<MultiArcList>,
    /// And as stored, for Options.
    multiarc_stored: MultiArcList,
}

static REGISTRY: RwLock<Option<Registry>> = RwLock::new(None);
static PROMPTS: OnceLock<Arc<dyn PluginPrompts>> = OnceLock::new();

/// Takes the plugins of `config` from now on.
pub fn configure(config: &Config) {
    let mut plugins = config.settings.plugins.clone();
    config.with_path_vars(|vars| {
        for plugin in &mut plugins.archives {
            plugin.path = dc_config::hotlist::expand_path(&plugin.path, vars);
        }
    });
    let multiarc_stored = load_multiarc(config);
    let multiarc = Arc::new(expanded(&multiarc_stored, config));
    *REGISTRY.write().unwrap_or_else(|e| e.into_inner()) = Some(Registry {
        plugins,
        config_dir: config.plugin_dir(),
        multiarc,
        multiarc_stored,
    });
}

/// `list` with `%COMMANDER_PATH%`-style variables in the programs replaced.
fn expanded(list: &MultiArcList, config: &Config) -> MultiArcList {
    let mut list = list.clone();
    config.with_path_vars(|vars| {
        for addon in &mut list.addons {
            addon.archiver = dc_config::hotlist::expand_path(&addon.archiver, vars);
        }
    });
    list
}

/// The external archivers as stored, for Options ▸ Archivers.
pub fn stored_multiarc() -> MultiArcList {
    let registry = REGISTRY.read().unwrap_or_else(|e| e.into_inner());
    registry
        .as_ref()
        .map(|r| r.multiarc_stored.clone())
        .unwrap_or_else(MultiArcList::defaults)
}

/// Saves `list` as our `multiarc.ini` and uses it from now on.
pub fn save_multiarc(config: &Config, list: MultiArcList) -> io::Result<()> {
    let saved = match multiarc_file(config) {
        Some(path) => list.save(&path),
        None => Ok(()),
    };
    let multiarc = expanded(&list, config);
    if let Some(registry) = REGISTRY.write().unwrap_or_else(|e| e.into_inner()).as_mut() {
        registry.multiarc = Arc::new(multiarc);
        registry.multiarc_stored = list;
    }
    saved
}

/// Our `multiarc.ini`, beside the settings file.
pub fn multiarc_file(config: &Config) -> Option<PathBuf> {
    Some(config.path.as_deref()?.parent()?.join("multiarc.ini"))
}

/// The external archivers as stored. Without a file of our own, Double
/// Commander's is taken over once, else the shipped defaults; either way
/// a list never set up before gets upstream's first-start step (addons
/// whose program is found are switched on) and is saved.
pub fn load_multiarc(config: &Config) -> MultiArcList {
    // Without a settings file (tests) nothing is read or written.
    let Some(ours) = multiarc_file(config) else {
        return MultiArcList::defaults();
    };
    let ours = Some(ours);
    if let Some(path) = &ours
        && path.exists()
    {
        match MultiArcList::load(path) {
            Ok(list) => return list,
            Err(err) => {
                tracing::warn!("{}: {err}", path.display());
                return MultiArcList::defaults();
            }
        }
    }
    let theirs = dc_config::doublecmd_config_dir()
        .map(|dir| dir.join("multiarc.ini"))
        .filter(|path| path.is_file());
    let mut list = match theirs.as_deref().map(MultiArcList::load) {
        Some(Ok(list)) => {
            tracing::info!("external archivers taken over from Double Commander");
            list
        }
        Some(Err(err)) => {
            tracing::warn!("Double Commander's multiarc.ini: {err}");
            MultiArcList::defaults()
        }
        None => MultiArcList::defaults(),
    };
    if list.first_time {
        list.auto_configure();
    }
    if let Some(path) = &ours
        && let Err(err) = list.save(path)
    {
        tracing::warn!("{}: {err}", path.display());
    }
    list
}

/// `f` of the enabled external archiver for files called `name`, without
/// copying it: the panels ask for every row.
fn with_multiarc<R>(name: &OsStr, f: impl FnOnce(&MultiArcAddon) -> R) -> Option<R> {
    let registry = REGISTRY.read().unwrap_or_else(|e| e.into_inner());
    registry.as_ref()?.multiarc.find_by_name(name, true).map(f)
}

/// The enabled external archiver for files called `name`.
fn multiarc_for(name: &OsStr) -> Option<MultiArcAddon> {
    with_multiarc(name, Clone::clone)
}

/// The enabled external archiver that knows `archive` by its signature,
/// else by its name. Reads the file's header: not for the UI thread.
fn multiarc_of(archive: &Path) -> io::Result<Option<MultiArcAddon>> {
    // Not under the lock: the file may be on a disk that does not answer.
    let list = {
        let registry = REGISTRY.read().unwrap_or_else(|e| e.into_inner());
        registry.as_ref().map(|registry| registry.multiarc.clone())
    };
    match list {
        Some(list) => Ok(list.find_by_signature(archive)?.cloned()),
        None => Ok(None),
    }
}

/// Who answers the questions of all plugins; the first call counts.
pub fn set_prompts(prompts: Arc<dyn PluginPrompts>) {
    let _ = PROMPTS.set(prompts);
}

pub(crate) fn prompts() -> Arc<dyn PluginPrompts> {
    PROMPTS
        .get()
        .cloned()
        .unwrap_or_else(|| Arc::new(dc_plugins::NoPrompts))
}

/// Passwords of archives read by external archivers that worked, for this
/// run only (upstream keeps them in the file source); the user is asked
/// through the plugin question dialog.
#[derive(Default)]
struct ArchivePasswords(Mutex<HashMap<PathBuf, String>>);

impl std::fmt::Debug for ArchivePasswords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ArchivePasswords")
    }
}

impl PasswordPrompt for ArchivePasswords {
    fn known(&self, archive: &Path) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(archive)
            .cloned()
    }

    fn ask(&self, addon: &MultiArcAddon, archive: &Path, control: &Control) -> Option<String> {
        let name = archive.file_name().unwrap_or_default().to_string_lossy();
        prompts().input(
            dc_plugins::prompts::InputPrompt {
                plugin: addon.name.clone(),
                caption: tr("Password").into(),
                prompt: trf!("Password for {name}:", name),
                masked: true,
                value: String::new(),
            },
            control,
        )
    }

    fn remember(&self, archive: &Path, password: Option<&str>) {
        let mut known = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match password {
            Some(password) => known.insert(archive.to_owned(), password.to_owned()),
            None => known.remove(archive),
        };
    }
}

fn passwords() -> Arc<dyn PasswordPrompt> {
    static PASSWORDS: OnceLock<Arc<ArchivePasswords>> = OnceLock::new();
    PASSWORDS.get_or_init(Default::default).clone()
}

/// An external archiver's backend that asks for passwords.
fn multiarc_backend(addon: MultiArcAddon) -> MultiArcBackend {
    MultiArcBackend::new(addon).with_password_prompt(Some(passwords()))
}

/// The plugin for files called `name`, with its capabilities as configured.
fn configured(name: &OsStr) -> Option<(WcxPlugin, PackerCaps)> {
    let registry = REGISTRY.read().unwrap_or_else(|e| e.into_inner());
    let registry = registry.as_ref()?;
    let plugin = registry.plugins.archive_for(name)?;
    Some((
        WcxPlugin::new(PathBuf::from(&plugin.path), registry.config_dir.clone()),
        PackerCaps::from_bits_retain(plugin.flags),
    ))
}

/// Whether a file called `name` is an archive, going by the name alone.
pub fn is_archive(name: &OsStr) -> bool {
    Format::from_name(name).is_some()
        || configured(name).is_some()
        || with_multiarc(name, |_| ()).is_some()
}

/// Whether Enter goes into a file called `name`. Not into documents that are
/// zips inside (`x.xlsx`, ADR-000129), and a plugin can ask for its archives
/// to be treated as plain files (`PK_CAPS_HIDE`): those only
/// `cm_OpenArchive` opens.
pub fn opens_on_enter(name: &OsStr) -> bool {
    if Format::is_document(name) {
        return false;
    }
    Format::from_name(name).is_some()
        || match configured(name) {
            Some((_, caps)) => !caps.contains(PackerCaps::HIDE),
            None => with_multiarc(name, MultiArcAddon::opens_on_enter).unwrap_or(false),
        }
}

/// Whether archives called `name` are left to a plugin that cannot do `what`,
/// going by the settings. The plugin itself is only asked when the operation
/// runs.
pub fn plugin_cannot(name: &OsStr, what: PackerCaps) -> bool {
    if Format::from_name(name).is_some() {
        return false;
    }
    match configured(name) {
        Some((_, caps)) => !caps.contains(what),
        None => with_multiarc(name, |addon| !addon_can(addon, what)).unwrap_or(false),
    }
}

/// Whether an external archiver has the command for `what`, as
/// upstream's `GetOperationsTypes`.
fn addon_can(addon: &MultiArcAddon, what: PackerCaps) -> bool {
    let has = |command: &str| !command.trim().is_empty();
    (!what.intersects(PackerCaps::NEW | PackerCaps::MODIFY | PackerCaps::MULTIPLE)
        || has(&addon.add))
        && (!what.contains(PackerCaps::DELETE) || has(&addon.delete))
}

/// Whether new archives called `name` can be made, going by the settings.
pub fn can_create(name: &OsStr) -> bool {
    Format::from_name(name).is_some_and(Format::is_writable)
        || match configured(name) {
            Some((_, caps)) => caps.contains(PackerCaps::NEW),
            None => with_multiarc(name, |addon| addon_can(addon, PackerCaps::NEW)).unwrap_or(false),
        }
}

/// Plugins may want to write their settings.
fn make_config_dir() {
    let registry = REGISTRY.read().unwrap_or_else(|e| e.into_inner());
    if let Some(registry) = registry.as_ref()
        && let Err(err) = std::fs::create_dir_all(&registry.config_dir)
    {
        tracing::warn!("plugin settings directory: {err}");
    }
}

/// The plugin, else the external archiver, for files called `name`, to
/// read and change them.
fn plugin_backend(name: &OsStr) -> Option<Arc<dyn ArchiveBackend>> {
    let Some((plugin, caps)) = configured(name) else {
        return multiarc_for(name)
            .map(|addon| Arc::new(multiarc_backend(addon)) as Arc<dyn ArchiveBackend>);
    };
    make_config_dir();
    Some(Arc::new(
        WcxBackend::new(plugin)
            .with_prompts(prompts())
            .with_single_file(!caps.contains(PackerCaps::MULTIPLE)),
    ))
}

/// What reads and what changes `archive`, which need not exist yet. We do it
/// ourselves where we can; formats we only read (7z) are changed by a plugin,
/// if there is one. Reads the file's header: not for the UI thread.
pub fn access(archive: &Path) -> Result<ArchiveAccess, OpError> {
    let name = archive.file_name().unwrap_or_default();
    let reader = if archive.try_exists().unwrap_or(true) {
        Reader::of(archive)?
    } else {
        match (Format::from_name(name), configured(name)) {
            (Some(format), _) => Reader::Own(format),
            (None, Some((plugin, _))) => Reader::Plugin(plugin),
            (None, None) => Reader::MultiArc(Box::new(multiarc_for(name).ok_or_else(|| {
                OpError::Invalid(format!("{}: unknown archive type", archive.display()))
            })?)),
        }
    };
    let plugin = || plugin_backend(name);
    let (reader, writer): (Arc<dyn ArchiveBackend>, Arc<dyn ArchiveBackend>) = match reader {
        Reader::Own(format) if format.is_writable() => (Arc::new(format), Arc::new(format)),
        Reader::Own(format) => (
            Arc::new(format),
            plugin().unwrap_or_else(|| Arc::new(format)),
        ),
        Reader::Plugin(_) => {
            let plugin = plugin().ok_or_else(|| {
                OpError::Invalid(format!("{}: the plugin is gone", archive.display()))
            })?;
            (plugin.clone(), plugin)
        }
        Reader::MultiArc(addon) => {
            let backend: Arc<dyn ArchiveBackend> = Arc::new(multiarc_backend(*addon));
            (backend.clone(), backend)
        }
    };
    Ok(ArchiveAccess::new(archive.to_owned(), reader, writer))
}

/// Why files called `name` cannot be packed encrypted, going by the
/// settings (upstream enables "Encrypt" for plugins with
/// `PK_CAPS_ENCRYPT` and archivers whose `Add` has `%W`).
pub fn cannot_encrypt(name: &OsStr) -> Option<String> {
    let shown = name.to_string_lossy();
    match configured(name) {
        Some((_, caps)) if caps.contains(PackerCaps::ENCRYPT) => None,
        Some(_) => Some(format!(
            "{shown}: the plugin for this format cannot encrypt"
        )),
        None => match with_multiarc(name, |addon| addon.add.contains("%W")) {
            Some(true) => None,
            Some(false) => Some(format!(
                "{shown}: the archiver for this format takes no password (%W)"
            )),
            None => Some(format!(
                "{shown}: RR Commander's own packer cannot encrypt; use 7z (7-Zip) or a plugin"
            )),
        },
    }
}

/// [`access`] for packing encrypted: a plugin is told to encrypt and asks
/// for the password itself; for an archiver it is asked here, twice
/// (upstream `TfrmPackDlg` with `gRepeatPassword`). Not for the UI thread.
pub fn access_encrypting(archive: &Path, control: &Control) -> Result<ArchiveAccess, OpError> {
    let name = archive.file_name().unwrap_or_default();
    if let Some(reason) = cannot_encrypt(name) {
        return Err(OpError::Invalid(reason));
    }
    let access = access(archive)?;
    let writer: Arc<dyn ArchiveBackend> = match configured(name) {
        Some((plugin, caps)) => {
            make_config_dir();
            Arc::new(
                WcxBackend::new(plugin)
                    .with_prompts(prompts())
                    .with_single_file(!caps.contains(PackerCaps::MULTIPLE))
                    .with_encrypt(true),
            )
        }
        None => {
            let addon = multiarc_for(name)
                .ok_or_else(|| OpError::Invalid(format!("{}: no archiver", archive.display())))?;
            let password = new_password(&addon, archive, control)?;
            Arc::new(multiarc_backend(addon).with_password(Some(password)))
        }
    };
    Ok(ArchiveAccess::new(access.archive, access.reader, writer))
}

/// A new password for `archive`, typed twice the same.
fn new_password(
    addon: &MultiArcAddon,
    archive: &Path,
    control: &Control,
) -> Result<String, OpError> {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let ask = |prompt: String| {
        prompts()
            .input(
                dc_plugins::prompts::InputPrompt {
                    plugin: addon.name.clone(),
                    caption: tr("Encrypt").into(),
                    prompt,
                    masked: true,
                    value: String::new(),
                },
                control,
            )
            .ok_or(OpError::Aborted)
    };
    let mut note = "";
    loop {
        let first = ask(format!("{note}Password for {name}:"))?;
        if first.is_empty() {
            note = tr("The password cannot be empty. ");
            continue;
        }
        if ask(trf!("Password for {name} again:", name))? == first {
            return Ok(first);
        }
        note = tr("The passwords differ. ");
    }
}

/// What reads an archive.
#[derive(Clone, Debug)]
pub enum Reader {
    /// This program.
    Own(Format),
    /// A WCX plugin.
    Plugin(WcxPlugin),
    /// An external archiver of `multiarc.ini`.
    MultiArc(Box<MultiArcAddon>),
}

impl Reader {
    /// What reads `archive`: our own reader if it knows the contents (and
    /// it is not an encrypted 7z), else the plugin for the name, else an
    /// external archiver by signature or name, else our reader for the
    /// name. Reads the file's header: not for
    /// the UI thread.
    pub fn find(archive: &Path) -> io::Result<Option<Self>> {
        let name = archive.file_name().unwrap_or_default();
        if let Some(format) = Format::detect(archive)? {
            // Our 7z reader knows no passwords: the plugin or archiver for
            // the name, if any, reads encrypted ones.
            let other =
                || configured(name).is_some() || multiarc_of(archive).ok().flatten().is_some();
            if !(format.is_encrypted(archive) && other()) {
                return Ok(Some(Self::Own(format)));
            }
        }
        if let Some((plugin, _)) = configured(name) {
            make_config_dir();
            return Ok(Some(Self::Plugin(plugin)));
        }
        if let Some(addon) = multiarc_of(archive)? {
            return Ok(Some(Self::MultiArc(Box::new(addon))));
        }
        Ok(Format::from_name(name).map(Self::Own))
    }

    /// [`Self::find`] for an operation.
    pub fn of(archive: &Path) -> Result<Self, OpError> {
        match Self::find(archive) {
            Ok(Some(reader)) => Ok(reader),
            Ok(None) => Err(OpError::Invalid(format!(
                "{}: not an archive",
                archive.display()
            ))),
            Err(source) => Err(OpError::Io {
                path: archive.to_owned(),
                source,
            }),
        }
    }
}

/// `archive` as a file source. Blocking.
pub fn open(archive: &Path) -> Result<Arc<dyn FileSource>, SourceError> {
    let reader = Reader::find(archive).map_err(|source| SourceError::Io {
        path: archive.to_owned(),
        source,
    })?;
    Ok(match reader {
        Some(Reader::Plugin(plugin)) => {
            Arc::new(WcxFileSource::open(plugin, archive)?.with_prompts(prompts()))
        }
        Some(Reader::MultiArc(addon)) => {
            Arc::new(MultiArcFileSource::open(*addon, archive)?.with_password_prompt(passwords()))
        }
        _ => Arc::new(ArchiveFileSource::open(archive)?),
    })
}

/// Writes one entry at `dest`, for file promises.
pub fn extract_entry(
    archive: &Path,
    path: &str,
    dest: &Path,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()> {
    match Reader::find(archive)? {
        Some(Reader::Own(format)) => {
            dc_vfs_archive::extract_entry(archive, format, path, dest, cancelled)
        }
        Some(Reader::Plugin(plugin)) => {
            dc_plugins::extract_entry(&plugin, archive, path, dest, cancelled)
        }
        Some(Reader::MultiArc(addon)) => {
            let password = passwords().known(archive);
            dc_vfs_archive::multiarc::extract_entry(
                &addon,
                archive,
                path,
                dest,
                password.as_deref(),
                cancelled,
            )
        }
        None => Err(io::Error::other("not an archive")),
    }
}

/// Extracts from an archive with whatever reads it, found when it runs.
pub struct Extract {
    /// The archive file.
    pub archive: PathBuf,
    /// The directory in it the items are relative to.
    pub base: String,
    /// Paths in the archive; none means everything below `base`.
    pub items: Vec<String>,
    /// Where to.
    pub dest: PathBuf,
    /// What to do about existing files.
    pub options: ExtractOptions,
}

impl Operation for Extract {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let (archive, items, dest) = (self.archive.clone(), self.items.clone(), self.dest.clone());
        match Reader::of(&archive)? {
            Reader::Own(format) => ExtractOperation::new(
                archive,
                format,
                &self.base,
                items,
                dest,
                self.options.clone(),
            )
            .run(ctx),
            Reader::Plugin(plugin) => WcxExtractOperation::new(
                plugin,
                archive,
                &self.base,
                items,
                dest,
                self.options.clone(),
            )
            .with_prompts(prompts())
            .run(ctx),
            Reader::MultiArc(addon) => MultiArcExtractOperation::new(
                *addon,
                archive,
                &self.base,
                items,
                dest,
                self.options.clone(),
            )
            .with_password_prompt(Some(passwords()))
            .run(ctx),
        }
    }
}

/// Tests archives one after the other, each with whatever reads it.
pub struct Test(pub Vec<PathBuf>);

impl Operation for Test {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let mut own = Vec::new();
        let mut others: Vec<(WcxPlugin, Vec<PathBuf>)> = Vec::new();
        let mut external: Vec<(MultiArcAddon, Vec<PathBuf>)> = Vec::new();
        for archive in &self.0 {
            match Reader::of(archive)? {
                Reader::Own(_) => own.push(archive.clone()),
                Reader::Plugin(plugin) => match others.iter_mut().find(|(p, _)| *p == plugin) {
                    Some((_, archives)) => archives.push(archive.clone()),
                    None => others.push((plugin, vec![archive.clone()])),
                },
                Reader::MultiArc(addon) => match external.iter_mut().find(|(a, _)| *a == *addon) {
                    Some((_, archives)) => archives.push(archive.clone()),
                    None => external.push((*addon, vec![archive.clone()])),
                },
            }
        }
        let mut complete = true;
        if !own.is_empty() {
            complete &= TestArchiveOperation::new(own).run(ctx)?.complete;
        }
        for (plugin, archives) in others {
            complete &= WcxTestOperation::new(plugin, archives)
                .with_prompts(prompts())
                .run(ctx)?
                .complete;
        }
        for (addon, archives) in external {
            complete &= MultiArcTestOperation::new(addon, archives)
                .with_password_prompt(Some(passwords()))
                .run(ctx)?
                .complete;
        }
        Ok(OpOutcome { complete })
    }
}

/// Find Files in archives (upstream `FindInArchive`,
/// `doublecmd/src/ufindthread.pas`): each archive goes to what reads it —
/// our own reader, its WCX plugin ([`dc_plugins::WcxArchiveSearch`]) or its
/// external archiver (which upstream leaves out). Nobody is asked anything
/// (a question in the main window would hide behind Find Files on GNOME):
/// passwords given before in this run are used, other encrypted archives
/// count as unreadable.
#[derive(Debug)]
pub struct Search {
    wcx: dc_plugins::WcxArchiveSearch,
}

impl Search {
    pub fn new() -> Self {
        let resolve = |archive: &Path| -> Vec<(WcxPlugin, PackerCaps)> {
            let Some(extension) = archive.extension().and_then(OsStr::to_str) else {
                return Vec::new();
            };
            let registry = REGISTRY.read().unwrap_or_else(|e| e.into_inner());
            let Some(registry) = registry.as_ref() else {
                return Vec::new();
            };
            registry
                .plugins
                .archives
                .iter()
                .filter(|p| p.enabled && p.extension.eq_ignore_ascii_case(extension))
                .map(|p| {
                    (
                        WcxPlugin::new(PathBuf::from(&p.path), registry.config_dir.clone()),
                        PackerCaps::from_bits_retain(p.flags),
                    )
                })
                .collect()
        };
        make_config_dir();
        Self {
            wcx: dc_plugins::WcxArchiveSearch::new(Arc::new(resolve)),
        }
    }
}

impl Default for Search {
    fn default() -> Self {
        Self::new()
    }
}

impl dc_vfs_local::search::ArchiveReader for Search {
    fn is_archive(&self, path: &Path) -> bool {
        path.file_name().is_some_and(is_archive)
    }

    fn for_each(
        &self,
        archive: &Path,
        with_data: bool,
        f: &mut dc_vfs_local::search::EntryVisitor<'_>,
    ) -> io::Result<()> {
        self.for_each_with(archive, with_data, &Control::new(), f)
    }

    fn for_each_with(
        &self,
        archive: &Path,
        with_data: bool,
        control: &Control,
        f: &mut dc_vfs_local::search::EntryVisitor<'_>,
    ) -> io::Result<()> {
        match Reader::find(archive)? {
            Some(Reader::Own(format)) => {
                dc_vfs_archive::read::for_each(archive, format, !with_data, &mut |item, data| {
                    f(&item.path, &item.entry, data)
                })
            }
            Some(Reader::Plugin(_)) => self.wcx.for_each_with(archive, with_data, control, f),
            Some(Reader::MultiArc(addon)) => multiarc_each(*addon, archive, with_data, control, f),
            None => Ok(()),
        }
    }
}

/// The entries of an archive of an external archiver; with `with_data`, a
/// file is extracted (into a private temporary directory, removed after)
/// only when the search reads it.
fn multiarc_each(
    addon: MultiArcAddon,
    archive: &Path,
    with_data: bool,
    control: &Control,
    f: &mut dc_vfs_local::search::EntryVisitor<'_>,
) -> io::Result<()> {
    let source = MultiArcFileSource::open(addon.clone(), archive)
        .map_err(io::Error::other)?
        .with_password(passwords().known(archive));
    let index = source.index_with(control).map_err(io::Error::other)?;
    let temp = tempfile::Builder::new()
        .prefix("dc-multiarc-search-")
        .tempdir()?;
    for (n, item) in index.items().iter().enumerate() {
        if control.is_cancelled() {
            break;
        }
        let go_on = if with_data && item.entry.kind == dc_core::entry::EntryKind::File {
            let mut data = LazyEntry {
                addon: &addon,
                archive,
                path: &item.path,
                dest: temp.path().join(n.to_string()),
                control,
                file: None,
            };
            let go_on = f(&item.path, &item.entry, Some(&mut data));
            drop(data.file.take());
            let _ = std::fs::remove_file(&data.dest);
            go_on?
        } else {
            f(&item.path, &item.entry, None)?
        };
        if !go_on {
            break;
        }
    }
    Ok(())
}

/// An archive entry's data, extracted on the first read.
struct LazyEntry<'a> {
    addon: &'a MultiArcAddon,
    archive: &'a Path,
    path: &'a str,
    dest: PathBuf,
    control: &'a Control,
    file: Option<std::fs::File>,
}

impl io::Read for LazyEntry<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.file.is_none() {
            let password = passwords().known(self.archive);
            dc_vfs_archive::multiarc::extract_entry(
                self.addon,
                self.archive,
                self.path,
                &self.dest,
                password.as_deref(),
                &|| self.control.is_cancelled(),
            )
            // `Read` users retry `Interrupted` for ever.
            .map_err(|err| io::Error::other(err.to_string()))?;
            // Never through a link the archive made.
            if !std::fs::symlink_metadata(&self.dest)?.is_file() {
                return Err(io::Error::other("not a file"));
            }
            self.file = Some(std::fs::File::open(&self.dest)?);
        }
        self.file.as_mut().map_or(Ok(0), |file| file.read(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        location::Location,
        ops::{Target, Transfer, plan_delete, plan_pack, plan_transfer},
    };

    /// One test: the plugins are shared by the whole program.
    #[test]
    fn names_handled_by_plugins() {
        let plugin = |extension: &str, flags| dc_config::ArchivePlugin {
            enabled: true,
            extension: extension.into(),
            path: "%COMMANDER_PATH%/x.wcx".into(),
            flags,
        };
        let mut settings = dc_config::Settings::default();
        settings.plugins.archives = vec![
            plugin("plugged", 4),
            plugin("hidden", 4 | PackerCaps::HIDE.bits()),
            plugin("zip", 4),
            // New, modify, several files, delete.
            plugin("full", 15),
            plugin("single", 1),
            plugin("secure", 15 | PackerCaps::ENCRYPT.bits()),
        ];
        let files = settings.file_operations.clone();
        configure(&Config::new(settings, None));
        let name = OsStr::new;
        assert!(is_archive(name("a.Plugged")) && opens_on_enter(name("a.plugged")));
        assert!(is_archive(name("a.hidden")) && !opens_on_enter(name("a.hidden")));
        assert!(!is_archive(name("a.other")));
        // Documents open with their application, but are still archives.
        for document in ["a.xlsx", "a.DOCX", "a.ods", "a.epub"] {
            assert!(is_archive(name(document)) && !opens_on_enter(name(document)));
        }
        assert!(opens_on_enter(name("a.zip")) && opens_on_enter(name("a.jar")));
        assert!(plugin_cannot(name("a.plugged"), PackerCaps::DELETE));
        assert!(!plugin_cannot(name("a.full"), PackerCaps::DELETE));
        // Our own code comes first.
        assert!(!plugin_cannot(name("a.zip"), PackerCaps::DELETE));
        assert!(can_create(name("a.zip")) && can_create(name("a.single")));
        assert!(!can_create(name("a.plugged")));

        let plugged = Location::archive_root("/d/a.plugged".into());
        let local = Location::Local("/tmp".into());
        let names = ["x".into()];
        let plan = |transfer, from: &Location, to: &Location| {
            plan_transfer(transfer, from, &names, &Target::Into(to.clone()), &files).is_ok()
        };
        assert!(plan(Transfer::Copy, &plugged, &local));
        let zip = Location::archive_root("/d/b.zip".into());
        assert!(plan(Transfer::Copy, &plugged, &zip));
        assert!(!plan(Transfer::Move, &plugged, &local));
        assert!(!plan(Transfer::Copy, &local, &plugged));
        assert!(plan_delete(&plugged, &names, false, &files).is_err());
        let full = Location::archive_root("/d/a.full".into());
        assert!(!plan(Transfer::Move, &full, &plugged));
        assert!(plan(Transfer::Move, &full, &zip) && plan(Transfer::Move, &zip, &full));
        assert!(plan(Transfer::Move, &local, &full) && plan(Transfer::Move, &full, &local));
        assert!(plan_delete(&full, &names, false, &files).is_ok());
        let pack = |archive: &str| {
            plan_pack(Path::new("/tmp"), &names, Path::new(archive), false, &files).is_ok()
        };
        assert!(pack("/d/n.full") && pack("/d/n.single"));
        assert!(!pack("/d/n.plugged") && !pack("/d/n.other"));
        assert_eq!(
            crate::ops::archive_ext(Path::new("/d/n.full")).as_deref(),
            Some("full")
        );

        // A 7z archive, which we only read, under a name of the plugin.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.full");
        std::fs::write(&path, b"7z\xbc\xaf\x27\x1c\0\0").unwrap();
        let found = access(&path).unwrap();
        let (asker, _questions) = dc_core::ask::ChannelAsker::new();
        let mut ctx = OpContext::new(dc_core::Control::new(), Box::new(asker), None);
        let change = dc_vfs_archive::backend::Change::Delete;
        let error = |backend: &Arc<dyn ArchiveBackend>, ctx: &mut OpContext| {
            backend.check(ctx, &path, change).unwrap_err().to_string()
        };
        assert!(error(&found.reader, &mut ctx).contains("7z archives cannot"));
        assert!(!error(&found.writer, &mut ctx).contains("7z archives cannot"));
        assert!(access(&dir.path().join("new.other")).is_err());

        // External archivers: after our formats and the plugins.
        let addon = |name: &str, extension: &str, add: &str, hide: bool| MultiArcAddon {
            name: name.into(),
            extension: extension.into(),
            list: "%P l %AQ".into(),
            add: add.into(),
            enabled: true,
            flags: dc_vfs_archive::multiarc::MultiArcFlags {
                hide,
                ..Default::default()
            },
            ..Default::default()
        };
        let list = MultiArcList {
            addons: vec![
                addon("R", "ext,zip,plugged", "", false),
                addon("W", "wext", "%P a %AQ @%LQU", false),
                addon("H", "hext", "", true),
                addon("P", "pext", "%P a {-p%W} %AQ @%LQU", false),
                MultiArcAddon {
                    enabled: false,
                    ..addon("Off", "off", "", false)
                },
            ],
            first_time: false,
        };
        let config = Config::new(dc_config::Settings::default(), None);
        save_multiarc(&config, list.clone()).unwrap();
        assert_eq!(stored_multiarc(), list);
        assert!(is_archive(name("a.EXT")) && opens_on_enter(name("a.ext")));
        assert!(is_archive(name("a.hext")) && !opens_on_enter(name("a.hext")));
        assert!(!is_archive(name("a.off")));
        assert!(plugin_cannot(name("a.ext"), PackerCaps::DELETE));
        assert!(!can_create(name("a.ext")) && can_create(name("a.wext")));
        assert!(!plugin_cannot(name("a.wext"), PackerCaps::MODIFY));
        // Our own zip reader and the plugin come first.
        assert!(!plugin_cannot(name("a.zip"), PackerCaps::DELETE));
        assert!(!can_create(name("a.plugged")));
        let path = dir.path().join("x.ext");
        std::fs::write(&path, b"text").unwrap();
        assert!(matches!(Reader::find(&path), Ok(Some(Reader::MultiArc(a))) if a.name == "R"));
        // A new archive is made by the archiver that can.
        assert!(access(&dir.path().join("new.wext")).is_ok());

        // Encrypting: plugins that can, archivers with %W; not our own.
        assert_eq!(cannot_encrypt(name("a.secure")), None);
        assert_eq!(cannot_encrypt(name("a.pext")), None);
        for other in ["a.full", "a.wext", "a.zip", "a.other"] {
            assert!(cannot_encrypt(name(other)).is_some(), "{other}");
        }
        assert!(
            crate::ops::plan_pack_with(
                Path::new("/tmp"),
                &names,
                Path::new("/d/n.wext"),
                false,
                true,
                &files
            )
            .is_err()
        );
        assert!(
            crate::ops::plan_pack_with(
                Path::new("/tmp"),
                &names,
                Path::new("/d/n.pext"),
                false,
                true,
                &files
            )
            .is_ok()
        );
    }

    #[test]
    fn contents_decide_before_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("really-a-zip.dat");
        std::fs::write(&path, b"PK\x05\x06").unwrap();
        assert!(matches!(
            Reader::find(&path),
            Ok(Some(Reader::Own(Format::Zip)))
        ));
        std::fs::write(&path, b"text").unwrap();
        assert!(matches!(Reader::find(&path), Ok(None)));
    }
}
