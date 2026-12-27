// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Synchronize directories (upstream `cm_SyncDirs`:
//! `doublecmd/src/usyncdirsmodel.pas`, `usyncdirsservice.pas`,
//! `fsyncdirsdlg.pas`): compare two trees, decide per file what to do,
//! and turn the decisions into steps for the operation queue.
//!
//! The trees are read through [`FileSource`], so archives work as well as
//! local folders. Reading file contents is the caller's business
//! ([`Tree::check_content`] takes the comparison as a closure).

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::SystemTime,
};

use crate::{Control, FileEntry, FileSource, MaskList, SourceError, compare::file_time_compare};

/// Left or right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// The left folder.
    Left,
    /// The right folder.
    Right,
}

impl Side {
    /// The other side.
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// What the comparison found, or what will be done (upstream
/// `TSyncRecState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    /// Same date and size; contents not compared yet (`?`).
    Unknown,
    /// The same (`=`).
    Equal,
    /// Different, no side is newer (`!=`).
    NotEqual,
    /// Copy right → left (`<`).
    CopyToLeft,
    /// Copy left → right (`>`).
    CopyToRight,
    /// Delete on the left.
    DeleteLeft,
    /// Delete on the right.
    DeleteRight,
    /// Delete on both sides.
    DeleteBoth,
    /// Nothing (directories, or an action removed by the user).
    DoNothing,
}

impl State {
    /// Upstream's symbol in the middle column (`SYNC_REC_STATE_SYMBOL`).
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Unknown => "?",
            Self::Equal => "=",
            Self::NotEqual => "!=",
            Self::CopyToLeft => "<-",
            Self::CopyToRight => "->",
            Self::DeleteLeft => "x-",
            Self::DeleteRight => "-x",
            Self::DeleteBoth => "xx",
            Self::DoNothing => "",
        }
    }
}

/// Compare options (upstream `TSyncDirsCompareFlags`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// Compare only the entries selected in the panels (top level).
    pub only_selected: bool,
    /// Directories take part: missing ones are created or deleted.
    pub empty_dirs: bool,
    /// Make the right side like the left: files only on the right are
    /// deleted, different files are copied to the right.
    pub asymmetric: bool,
    /// Go into subdirectories.
    pub subdirs: bool,
    /// Files with the same date and size get their contents compared.
    pub by_content: bool,
    /// Dates do not matter, only sizes.
    pub ignore_date: bool,
    /// With `by_content`: files of different sizes may still be the same
    /// (git changes line ends).
    pub sizes_vary: bool,
    /// Nothing can be changed on the left.
    pub fixed_left: bool,
    /// Nothing can be changed on the right.
    pub fixed_right: bool,
}

impl Flags {
    /// `action` without what would change a fixed side.
    fn permitted(self, action: State) -> State {
        let left = matches!(action, State::CopyToLeft | State::DeleteLeft);
        let right = matches!(action, State::CopyToRight | State::DeleteRight);
        match action {
            State::DeleteBoth => match (self.fixed_left, self.fixed_right) {
                (true, true) => State::DoNothing,
                (true, false) => State::DeleteRight,
                (false, true) => State::DeleteLeft,
                (false, false) => action,
            },
            _ if left && self.fixed_left || right && self.fixed_right => State::DoNothing,
            _ => action,
        }
    }

    /// What an entry only on the right gets (upstream `stateWithoutLeft`).
    fn without_left(self) -> State {
        if self.asymmetric {
            State::DeleteRight
        } else {
            State::CopyToLeft
        }
    }
}

/// What the "Show" buttons let through (upstream `TFilterFlags`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Filter {
    /// `>`.
    pub copy_right: bool,
    /// `<`.
    pub copy_left: bool,
    /// `=`.
    pub equal: bool,
    /// `!=`.
    pub not_equal: bool,
    /// `?`.
    pub unknown: bool,
    /// Files on both sides.
    pub duplicates: bool,
    /// Files on one side.
    pub singles: bool,
}

impl Default for Filter {
    /// Upstream defaults (`gSyncDirsShowFilter*`): all on.
    fn default() -> Self {
        Self {
            copy_right: true,
            copy_left: true,
            equal: true,
            not_equal: true,
            unknown: true,
            duplicates: true,
            singles: true,
        }
    }
}

/// One side's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideFile {
    /// Size in bytes.
    pub size: u64,
    /// Modification time.
    pub modified: Option<SystemTime>,
}

impl SideFile {
    fn new(entry: &FileEntry) -> Self {
        Self {
            size: entry.size,
            modified: entry.modified,
        }
    }
}

/// A file or directory with what each side has (upstream `TSyncRec`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rec {
    /// The name (for a directory: its last part).
    pub name: String,
    /// A directory record.
    pub is_dir: bool,
    /// The left side's file.
    pub left: Option<SideFile>,
    /// The right side's file.
    pub right: Option<SideFile>,
    /// What the comparison found.
    pub state: State,
    /// What Synchronize will do.
    pub action: State,
}

impl Rec {
    fn new(name: String, is_dir: bool) -> Self {
        Self {
            name,
            is_dir,
            left: None,
            right: None,
            state: State::DoNothing,
            action: State::DoNothing,
        }
    }

    /// That side's file.
    pub fn side(&self, side: Side) -> Option<&SideFile> {
        match side {
            Side::Left => self.left.as_ref(),
            Side::Right => self.right.as_ref(),
        }
    }

    fn side_mut(&mut self, side: Side) -> &mut Option<SideFile> {
        match side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        }
    }

    fn both(&self) -> bool {
        self.left.is_some() && self.right.is_some()
    }

    fn one_side(&self) -> bool {
        self.left.is_some() != self.right.is_some()
    }

    /// Upstream `TSyncRec.updateState` (one side only).
    fn update_single(&mut self, flags: Flags) {
        if self.right.is_some() && self.left.is_none() {
            self.state = flags.without_left();
        } else if self.right.is_none() && self.left.is_some() {
            self.state = State::CopyToRight;
        }
        self.action = flags.permitted(self.state);
    }

    /// Upstream `TSyncFileRec.updateState` / `TSyncDirRec.updateState`.
    fn update_state(&mut self, flags: Flags) {
        if self.is_dir {
            self.state = State::DoNothing;
            self.action = State::DoNothing;
            if flags.empty_dirs && self.one_side() {
                self.update_single(flags);
            }
            return;
        }
        let (Some(left), Some(right)) = (&self.left, &self.right) else {
            self.update_single(flags);
            return;
        };
        let mut state = if flags.ignore_date {
            State::Equal
        } else {
            match file_time_compare(left.modified, right.modified) {
                Ordering::Equal => State::Equal,
                Ordering::Greater => State::CopyToRight,
                Ordering::Less => State::CopyToLeft,
            }
        };
        let vary = flags.by_content && flags.sizes_vary;
        if state == State::Equal && left.size != right.size && !vary {
            state = State::NotEqual;
        }
        if state == State::Equal && flags.by_content {
            state = State::Unknown;
        }
        if !matches!(state, State::Unknown | State::Equal) && flags.asymmetric {
            state = State::CopyToRight;
        }
        self.state = state;
        self.action = flags.permitted(state);
    }

    /// Upstream `TSyncRec.getProperAction`: `expect` adjusted to what the
    /// record can do. `Unknown` means "default", `NotEqual` "reverse".
    fn proper_action(&self, expect: State) -> Option<State> {
        Some(match expect {
            State::DoNothing if self.state == State::Equal => State::Equal,
            State::Unknown => self.state,
            State::NotEqual => {
                if self.action == State::CopyToLeft && self.left.is_some() {
                    State::CopyToRight
                } else if self.action == State::CopyToRight && self.right.is_some() {
                    State::CopyToLeft
                } else {
                    self.action
                }
            }
            State::CopyToLeft | State::DeleteRight if self.right.is_none() => State::DoNothing,
            State::CopyToRight | State::DeleteLeft if self.left.is_none() => State::DoNothing,
            State::DeleteBoth if self.right.is_none() => State::DeleteLeft,
            State::DeleteBoth if self.left.is_none() => State::DeleteRight,
            other => other,
        })
    }

    /// Upstream `getNextAction` (Space / a click on the middle column):
    /// cycles through what the record can do; `None` when it has nothing.
    fn next_action(&self, flags: Flags) -> Option<State> {
        if !self.is_dir && self.state == State::Equal {
            return None;
        }
        if self.is_dir && self.state == State::DoNothing {
            return None;
        }
        Some(match self.action {
            State::NotEqual => State::CopyToRight,
            State::CopyToRight if self.right.is_some() => State::CopyToLeft,
            State::CopyToRight => State::DoNothing,
            State::CopyToLeft if self.left.is_some() => State::NotEqual,
            State::CopyToLeft => State::DoNothing,
            State::DeleteRight if !flags.asymmetric => self.state,
            State::DeleteRight => State::DoNothing,
            State::DeleteLeft | State::DeleteBoth => self.state,
            State::DoNothing if self.left.is_some() => State::CopyToRight,
            State::DoNothing => flags.without_left(),
            other => other,
        })
    }
}

/// One directory: its record and its files (upstream
/// `TTwoLevelTreeDirItem`).
#[derive(Clone, Debug)]
pub struct Dir {
    /// Path below the compared folders, `/`-separated, without a trailing
    /// slash; empty for the folders themselves.
    pub path: String,
    /// The directory's own record.
    pub rec: Rec,
    /// Its files.
    pub files: Vec<Rec>,
    /// Entries (files and directories) on each side, after the masks.
    counts: [usize; 2],
}

impl Dir {
    /// No entries on `side`.
    fn is_empty(&self, side: Side) -> bool {
        self.counts[side as usize] == 0
    }
}

/// A row of the shown list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// Index into [`Tree::dirs`].
    pub dir: usize,
    /// Index into that directory's files; `None` for the directory row.
    pub file: Option<usize>,
}

/// Counts for the Synchronize confirmation (upstream
/// `TSyncDirsSyncCount`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncCount {
    /// Files copied right → left.
    pub copy_to_left: usize,
    /// Their bytes.
    pub copy_to_left_size: u64,
    /// Files copied left → right.
    pub copy_to_right: usize,
    /// Their bytes.
    pub copy_to_right_size: u64,
    /// Entries deleted on the left.
    pub delete_left: usize,
    /// Entries deleted on the right.
    pub delete_right: usize,
}

/// Which actions Synchronize carries out (upstream `TSyncDirsSyncFlags`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncFlags {
    /// Copy right → left.
    pub copy_to_left: bool,
    /// Copy left → right.
    pub copy_to_right: bool,
    /// Delete on the left.
    pub delete_left: bool,
    /// Delete on the right.
    pub delete_right: bool,
}

/// One step of a synchronization, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Create directory `path` on `side` (missing parents too).
    MakeDir {
        /// Where.
        side: Side,
        /// Path below the compared folder.
        path: String,
    },
    /// Copy `names` of directory `dir` from the other side to `to`.
    Copy {
        /// The target side.
        to: Side,
        /// Directory below the compared folders.
        dir: String,
        /// The files.
        names: Vec<String>,
    },
    /// Delete `names` of directory `dir` on `side`.
    Delete {
        /// Where.
        side: Side,
        /// Directory below the compared folder.
        dir: String,
        /// The entries.
        names: Vec<String>,
    },
}

/// The sort column (upstream `SortIndex`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortBy {
    /// Name.
    #[default]
    Name,
    /// Left size.
    LeftSize,
    /// Left date.
    LeftDate,
    /// Right date.
    RightDate,
    /// Right size.
    RightSize,
}

/// The compared trees (upstream `TTwoLevelTree`): directories in scan
/// order (each before its subdirectories), files per directory.
#[derive(Clone, Debug, Default)]
pub struct Tree {
    /// The directories, the compared folders first.
    pub dirs: Vec<Dir>,
    /// The options the tree was built with.
    pub flags: Flags,
}

/// What to compare.
pub struct Sides<'a> {
    /// The left folder's source and path.
    pub left: (&'a dyn FileSource, &'a Path),
    /// The right folder's.
    pub right: (&'a dyn FileSource, &'a Path),
}

/// Names selected in the panels, for [`Flags::only_selected`].
#[derive(Clone, Debug, Default)]
pub struct Selected {
    /// On the left.
    pub left: HashSet<String>,
    /// On the right.
    pub right: HashSet<String>,
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// The path of `rel` below `base` (`rel` is `/`-separated).
pub fn full_path(base: &Path, rel: &str) -> PathBuf {
    if rel.is_empty() {
        base.to_path_buf()
    } else {
        base.join(rel)
    }
}

impl Tree {
    /// Compares the folders (upstream `TSyncDirsTreeBuilder.build`). Files
    /// must match `masks`; `progress` gets a percentage while the top
    /// level is worked through. Stops with [`SourceError`] when a folder
    /// cannot be listed, and returns what it has when `control` is
    /// cancelled.
    pub fn scan(
        sides: &Sides,
        flags: Flags,
        masks: &MaskList,
        selected: &Selected,
        control: &Control,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Self, SourceError> {
        let mut tree = Tree {
            dirs: Vec::new(),
            flags,
        };
        let root = Rec {
            left: Some(SideFile {
                size: 0,
                modified: None,
            }),
            right: Some(SideFile {
                size: 0,
                modified: None,
            }),
            ..Rec::new(String::new(), true)
        };
        tree.scan_dir(
            sides,
            String::new(),
            root,
            masks,
            selected,
            control,
            progress,
        )?;
        Ok(tree)
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_dir(
        &mut self,
        sides: &Sides,
        path: String,
        rec: Rec,
        masks: &MaskList,
        selected: &Selected,
        control: &Control,
        progress: &mut dyn FnMut(usize),
    ) -> Result<(), SourceError> {
        if control.is_cancelled() {
            return Ok(());
        }
        let index = self.dirs.len();
        self.dirs.push(Dir {
            path: path.clone(),
            rec,
            files: Vec::new(),
            counts: [0, 0],
        });
        // Subdirectories per side, by name, with their entries.
        let mut subdirs: Vec<(String, [Option<SideFile>; 2])> = Vec::new();
        let mut files: Vec<Rec> = Vec::new();
        let mut file_index: HashMap<String, usize> = HashMap::new();
        for side in [Side::Left, Side::Right] {
            if self.dirs[index].rec.side(side).is_none() {
                continue;
            }
            let (source, base) = match side {
                Side::Left => sides.left,
                Side::Right => sides.right,
            };
            let names = match side {
                Side::Left => &selected.left,
                Side::Right => &selected.right,
            };
            let dir = full_path(base, &path);
            let listing = match source.list_with(&dir, 500, control) {
                // Stopped while waiting for it.
                Err(_) if control.is_cancelled() => return Ok(()),
                listing => listing?,
            };
            for batch in listing {
                let batch = match batch {
                    Ok(batch) => batch,
                    Err(err) => {
                        tracing::warn!("sync dirs: {}: {err}", dir.display());
                        continue;
                    }
                };
                for entry in batch {
                    let name = entry.name.to_string_lossy().into_owned();
                    if self.flags.only_selected && path.is_empty() && !names.contains(&name) {
                        continue;
                    }
                    if entry.is_dir_like() {
                        self.dirs[index].counts[side as usize] += 1;
                        let slot = match subdirs.iter().position(|(n, _)| *n == name) {
                            Some(i) => i,
                            None => {
                                subdirs.push((name, [None, None]));
                                subdirs.len() - 1
                            }
                        };
                        subdirs[slot].1[side as usize] = Some(SideFile::new(&entry));
                    } else if masks.matches(&name) {
                        self.dirs[index].counts[side as usize] += 1;
                        let i = *file_index.entry(name.clone()).or_insert_with(|| {
                            files.push(Rec::new(name, false));
                            files.len() - 1
                        });
                        *files[i].side_mut(side) = Some(SideFile::new(&entry));
                    }
                }
            }
        }
        for file in &mut files {
            if file.both() && !self.flags.ignore_date {
                for (side, (source, base)) in [(Side::Left, sides.left), (Side::Right, sides.right)]
                {
                    let path = full_path(base, &join(&path, &file.name));
                    let exact = match source.exact_time(&path, control) {
                        Err(_) if control.is_cancelled() => return Ok(()),
                        exact => exact?,
                    };
                    if let (Some(exact), Some(on_side)) = (exact, file.side_mut(side)) {
                        on_side.modified = Some(exact);
                    }
                }
            }
            file.update_state(self.flags);
        }
        files.sort_by(|a, b| a.name.cmp(&b.name));
        self.dirs[index].files = files;
        let flags = self.flags;
        self.dirs[index].rec.update_state(flags);
        if !self.flags.subdirs {
            return Ok(());
        }
        // Upstream: left directories first, then those only on the right.
        subdirs.sort_by(|a, b| (a.1[0].is_none(), &a.0).cmp(&(b.1[0].is_none(), &b.0)));
        let total = subdirs.len().max(1);
        for (i, (name, [left, right])) in subdirs.into_iter().enumerate() {
            if path.is_empty() {
                progress(i * 100 / total);
            }
            let rec = Rec {
                left,
                right,
                ..Rec::new(name.clone(), true)
            };
            self.scan_dir(
                sides,
                join(&path, &name),
                rec,
                masks,
                selected,
                control,
                progress,
            )?;
        }
        Ok(())
    }

    /// The record of `row`.
    pub fn rec(&self, row: Row) -> &Rec {
        let dir = &self.dirs[row.dir];
        match row.file {
            Some(file) => &dir.files[file],
            None => &dir.rec,
        }
    }

    fn rec_mut(&mut self, row: Row) -> &mut Rec {
        let dir = &mut self.dirs[row.dir];
        match row.file {
            Some(file) => &mut dir.files[file],
            None => &mut dir.rec,
        }
    }

    /// The path of `row` below the compared folders.
    pub fn path(&self, row: Row) -> String {
        let dir = &self.dirs[row.dir];
        match row.file {
            Some(file) => join(&dir.path, &dir.files[file].name),
            None => dir.path.clone(),
        }
    }

    /// The rows to show (upstream `filterFlatListWithFlags`): directory
    /// rows with the files after them; directories without shown files
    /// and without an action of their own are left out.
    pub fn rows(&self, filter: Filter) -> Vec<Row> {
        let matches = |rec: &Rec| {
            ((rec.one_side() && filter.singles) || (rec.both() && filter.duplicates))
                && ((rec.state == State::CopyToLeft || rec.action == State::CopyToLeft)
                    && filter.copy_left
                    || (rec.state == State::CopyToRight || rec.action == State::CopyToRight)
                        && filter.copy_right
                    || rec.state == State::DeleteLeft && filter.copy_right
                    || rec.state == State::DeleteRight && filter.copy_left
                    || rec.state == State::Equal && filter.equal
                    || rec.state == State::NotEqual && filter.not_equal
                    || rec.state == State::Unknown && filter.unknown)
        };
        let mut rows = Vec::new();
        for (d, dir) in self.dirs.iter().enumerate() {
            if !dir.path.is_empty() && (dir.rec.state == State::DoNothing || matches(&dir.rec)) {
                rows.push(Row { dir: d, file: None });
            }
            for (f, file) in dir.files.iter().enumerate() {
                if matches(file) {
                    rows.push(Row {
                        dir: d,
                        file: Some(f),
                    });
                }
            }
        }
        // Upstream `clearInvisibleDirs`.
        let mut i = rows.len();
        while i > 0 {
            i -= 1;
            let row = rows[i];
            if row.file.is_some() || self.rec(row).state != State::DoNothing {
                continue;
            }
            if rows.get(i + 1).is_some_and(|next| next.file.is_some()) {
                continue;
            }
            rows.remove(i);
        }
        rows
    }

    /// Upstream `setNewAction` on the shown `rows` at `indexes`: `action`
    /// is `CopyToLeft`/`CopyToRight`/`Delete*`/`DoNothing`, or `Unknown`
    /// for the default direction and `NotEqual` to reverse. With
    /// [`Flags::empty_dirs`], copying a file also copies its new parent
    /// directories and deleting a directory deletes what is in it.
    pub fn set_action(&mut self, rows: &[Row], indexes: &[usize], action: State) {
        self.apply(rows, indexes, |rec, _| rec.proper_action(action));
    }

    /// Space / a click on the middle column: each record's next action
    /// (upstream `srsNextAction`).
    pub fn next_action(&mut self, rows: &[Row], indexes: &[usize]) {
        self.apply(rows, indexes, |rec, flags| {
            let mut rec = rec.clone();
            // Passes over what is not possible.
            for _ in 0..4 {
                rec.action = rec.next_action(flags)?;
                if flags.permitted(rec.action) == rec.action {
                    return Some(rec.action);
                }
            }
            None
        });
    }

    fn apply(
        &mut self,
        rows: &[Row],
        indexes: &[usize],
        choose: impl Fn(&Rec, Flags) -> Option<State>,
    ) {
        let flags = self.flags;
        let mut handled = vec![false; rows.len()];
        let update = |tree: &mut Tree, handled: &mut Vec<bool>, i: usize, action: Option<State>| {
            if std::mem::replace(&mut handled[i], true) {
                return;
            }
            if let Some(action) = action {
                tree.rec_mut(rows[i]).action = flags.permitted(action);
            }
        };
        for &index in indexes {
            if index >= rows.len() || handled[index] {
                continue;
            }
            let rec = self.rec(rows[index]);
            if rec.state == State::DoNothing && rec.is_dir {
                continue;
            }
            let action = choose(rec, flags);
            update(self, &mut handled, index, action);
            let rec = self.rec(rows[index]).clone();
            match rec.action {
                State::CopyToLeft | State::CopyToRight => {
                    self.cascade_up(rows, index, rec.action, &mut handled)
                }
                State::DeleteLeft | State::DeleteRight | State::DeleteBoth if rec.is_dir => {
                    self.cascade_down(rows, index, rec.action, &mut handled)
                }
                State::DoNothing if rec.is_dir => {
                    self.cascade_down(rows, index, rec.action, &mut handled)
                }
                State::DoNothing => self.cascade_up(rows, index, rec.action, &mut handled),
                _ => {}
            }
        }
    }

    /// Upstream `checkAncestorsDirs`: parent directories that would be
    /// created get the same copy (or lose a delete).
    fn cascade_up(&mut self, rows: &[Row], index: usize, action: State, handled: &mut [bool]) {
        if !self.flags.empty_dirs {
            return;
        }
        let base = self.path(rows[index]);
        for i in (0..index).rev() {
            let row = rows[i];
            // Files of directories in between do not end the walk.
            if row.file.is_some() {
                continue;
            }
            let path = self.path(row);
            if path.is_empty() || !base.starts_with(&format!("{path}/")) {
                break;
            }
            let rec = self.rec(row);
            if rec.state == State::DoNothing {
                break;
            }
            if action == State::DoNothing
                && !matches!(
                    rec.action,
                    State::DeleteLeft | State::DeleteRight | State::DeleteBoth
                )
            {
                break;
            }
            if !std::mem::replace(&mut handled[i], true)
                && let Some(new) = rec.proper_action(action)
            {
                self.rec_mut(row).action = self.flags.permitted(new);
            }
        }
    }

    /// Upstream `uncheckDescendantsDirsAndFiles`: what is inside a
    /// directory follows its delete (or loses its copy).
    fn cascade_down(&mut self, rows: &[Row], index: usize, action: State, handled: &mut [bool]) {
        let flags = self.flags;
        let base = format!("{}/", self.path(rows[index]));
        let dir = rows[index].dir;
        for i in index + 1..rows.len() {
            let row = rows[i];
            if !flags.empty_dirs {
                if row.file.is_none() || row.dir != dir {
                    break;
                }
            } else {
                let rec = self.rec(row);
                if action == State::DoNothing
                    && !matches!(rec.action, State::CopyToLeft | State::CopyToRight)
                {
                    continue;
                }
                if !self.path(row).starts_with(&base) {
                    break;
                }
            }
            let rec = self.rec(row);
            if !std::mem::replace(&mut handled[i], true)
                && let Some(new) = rec.proper_action(action)
            {
                self.rec_mut(row).action = self.flags.permitted(new);
            }
        }
    }

    /// Sorts the files of each directory (upstream `sortDirItem`); ties
    /// keep the name order.
    pub fn sort(&mut self, by: SortBy, descending: bool) {
        for dir in &mut self.dirs {
            dir.files.sort_by(|a, b| {
                let size = |r: &Rec, s: Side| r.side(s).map(|f| f.size);
                let date = |r: &Rec, s: Side| r.side(s).map(|f| f.modified);
                let order = match by {
                    SortBy::Name => a.name.cmp(&b.name),
                    SortBy::LeftSize => size(a, Side::Left).cmp(&size(b, Side::Left)),
                    SortBy::LeftDate => date(a, Side::Left).cmp(&date(b, Side::Left)),
                    SortBy::RightDate => date(a, Side::Right).cmp(&date(b, Side::Right)),
                    SortBy::RightSize => size(a, Side::Right).cmp(&size(b, Side::Right)),
                }
                .then_with(|| a.name.cmp(&b.name));
                if descending { order.reverse() } else { order }
            });
        }
    }

    /// Records left to compare by content: `(path, size)` of files whose
    /// state is [`State::Unknown`].
    pub fn unknown_files(&self) -> Vec<(Row, String, u64)> {
        let mut out = Vec::new();
        for (d, dir) in self.dirs.iter().enumerate() {
            for (f, file) in dir.files.iter().enumerate() {
                if file.state == State::Unknown
                    && let Some(left) = &file.left
                {
                    let row = Row {
                        dir: d,
                        file: Some(f),
                    };
                    out.push((row, self.path(row), left.size));
                }
            }
        }
        out
    }

    /// Stores a content comparison's result (upstream
    /// `TSyncDirsCheckContentThread`).
    pub fn set_content_equal(&mut self, row: Row, equal: bool) {
        let flags = self.flags;
        let asymmetric = flags.asymmetric;
        let rec = self.rec_mut(row);
        rec.state = if equal {
            State::Equal
        } else if asymmetric {
            State::CopyToRight
        } else {
            State::NotEqual
        };
        if rec.action == State::Unknown {
            rec.action = flags.permitted(rec.state);
        }
    }

    /// What Synchronize would do with the shown rows (upstream
    /// `TSyncDirsSynchronizer.count`).
    pub fn count(&self, rows: &[Row]) -> SyncCount {
        let mut count = SyncCount::default();
        for &row in rows {
            let rec = self.rec(row);
            match rec.action {
                State::CopyToLeft => {
                    count.copy_to_left += 1;
                    count.copy_to_left_size += rec.right.as_ref().map_or(0, |f| f.size);
                }
                State::CopyToRight => {
                    count.copy_to_right += 1;
                    count.copy_to_right_size += rec.left.as_ref().map_or(0, |f| f.size);
                }
                State::DeleteLeft => count.delete_left += 1,
                State::DeleteRight => count.delete_right += 1,
                State::DeleteBoth => {
                    count.delete_left += 1;
                    count.delete_right += 1;
                }
                _ => {}
            }
        }
        count
    }

    /// Whether `row`'s directory may be deleted on `side` (upstream
    /// `TSyncDirRec.isDeletable`: only empty ones, with
    /// [`Flags::empty_dirs`]).
    fn dir_deletable(&self, row: Row, side: Side) -> bool {
        self.flags.empty_dirs
            && self.rec(row).side(side).is_some()
            && self.dirs[row.dir].is_empty(side)
    }

    /// The steps for the shown `rows` (upstream
    /// `TSyncDirsSynchronizer.sync`): per directory, missing directories
    /// first, then its copies to the left and right, then its deletes.
    pub fn plan(&self, rows: &[Row], flags: SyncFlags) -> Vec<Step> {
        let mut steps = Vec::new();
        let mut i = 0;
        while i < rows.len() {
            let row = rows[i];
            let rec = self.rec(row);
            if row.file.is_none() {
                let path = self.path(row);
                match rec.action {
                    State::CopyToRight if flags.copy_to_right => steps.push(Step::MakeDir {
                        side: Side::Right,
                        path,
                    }),
                    State::CopyToLeft if flags.copy_to_left => steps.push(Step::MakeDir {
                        side: Side::Left,
                        path,
                    }),
                    State::DeleteRight
                        if flags.delete_right && self.dir_deletable(row, Side::Right) =>
                    {
                        steps.push(delete_one(Side::Right, &self.dirs[row.dir]))
                    }
                    State::DeleteLeft
                        if flags.delete_left && self.dir_deletable(row, Side::Left) =>
                    {
                        steps.push(delete_one(Side::Left, &self.dirs[row.dir]))
                    }
                    _ => {}
                }
                i += 1;
                continue;
            }
            // The files of one directory, up to the next directory row.
            let dir = &self.dirs[row.dir];
            let mut copy = [Vec::new(), Vec::new()];
            let mut delete = [Vec::new(), Vec::new()];
            while i < rows.len() && rows[i].file.is_some() {
                let rec = self.rec(rows[i]);
                let name = rec.name.clone();
                match rec.action {
                    State::CopyToRight if flags.copy_to_right => copy[1].push(name),
                    State::CopyToLeft if flags.copy_to_left => copy[0].push(name),
                    State::DeleteRight if flags.delete_right => delete[1].push(name),
                    State::DeleteLeft if flags.delete_left => delete[0].push(name),
                    State::DeleteBoth => {
                        if flags.delete_left {
                            delete[0].push(name.clone());
                        }
                        if flags.delete_right {
                            delete[1].push(name);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            for (side, names) in [(Side::Left, &copy[0]), (Side::Right, &copy[1])] {
                if !names.is_empty() {
                    // The folder may be missing on the target side.
                    if dir.rec.side(side).is_none() {
                        steps.push(Step::MakeDir {
                            side,
                            path: dir.path.clone(),
                        });
                    }
                    steps.push(Step::Copy {
                        to: side,
                        dir: dir.path.clone(),
                        names: names.clone(),
                    });
                }
            }
            for (side, names) in [(Side::Left, &delete[0]), (Side::Right, &delete[1])] {
                if !names.is_empty() {
                    steps.push(Step::Delete {
                        side,
                        dir: dir.path.clone(),
                        names: names.clone(),
                    });
                }
            }
        }
        // A folder made twice (its own row and its files) once.
        let mut made = HashSet::new();
        steps.retain(|step| match step {
            Step::MakeDir { side, path } => made.insert((*side, path.clone())),
            _ => true,
        });
        steps
    }
}

fn delete_one(side: Side, dir: &Dir) -> Step {
    let (parent, name) = match dir.path.rsplit_once('/') {
        Some((parent, name)) => (parent.to_owned(), name.to_owned()),
        None => (String::new(), dir.path.clone()),
    };
    Step::Delete {
        side,
        dir: parent,
        names: vec![name],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn file(size: u64, secs: u64) -> Option<SideFile> {
        Some(SideFile {
            size,
            modified: Some(UNIX_EPOCH + Duration::from_secs(secs)),
        })
    }

    fn rec(left: Option<SideFile>, right: Option<SideFile>, flags: Flags) -> Rec {
        let mut rec = Rec {
            left,
            right,
            ..Rec::new("f".into(), false)
        };
        rec.update_state(flags);
        rec
    }

    #[test]
    fn states_by_date_size_and_options() {
        let plain = Flags::default();
        assert_eq!(rec(file(1, 100), file(1, 100), plain).state, State::Equal);
        // Within FAT's 2 s steps.
        assert_eq!(rec(file(1, 100), file(1, 102), plain).state, State::Equal);
        assert_eq!(
            rec(file(1, 200), file(1, 100), plain).state,
            State::CopyToRight
        );
        assert_eq!(
            rec(file(1, 100), file(1, 200), plain).state,
            State::CopyToLeft
        );
        assert_eq!(
            rec(file(1, 100), file(2, 100), plain).state,
            State::NotEqual
        );
        assert_eq!(rec(file(1, 100), None, plain).state, State::CopyToRight);
        assert_eq!(rec(None, file(1, 100), plain).state, State::CopyToLeft);
        let content = Flags {
            by_content: true,
            ..plain
        };
        assert_eq!(
            rec(file(1, 100), file(1, 100), content).state,
            State::Unknown
        );
        let no_date = Flags {
            ignore_date: true,
            ..plain
        };
        assert_eq!(rec(file(1, 100), file(1, 900), no_date).state, State::Equal);
        let asym = Flags {
            asymmetric: true,
            ..plain
        };
        assert_eq!(
            rec(file(1, 100), file(1, 200), asym).state,
            State::CopyToRight
        );
        assert_eq!(rec(None, file(1, 100), asym).state, State::DeleteRight);
    }

    #[test]
    fn next_action_cycles_as_upstream() {
        let flags = Flags::default();
        let mut r = rec(file(1, 100), file(2, 100), flags);
        let mut seen = Vec::new();
        for _ in 0..4 {
            r.action = r.next_action(flags).unwrap();
            seen.push(r.action);
        }
        assert_eq!(
            seen,
            [
                State::CopyToRight,
                State::CopyToLeft,
                State::NotEqual,
                State::CopyToRight
            ]
        );
        // Only on the left: copy, nothing, copy.
        let mut r = rec(file(1, 100), None, flags);
        r.action = r.next_action(flags).unwrap();
        assert_eq!(r.action, State::DoNothing);
        r.action = r.next_action(flags).unwrap();
        assert_eq!(r.action, State::CopyToRight);
        // Equal files have no actions.
        assert_eq!(rec(file(1, 1), file(1, 1), flags).next_action(flags), None);
    }

    #[test]
    fn proper_actions_respect_missing_sides() {
        let flags = Flags::default();
        let left_only = rec(file(1, 100), None, flags);
        assert_eq!(
            left_only.proper_action(State::CopyToLeft),
            Some(State::DoNothing)
        );
        assert_eq!(
            left_only.proper_action(State::DeleteBoth),
            Some(State::DeleteLeft)
        );
        let both = rec(file(1, 200), file(1, 100), flags);
        assert_eq!(both.proper_action(State::NotEqual), Some(State::CopyToLeft));
        let equal = rec(file(1, 1), file(1, 1), flags);
        assert_eq!(equal.proper_action(State::DoNothing), Some(State::Equal));
    }

    /// A tree by hand: root with `a` (newer left), `b` (right only) and
    /// directory `sub` (left only) holding `c`.
    fn sample(flags: Flags) -> Tree {
        let mut a = Rec {
            left: file(1, 200),
            right: file(1, 100),
            ..Rec::new("a".into(), false)
        };
        let mut b = Rec {
            right: file(5, 100),
            ..Rec::new("b".into(), false)
        };
        let mut c = Rec {
            left: file(3, 100),
            ..Rec::new("c".into(), false)
        };
        let mut sub = Rec {
            left: file(0, 100),
            ..Rec::new("sub".into(), true)
        };
        for r in [&mut a, &mut b, &mut c, &mut sub] {
            r.update_state(flags);
        }
        let root = Rec {
            left: file(0, 0),
            right: file(0, 0),
            ..Rec::new(String::new(), true)
        };
        Tree {
            dirs: vec![
                Dir {
                    path: String::new(),
                    rec: root,
                    files: vec![a, b],
                    counts: [2, 1],
                },
                Dir {
                    path: "sub".into(),
                    rec: sub,
                    files: vec![c],
                    counts: [1, 0],
                },
            ],
            flags,
        }
    }

    #[test]
    fn rows_follow_the_filter() {
        let tree = sample(Flags::default());
        let all = tree.rows(Filter::default());
        let paths: Vec<String> = all.iter().map(|&r| tree.path(r)).collect();
        assert_eq!(paths, ["a", "b", "sub", "sub/c"]);
        let only_right = Filter {
            copy_left: false,
            ..Filter::default()
        };
        let paths: Vec<String> = tree
            .rows(only_right)
            .iter()
            .map(|&r| tree.path(r))
            .collect();
        assert_eq!(paths, ["a", "sub", "sub/c"]);
        // A directory row without shown files goes.
        let none = Filter {
            copy_left: false,
            copy_right: false,
            ..Filter::default()
        };
        assert!(tree.rows(none).is_empty());
    }

    #[test]
    fn plan_makes_folders_then_copies_and_deletes() {
        let tree = sample(Flags::default());
        let rows = tree.rows(Filter::default());
        let all = SyncFlags {
            copy_to_left: true,
            copy_to_right: true,
            delete_left: true,
            delete_right: true,
        };
        assert_eq!(
            tree.plan(&rows, all),
            vec![
                Step::Copy {
                    to: Side::Left,
                    dir: String::new(),
                    names: vec!["b".into()]
                },
                Step::Copy {
                    to: Side::Right,
                    dir: String::new(),
                    names: vec!["a".into()]
                },
                Step::MakeDir {
                    side: Side::Right,
                    path: "sub".into()
                },
                Step::Copy {
                    to: Side::Right,
                    dir: "sub".into(),
                    names: vec!["c".into()]
                },
            ]
        );
        let count = tree.count(&rows);
        assert_eq!((count.copy_to_left, count.copy_to_right), (1, 2));
        assert_eq!(count.copy_to_right_size, 4);
        // Only left → right.
        let right_only = SyncFlags {
            copy_to_right: true,
            ..SyncFlags::default()
        };
        assert_eq!(tree.plan(&rows, right_only).len(), 3);
    }

    #[test]
    fn asymmetric_deletes_right_only_files() {
        let tree = sample(Flags {
            asymmetric: true,
            ..Flags::default()
        });
        let rows = tree.rows(Filter::default());
        let steps = tree.plan(
            &rows,
            SyncFlags {
                delete_right: true,
                ..SyncFlags::default()
            },
        );
        assert_eq!(
            steps,
            vec![Step::Delete {
                side: Side::Right,
                dir: String::new(),
                names: vec!["b".into()]
            }]
        );
    }

    #[test]
    fn user_actions_change_the_plan() {
        let mut tree = sample(Flags::default());
        let rows = tree.rows(Filter::default());
        // "b" (right only): reverse is impossible, delete right instead.
        tree.set_action(&rows, &[1], State::DeleteRight);
        assert_eq!(tree.rec(rows[1]).action, State::DeleteRight);
        // Clear "a".
        tree.set_action(&rows, &[0], State::DoNothing);
        assert_eq!(tree.rec(rows[0]).action, State::DoNothing);
        // Space on "a" again: copy right.
        tree.next_action(&rows, &[0]);
        assert_eq!(tree.rec(rows[0]).action, State::CopyToRight);
    }

    #[test]
    fn a_side_that_cannot_be_changed() {
        let flags = Flags {
            by_content: true,
            ignore_date: true,
            sizes_vary: true,
            fixed_left: true,
            ..Flags::default()
        };
        let file = |size| {
            Some(SideFile {
                size,
                modified: None,
            })
        };
        let made = |left, right| {
            let mut rec = Rec {
                left,
                right,
                ..Rec::new("a".into(), false)
            };
            rec.update_state(flags);
            rec
        };
        let states = |rec: &Rec| (rec.state, rec.action);
        // Line ends can make another size.
        assert_eq!(made(file(1), file(2)).state, State::Unknown);
        assert_eq!(
            states(&made(None, file(1))),
            (State::CopyToLeft, State::DoNothing)
        );
        assert_eq!(
            states(&made(file(1), None)),
            (State::CopyToRight, State::CopyToRight)
        );
        let mut tree = Tree {
            dirs: vec![Dir {
                path: String::new(),
                rec: Rec::new(String::new(), true),
                files: vec![made(file(1), file(2)), made(None, file(1))],
                counts: [0, 0],
            }],
            flags,
        };
        let row = |file| Row {
            dir: 0,
            file: Some(file),
        };
        let rows = [row(0), row(1)];
        tree.set_content_equal(rows[0], false);
        assert_eq!(tree.rec(rows[0]).action, State::NotEqual);
        let mut seen = Vec::new();
        for _ in 0..3 {
            tree.next_action(&rows, &[0, 1]);
            seen.push(tree.rec(rows[0]).action);
            assert_eq!(tree.rec(rows[1]).action, State::DoNothing);
        }
        assert_eq!(
            seen,
            [State::CopyToRight, State::NotEqual, State::CopyToRight]
        );
        tree.set_action(&rows, &[0], State::DeleteBoth);
        assert_eq!(tree.rec(rows[0]).action, State::DeleteRight);
        tree.set_action(&rows, &[0], State::CopyToLeft);
        assert_eq!(tree.rec(rows[0]).action, State::DoNothing);
    }

    #[test]
    fn empty_dirs_cascade_to_parents_and_children() {
        let flags = Flags {
            empty_dirs: true,
            ..Flags::default()
        };
        let mut tree = sample(flags);
        let rows = tree.rows(Filter::default());
        let sub = rows.iter().position(|&r| tree.path(r) == "sub").unwrap();
        assert_eq!(tree.rec(rows[sub]).action, State::CopyToRight);
        // Removing the directory's copy removes its files' copies.
        tree.set_action(&rows, &[sub], State::DoNothing);
        assert_eq!(tree.rec(rows[sub + 1]).action, State::DoNothing);
        // Copying a file again brings the parent back.
        tree.set_action(&rows, &[sub + 1], State::CopyToRight);
        assert_eq!(tree.rec(rows[sub]).action, State::CopyToRight);
    }
}
