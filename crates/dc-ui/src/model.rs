// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! What a file panel shows, without the drawing: entries, sorting, hidden
//! files, the filter, the cursor and the selection (upstream
//! `doublecmd/src/fileviews/ufileview.pas`, `ufileviewwithgrid.pas`,
//! `doublecmd/src/ufilesorting.pas`).
//!
//! Rows are the visible entries in display order, with `..` first when the
//! panel has a parent. The selection is kept by name, so it survives
//! refreshes and resorting as upstream's does.

use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::HashSet,
    ffi::{OsStr, OsString},
};

use dc_core::FileEntry;

use dc_config::{FolderSorting, QuickItems, QuickSearch};
use dc_core::MaskList;
use dc_core::mask::{MaskOptions, matches_mask, quick_pattern};
use dc_plugins::wdx::Value;

use crate::content::{PluginField, Stamp};

/// One entry with the strings sorting and drawing need.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// The entry.
    pub entry: FileEntry,
    /// Its name, lossily decoded for display.
    pub name: String,
    lower: String,
    /// Byte offset of the extension's dot in `name`, if it has one.
    ext_dot: Option<usize>,
    /// A directory's calculated size (Space, `cm_CountDirContent`).
    pub dir_size: Option<u64>,
    /// Its comment from `descript.ion` (Comment column).
    pub comment: Option<std::sync::Arc<str>>,
    /// What content plugins said about it, as far as it was asked for.
    pub values: Vec<(PluginField, Value)>,
    /// The place of git's state in a sort by it; only kept up while the
    /// panel is sorted so.
    pub state: u8,
    /// In a flat view, the folder below the panel's directory, with a
    /// trailing `/` (`sub/dir/`); empty for top-level entries.
    pub path: String,
    /// Not there any more: a deleted file that git still knows. Only git's
    /// commands can do something with it.
    pub gone: bool,
}

impl Row {
    /// Wraps `entry`.
    pub fn new(entry: FileEntry) -> Self {
        // A flat view names entries by relative path; the row shows the
        // last part (upstream shows the file name).
        let full = entry.name.to_string_lossy();
        let name = full.rsplit('/').next().unwrap_or(&full).to_owned();
        let path = full[..full.len() - name.len()].to_owned();
        // Upstream `ExtractFileExt` on Unix: a leading dot is not an
        // extension (".bashrc" has none).
        let ext_dot = name.rfind('.').filter(|&dot| dot > 0);
        Self {
            lower: name.to_lowercase(),
            name,
            ext_dot,
            entry,
            dir_size: None,
            comment: None,
            values: Vec::new(),
            state: 0,
            path,
            gone: false,
        }
    }

    /// The size shown and summed: a directory's calculated size, if any.
    pub fn size(&self) -> u64 {
        if self.entry.is_dir_like() {
            self.dir_size.unwrap_or(0)
        } else {
            self.entry.size
        }
    }

    /// The name without the extension (directories: the whole name).
    pub fn stem(&self) -> &str {
        match self.ext_dot {
            Some(dot) if !self.entry.is_dir_like() => &self.name[..dot],
            _ => &self.name,
        }
    }

    /// The extension without the dot (directories: none).
    pub fn ext(&self) -> &str {
        match self.ext_dot {
            Some(dot) if !self.entry.is_dir_like() => &self.name[dot + 1..],
            _ => "",
        }
    }

    /// The value of a plugin's field, if it was fetched.
    pub fn value(&self, field: PluginField) -> Option<&Value> {
        self.values.iter().find(|(f, _)| *f == field).map(|v| &v.1)
    }

    /// A hidden entry.
    pub fn is_hidden(&self) -> bool {
        self.entry.is_hidden()
    }
}

/// A row as the view sees it.
#[derive(Clone, Copy, Debug)]
pub enum RowRef<'a> {
    /// The `..` row.
    Parent,
    /// An entry.
    Entry(&'a Row),
}

/// The sort column (upstream `TFileFunction` of the sorted column).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SortColumn {
    /// By name (`cm_SortByName`).
    #[default]
    Name,
    /// By extension, then name (`cm_SortByExt`).
    Ext,
    /// By size (`cm_SortBySize`).
    Size,
    /// By modification time (`cm_SortByDate`).
    Modified,
    /// By attributes (`cm_SortByAttr`).
    Attributes,
    /// By folder in a flat view (upstream's `GETFILEPATH` column), then
    /// name.
    Path,
    /// By creation time (a `GETFILECREATIONTIME` column).
    Created,
    /// By last access time (`GETFILELASTACCESSTIME`).
    Accessed,
    /// By owner name (`GETFILEOWNER`).
    Owner,
    /// By group name (`GETFILEGROUP`).
    Group,
    /// By link target (`GETFILELINKTO`).
    LinkTo,
    /// By what git says ([`Row::state`]), what needs attention first.
    State,
    /// By a field of a content plugin.
    Plugin(PluginField),
}

impl SortColumn {
    /// The name in saved tabs.
    pub fn key(self) -> Cow<'static, str> {
        let key = match self {
            Self::Name => "name",
            Self::Ext => "ext",
            Self::Size => "size",
            Self::Modified => "date",
            Self::Attributes => "attr",
            Self::Path => "path",
            Self::Created => "created",
            Self::Accessed => "accessed",
            Self::Owner => "owner",
            Self::Group => "group",
            Self::LinkTo => "linkto",
            Self::State => "state",
            Self::Plugin(field) => return field.name().to_string().into(),
        };
        key.into()
    }

    /// From [`Self::key`].
    pub fn from_key(key: &str) -> Option<Self> {
        if key.starts_with('[') {
            return match crate::columns::parse(key).as_slice() {
                [crate::columns::Part::Plugin(field)] => Some(Self::Plugin(*field)),
                _ => None,
            };
        }
        [
            Self::Name,
            Self::Ext,
            Self::Size,
            Self::Modified,
            Self::Attributes,
            Self::Path,
            Self::Created,
            Self::Accessed,
            Self::Owner,
            Self::Group,
            Self::LinkTo,
            Self::State,
        ]
        .into_iter()
        .find(|c| c.key() == key)
    }
}

/// Columns that a panel can be sorted by at once, besides the first.
const MORE_COLUMNS: usize = 3;

/// Column and direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Sort {
    /// Column.
    pub column: SortColumn,
    /// Largest/newest/last first.
    pub descending: bool,
    /// Columns that decide between equal entries, each with whether it is
    /// descending (upstream `TFileSortings`).
    pub more: [Option<(SortColumn, bool)>; MORE_COLUMNS],
}

/// Between the columns of [`Sort::key`].
const NEXT_COLUMN: &str = " > ";

impl Sort {
    /// All columns in order, each with whether it is descending.
    pub fn columns(&self) -> impl Iterator<Item = (SortColumn, bool)> + use<> {
        std::iter::once((self.column, self.descending)).chain(self.more.into_iter().flatten())
    }

    /// Which way `column` is sorted, if it is, and its place from 1 on when
    /// there are several.
    pub fn place(&self, column: SortColumn) -> Option<(bool, Option<usize>)> {
        let several = self.more.iter().any(Option::is_some);
        self.columns()
            .enumerate()
            .find(|(_, (by, _))| *by == column)
            .map(|(i, (_, descending))| (descending, several.then_some(i + 1)))
    }

    /// The mark in the header of `column`.
    pub fn mark(&self, column: SortColumn) -> String {
        let Some((descending, place)) = self.place(column) else {
            return String::new();
        };
        let arrow = if descending { '▼' } else { '▲' };
        match place {
            Some(place) => format!(" {arrow}{place}"),
            None => format!(" {arrow}"),
        }
    }

    /// Whether a plugin's field is one of the columns.
    pub fn by_plugin(&self) -> bool {
        self.columns()
            .any(|(by, _)| matches!(by, SortColumn::Plugin(_)))
    }

    /// The columns for saved tabs and folders; the first one's direction is
    /// saved beside them. Others start with `-` when descending.
    pub fn key(&self) -> String {
        let mut key = self.column.key().into_owned();
        for (column, descending) in self.more.into_iter().flatten() {
            key.push_str(NEXT_COLUMN);
            if descending {
                key.push('-');
            }
            key.push_str(&column.key());
        }
        key
    }

    /// From [`Self::key`]; `None` if the first column is unknown.
    pub fn from_key(key: &str, descending: bool) -> Option<Self> {
        let mut parts = key.split(NEXT_COLUMN);
        let mut sort = Self {
            column: SortColumn::from_key(parts.next()?)?,
            descending,
            ..Self::default()
        };
        let more = parts.filter_map(|part| match part.strip_prefix('-') {
            Some(column) => Some((SortColumn::from_key(column)?, true)),
            None => Some((SortColumn::from_key(part)?, false)),
        });
        for (place, column) in sort.more.iter_mut().zip(more) {
            *place = Some(column);
        }
        Some(sort)
    }

    /// Upstream Shift or Ctrl and a click on a header: a column that is
    /// sorted by flips, another comes after the others. With all places
    /// taken it replaces the last.
    pub fn also(mut self, column: SortColumn) -> Self {
        if self.column == column {
            self.descending = !self.descending;
            return self;
        }
        let places = self.more.iter_mut();
        if let Some((_, descending)) = places.flatten().find(|(by, _)| *by == column) {
            *descending = !*descending;
            return self;
        }
        let free = self.more.iter().position(Option::is_none);
        let descending = Self::default().toggled(column).descending && column != SortColumn::Name;
        self.more[free.unwrap_or(MORE_COLUMNS - 1)] = Some((column, descending));
        self
    }

    /// Upstream clicking a column header: the same column flips the
    /// direction, another column starts ascending (size and date start
    /// descending, as upstream's `GetSortDirection` default does).
    pub fn toggled(self, column: SortColumn) -> Self {
        if self.column == column {
            Self {
                column,
                descending: !self.descending,
                ..Self::default()
            }
        } else {
            Self {
                column,
                descending: matches!(
                    column,
                    SortColumn::Size
                        | SortColumn::Modified
                        | SortColumn::Created
                        | SortColumn::Accessed
                ) || matches!(column, SortColumn::Plugin(field) if field.descending()),
                ..Self::default()
            }
        }
    }
}

/// What quick search or the quick filter looks for (upstream
/// `TQuickSearchOptions` applied by `PrepareFilter` and `TMaskList`):
/// the typed text split at `;` and `,`, each part made a mask.
#[derive(Debug)]
struct QuickMatcher {
    masks: Vec<String>,
    options: MaskOptions,
    items: QuickItems,
}

impl QuickMatcher {
    fn new(text: &str, q: &QuickSearch) -> Self {
        Self {
            masks: text
                .split([';', ','])
                .filter(|part| !part.is_empty())
                .map(|part| quick_pattern(part, q.match_beginning, q.match_ending))
                .collect(),
            options: MaskOptions {
                case_sensitive: q.case_sensitive,
                ignore_accents: q.ignore_accents,
                ..MaskOptions::default()
            },
            items: q.items,
        }
    }

    /// Whether the options make it look at `row` at all.
    fn looks_at(&self, row: &Row) -> bool {
        match self.items {
            QuickItems::Both => true,
            QuickItems::Files => !row.entry.is_dir_like(),
            QuickItems::Folders => row.entry.is_dir_like(),
        }
    }

    fn matches(&self, row: &Row) -> bool {
        self.masks
            .iter()
            .any(|mask| matches_mask(&row.name, mask, self.options))
    }
}

/// The panel's entries and the state around them.
#[derive(Debug, Default)]
pub struct PanelModel {
    entries: Vec<Row>,
    /// Indexes into `entries`, visible and sorted.
    view: Vec<usize>,
    /// `entries` from here on came in after the last sort and are not in
    /// `view` yet (see [`Self::append`]).
    sorted_upto: usize,
    has_parent: bool,
    sort: Sort,
    rules: SortRules,
    show_hidden: bool,
    /// The ignore list and the listed directory (for absolute masks).
    ignore: Option<(std::sync::Arc<dc_core::IgnoreList>, Option<String>)>,
    filter: Option<(String, QuickMatcher)>,
    cursor: usize,
    selected: HashSet<OsString>,
    /// Comments of the directory's files (see [`Self::set_comments`]).
    comments: std::collections::HashMap<OsString, std::sync::Arc<str>>,
    /// Grows whenever the rows may have changed.
    revision: u64,
}

impl PanelModel {
    /// An empty model.
    pub fn new(sort: Sort, show_hidden: bool) -> Self {
        Self {
            sort,
            show_hidden,
            ..Self::default()
        }
    }

    // --- entries ------------------------------------------------------------

    /// Orders the rows by `rules` from now on.
    pub fn set_rules(&mut self, rules: SortRules) {
        if self.rules != rules {
            self.rules = rules;
            let cursor = self.cursor_name();
            self.rebuild(cursor.as_deref());
        }
    }

    /// Drops all entries for a new listing; `has_parent` adds the `..` row.
    /// The selection and the filter go too (upstream clears them on a
    /// directory change).
    pub fn reset(&mut self, has_parent: bool) {
        self.entries.clear();
        self.view.clear();
        self.sorted_upto = 0;
        self.selected.clear();
        self.filter = None;
        self.comments.clear();
        self.has_parent = has_parent;
        self.cursor = 0;
        self.revision += 1;
    }

    /// Replaces the entries with a fresh listing of the same directory,
    /// keeping cursor (by name) and selection where the names still exist.
    pub fn replace(&mut self, entries: Vec<FileEntry>) {
        let cursor = self.cursor_name();
        // So do the values of files that did not change.
        let mut values: std::collections::HashMap<OsString, _> = self
            .entries
            .iter_mut()
            .filter(|row| !row.values.is_empty())
            .map(|row| {
                let values = std::mem::take(&mut row.values);
                (row.entry.name.clone(), (Stamp::of(&row.entry), values))
            })
            .collect();
        // Calculated directory sizes survive a refresh.
        let sizes: std::collections::HashMap<OsString, u64> = self
            .entries
            .iter()
            .filter_map(|row| Some((row.entry.name.clone(), row.dir_size?)))
            .collect();
        let mut gone: Vec<Row> = self.entries.extract_if(.., |row| row.gone).collect();
        if !gone.is_empty() {
            let names: HashSet<&OsStr> = entries.iter().map(|e| e.name.as_os_str()).collect();
            gone.retain(|row| !names.contains(row.entry.name.as_os_str()));
        }
        self.entries = entries
            .into_iter()
            .map(|entry| {
                let mut row = self.new_row(entry);
                if row.entry.kind == dc_core::EntryKind::Dir {
                    row.dir_size = sizes.get(&row.entry.name).copied();
                }
                if let Some((stamp, values)) = values.remove(&row.entry.name)
                    && stamp == Stamp::of(&row.entry)
                {
                    row.values = values;
                }
                row
            })
            .chain(gone)
            .collect();
        self.rebuild(cursor.as_deref());
        let names: HashSet<&OsStr> = self
            .entries
            .iter()
            .map(|r| r.entry.name.as_os_str())
            .collect();
        self.selected
            .retain(|name| names.contains(name.as_os_str()));
    }

    /// Shows the files (`false`) and folders (`true`) called `names` as
    /// deleted, except those that are there, and no others.
    pub fn set_gone(&mut self, names: &std::collections::HashMap<OsString, bool>) {
        let mut missing = names.clone();
        let mut wrong = false;
        for row in &self.entries {
            let wanted = missing.remove(&row.entry.name);
            wrong |= row.gone && wanted != Some(row.entry.is_dir_like());
        }
        if missing.is_empty() && !wrong {
            return;
        }
        let cursor = self.cursor_name();
        let mut removed = HashSet::new();
        self.entries.retain(|row| {
            let keep = !row.gone || names.get(&row.entry.name) == Some(&row.entry.is_dir_like());
            if !keep {
                removed.insert(row.entry.name.clone());
            }
            keep
        });
        for (name, folder) in names {
            if !missing.contains_key(name) && !removed.remove(name) {
                continue;
            }
            let mut row = self.new_row(FileEntry {
                name: name.clone(),
                kind: match folder {
                    true => dc_core::EntryKind::Dir,
                    false => dc_core::EntryKind::File,
                },
                size: 0,
                modified: None,
                accessed: None,
                created: None,
                mode: None,
                uid: None,
                gid: None,
                attributes: None,
            });
            row.gone = true;
            self.entries.push(row);
        }
        for name in removed {
            self.selected.remove(&name);
        }
        self.rebuild(cursor.as_deref());
    }

    fn new_row(&self, entry: FileEntry) -> Row {
        let mut row = Row::new(entry);
        row.comment = self.comments.get(&row.entry.name).cloned();
        row
    }

    /// The comments of the directory's files (`descript.ion`), shown by
    /// the Comment column; rows coming in later get theirs too.
    pub fn set_comments(
        &mut self,
        comments: std::collections::HashMap<OsString, std::sync::Arc<str>>,
    ) {
        self.comments = comments;
        for row in &mut self.entries {
            row.comment = self.comments.get(&row.entry.name).cloned();
        }
    }

    /// Forgets all plugin values, so that they are asked for again.
    pub fn forget_values(&mut self) {
        for row in &mut self.entries {
            row.values.clear();
        }
    }

    /// Notes the plugin values of the file `name`, which was at `index` of
    /// [`Self::entries`], unless it changed since. Does not sort.
    pub fn set_values(
        &mut self,
        index: usize,
        name: &OsStr,
        stamp: &Stamp,
        values: Vec<(PluginField, Value)>,
    ) {
        let there = |row: &Row| row.entry.name == name;
        let index = match self.entries.get(index) {
            Some(row) if there(row) => Some(index),
            _ => self.entries.iter().position(there),
        };
        let Some(row) = index.map(|index| &mut self.entries[index]) else {
            return;
        };
        if Stamp::of(&row.entry) == *stamp {
            for (field, value) in values {
                row.values.retain(|(f, _)| *f != field);
                row.values.push((field, value));
            }
        }
    }

    /// Sets [`Row::state`] of all rows, and sorts again if that changes any.
    /// `states` are in the order of [`Self::entries`].
    pub fn set_states(&mut self, states: impl IntoIterator<Item = u8>) {
        let mut changed = false;
        for (row, new) in self.entries.iter_mut().zip(states) {
            changed |= row.state != new;
            row.state = new;
        }
        if changed {
            self.sort_again();
        }
    }

    /// Sorts again after what it sorts by has changed.
    pub fn sort_again(&mut self) {
        let cursor = self.cursor_name();
        self.rebuild(cursor.as_deref());
    }

    /// Adds a batch of a listing in progress.
    pub fn extend(&mut self, batch: Vec<FileEntry>) {
        self.append(batch);
        self.merge_appended();
    }

    /// Adds a batch of a listing in progress without showing it yet: a
    /// big listing comes in hundreds of batches, and sorting all rows
    /// after each one made the UI hang. [`Self::merge_appended`] shows them.
    pub fn append(&mut self, batch: Vec<FileEntry>) {
        let rows: Vec<Row> = batch.into_iter().map(|e| self.new_row(e)).collect();
        self.entries.extend(rows);
    }

    /// Whether rows were appended since the last merge.
    pub fn has_appended(&self) -> bool {
        self.sorted_upto < self.entries.len()
    }

    /// Sorts the appended rows and merges them into the view: linear in the
    /// rows already shown, so merging now and then stays cheap.
    pub fn merge_appended(&mut self) {
        if !self.has_appended() {
            return;
        }
        let cursor = self.cursor_name();
        let (sort, rules) = (self.sort, self.rules);
        let mut new: Vec<usize> = (self.sorted_upto..self.entries.len())
            .filter(|&i| self.visible(&self.entries[i]))
            .collect();
        let entries = &self.entries;
        new.sort_by(|&a, &b| compare(&entries[a], &entries[b], sort, rules));
        let mut merged = Vec::with_capacity(self.view.len() + new.len());
        let (mut old, mut new) = (self.view.iter().peekable(), new.into_iter().peekable());
        while let (Some(&&a), Some(&b)) = (old.peek(), new.peek()) {
            if compare(&entries[b], &entries[a], sort, rules) == Ordering::Less {
                merged.push(b);
                new.next();
            } else {
                merged.push(a);
                old.next();
            }
        }
        merged.extend(old);
        merged.extend(new);
        self.view = merged;
        self.sorted_upto = self.entries.len();
        self.revision += 1;
        self.restore_cursor(cursor.as_deref());
    }

    fn visible(&self, row: &Row) -> bool {
        (self.show_hidden || !row.is_hidden())
            && self.ignore.as_ref().is_none_or(|(list, dir)| {
                let full = dir
                    .as_ref()
                    .map(|dir| format!("{}/{}", dir.trim_end_matches('/'), row.name));
                !list.matches(&row.name, full.as_deref(), row.entry.is_dir_like())
            })
            && self
                .filter
                .as_ref()
                // Entries the filter does not look at stay (upstream).
                .is_none_or(|(_, quick)| !quick.looks_at(row) || quick.matches(row))
    }

    /// Applies changes from the watcher: `upserts` are new or changed
    /// entries, `removed` names that are gone.
    pub fn apply_changes(&mut self, upserts: Vec<FileEntry>, removed: &[OsString]) {
        if upserts.is_empty() && removed.is_empty() {
            return;
        }
        let cursor_row = self.cursor;
        let cursor = self.cursor_name();
        let removed: HashSet<&OsStr> = removed.iter().map(OsString::as_os_str).collect();
        self.entries
            .retain(|row| row.gone || !removed.contains(row.entry.name.as_os_str()));
        for name in &removed {
            if !self.contains(name) {
                self.selected.remove(*name);
            }
        }
        for entry in upserts {
            match self
                .entries
                .iter_mut()
                .find(|row| row.entry.name == entry.name)
            {
                Some(row) => {
                    let comment = self.comments.get(&entry.name).cloned();
                    let same = Stamp::of(&row.entry) == Stamp::of(&entry);
                    let values = std::mem::take(&mut row.values);
                    *row = Row::new(entry);
                    row.comment = comment;
                    if same {
                        row.values = values;
                    }
                }
                None => {
                    let row = self.new_row(entry);
                    self.entries.push(row);
                }
            }
        }
        let cursor_gone = cursor
            .as_deref()
            .is_some_and(|name| removed.contains(name) && !self.contains(name));
        self.rebuild(cursor.as_deref());
        if cursor_gone {
            // Upstream keeps the cursor at the same row when its file goes.
            self.cursor = cursor_row.min(self.len().saturating_sub(1));
        }
    }

    fn contains(&self, name: &OsStr) -> bool {
        self.entries.iter().any(|row| row.entry.name == name)
    }

    /// All entries, visible or not, in listing order.
    pub fn entries(&self) -> &[Row] {
        &self.entries
    }

    // --- view ---------------------------------------------------------------

    fn rebuild(&mut self, cursor: Option<&OsStr>) {
        self.view = (0..self.entries.len())
            .filter(|&i| self.visible(&self.entries[i]))
            .collect();
        self.sorted_upto = self.entries.len();
        self.revision += 1;
        let (sort, rules) = (self.sort, self.rules);
        let entries = &self.entries;
        self.view
            .sort_by(|&a, &b| compare(&entries[a], &entries[b], sort, rules));
        self.restore_cursor(cursor);
    }

    fn restore_cursor(&mut self, cursor: Option<&OsStr>) {
        match cursor {
            Some(name) => {
                if !self.set_cursor_name(name) {
                    self.cursor = self.cursor.min(self.len().saturating_sub(1));
                }
            }
            None => self.cursor = self.cursor.min(self.len().saturating_sub(1)),
        }
    }

    /// A number that is another one whenever the rows may have changed, for
    /// values worked out from all of them.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Number of rows, `..` included.
    pub fn len(&self) -> usize {
        self.view.len() + usize::from(self.has_parent)
    }

    /// No rows at all.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether row 0 is `..`.
    pub fn has_parent(&self) -> bool {
        self.has_parent
    }

    /// Row `index`.
    pub fn row(&self, index: usize) -> Option<RowRef<'_>> {
        if self.has_parent {
            if index == 0 {
                return Some(RowRef::Parent);
            }
            self.view
                .get(index - 1)
                .map(|&i| RowRef::Entry(&self.entries[i]))
        } else {
            self.view
                .get(index)
                .map(|&i| RowRef::Entry(&self.entries[i]))
        }
    }

    /// The entry of row `index` (`None` for `..`).
    pub fn entry_row(&self, index: usize) -> Option<&Row> {
        match self.row(index)? {
            RowRef::Entry(row) => Some(row),
            RowRef::Parent => None,
        }
    }

    /// Where the entry of row `index` is in [`Self::entries`].
    pub fn entry_index(&self, index: usize) -> Option<usize> {
        let index = index.checked_sub(usize::from(self.has_parent))?;
        self.view.get(index).copied()
    }

    /// The current sort.
    pub fn sort(&self) -> Sort {
        self.sort
    }

    /// Sorts again by `sort`.
    pub fn set_sort(&mut self, sort: Sort) {
        self.sort = sort;
        let cursor = self.cursor_name();
        self.rebuild(cursor.as_deref());
    }

    /// Leaves out entries on `list` (upstream's ignore list); `dir` is the
    /// listed local directory, for masks with a full path.
    pub fn set_ignore(
        &mut self,
        list: Option<std::sync::Arc<dc_core::IgnoreList>>,
        dir: Option<String>,
    ) {
        let ignore = list.map(|list| (list, dir));
        let same = match (&self.ignore, &ignore) {
            (None, None) => true,
            (Some((a, da)), Some((b, db))) => std::sync::Arc::ptr_eq(a, b) && da == db,
            _ => false,
        };
        if same {
            return;
        }
        self.ignore = ignore;
        let cursor = self.cursor_name();
        self.rebuild(cursor.as_deref());
        // Ignored entries can't stay selected.
        let shown: HashSet<&OsStr> = self
            .view
            .iter()
            .map(|&i| self.entries[i].entry.name.as_os_str())
            .collect();
        let gone: Vec<OsString> = self
            .selected
            .iter()
            .filter(|name| !shown.contains(name.as_os_str()))
            .cloned()
            .collect();
        for name in gone {
            self.selected.remove(&name);
        }
    }

    /// Whether hidden entries are shown.
    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    /// Shows or hides hidden entries (`cm_ShowSysFiles`).
    pub fn set_show_hidden(&mut self, show: bool) {
        self.show_hidden = show;
        let cursor = self.cursor_name();
        self.rebuild(cursor.as_deref());
        // Hidden entries can't stay selected.
        if !show {
            let hidden: Vec<OsString> = self
                .entries
                .iter()
                .filter(|row| row.is_hidden())
                .map(|row| row.entry.name.clone())
                .collect();
            for name in hidden {
                self.selected.remove(&name);
            }
        }
    }

    /// The quick filter text, if one is set.
    pub fn filter(&self) -> Option<&str> {
        self.filter.as_ref().map(|(text, _)| text.as_str())
    }

    /// Sets the quick filter (upstream `cm_QuickFilter`: text without
    /// wildcards matches anywhere in the name; directories stay visible).
    pub fn set_filter(&mut self, text: Option<&str>, options: &QuickSearch) {
        self.filter = text
            .filter(|t| !t.is_empty())
            .map(|text| (text.to_owned(), QuickMatcher::new(text, options)));
        let cursor = self.cursor_name();
        self.rebuild(cursor.as_deref());
        let visible: HashSet<OsString> = self
            .view
            .iter()
            .map(|&i| self.entries[i].entry.name.clone())
            .collect();
        self.selected.retain(|name| visible.contains(name));
    }

    // --- cursor -------------------------------------------------------------

    /// The cursor row.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Moves the cursor to `row` (clamped).
    pub fn set_cursor(&mut self, row: usize) {
        self.cursor = row.min(self.len().saturating_sub(1));
    }

    /// Moves the cursor by `delta` rows (clamped).
    pub fn move_cursor(&mut self, delta: isize) {
        let target = self.cursor.saturating_add_signed(delta);
        self.set_cursor(target);
    }

    /// The entry under the cursor (`None` on `..`, on a file that is
    /// [gone](Row::gone) or in an empty panel).
    pub fn cursor_row(&self) -> Option<&Row> {
        self.cursor_or_gone().filter(|row| !row.gone)
    }

    /// The same, but a file that is gone too: for git's commands.
    pub fn cursor_or_gone(&self) -> Option<&Row> {
        self.entry_row(self.cursor)
    }

    /// Whether the cursor is on `..`.
    pub fn cursor_on_parent(&self) -> bool {
        self.has_parent && self.cursor == 0
    }

    fn cursor_name(&self) -> Option<OsString> {
        self.cursor_or_gone().map(|row| row.entry.name.clone())
    }

    /// Puts the cursor on the entry `name`; false if it is not shown.
    pub fn set_cursor_name(&mut self, name: &OsStr) -> bool {
        let offset = usize::from(self.has_parent);
        match self
            .view
            .iter()
            .position(|&i| self.entries[i].entry.name == name)
        {
            Some(pos) => {
                self.cursor = pos + offset;
                true
            }
            None => false,
        }
    }

    /// Upstream quick search (`TQuickSearch`, default "match beginning"):
    /// the first row from `start` (wrapping around, in `forward` direction)
    /// whose name starts with `text`, ignoring case. `*` and `?` work as
    /// wildcards.
    pub fn find(
        &self,
        text: &str,
        start: usize,
        forward: bool,
        options: &QuickSearch,
    ) -> Option<usize> {
        if text.is_empty() || self.is_empty() {
            return None;
        }
        let quick = QuickMatcher::new(text, options);
        let len = self.len();
        (0..len)
            .map(|step| {
                if forward {
                    (start + step) % len
                } else {
                    (start + len - step % len) % len
                }
            })
            .find(|&row| {
                self.entry_row(row)
                    .is_some_and(|r| quick.looks_at(r) && quick.matches(r))
            })
    }

    // --- selection ----------------------------------------------------------

    /// Whether row `index` is selected.
    pub fn is_selected(&self, index: usize) -> bool {
        self.entry_row(index)
            .is_some_and(|row| self.selected.contains(&row.entry.name))
    }

    /// The selected entries' names.
    pub fn selected_names(&self) -> impl Iterator<Item = &OsString> {
        self.selected.iter()
    }

    /// How many entries are selected.
    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    /// Selects or deselects row `index` (`..` is never selected).
    pub fn set_selected(&mut self, index: usize, on: bool) {
        if let Some(name) = self.entry_row(index).map(|row| row.entry.name.clone()) {
            if on {
                self.selected.insert(name);
            } else {
                self.selected.remove(&name);
            }
        }
    }

    /// Flips the selection of row `index` (Insert, Space, Ctrl+click).
    pub fn toggle_selected(&mut self, index: usize) {
        let on = !self.is_selected(index);
        self.set_selected(index, on);
    }

    /// Selects or deselects every row in `from..=to` (Shift+click,
    /// Shift+arrows).
    pub fn select_range(&mut self, from: usize, to: usize, on: bool) {
        let (a, b) = if from <= to { (from, to) } else { (to, from) };
        for row in a..=b.min(self.len().saturating_sub(1)) {
            self.set_selected(row, on);
        }
    }

    /// Clears the selection.
    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    /// Selects or deselects the visible entries matching `masks`
    /// (`cm_MarkPlus` / `cm_MarkMinus`; directories only when
    /// `include_dirs`, upstream `gMarkMaskFilterWindows` aside).
    pub fn select_mask(&mut self, masks: &MaskList, on: bool, include_dirs: bool) {
        let names: Vec<OsString> = self
            .view
            .iter()
            .map(|&i| &self.entries[i])
            .filter(|row| (include_dirs || !row.entry.is_dir_like()) && masks.matches(&row.name))
            .map(|row| row.entry.name.clone())
            .collect();
        for name in names {
            if on {
                self.selected.insert(name);
            } else {
                self.selected.remove(&name);
            }
        }
    }

    /// Selects all visible entries (`cm_MarkMarkAll`).
    pub fn select_all(&mut self) {
        self.selected = self
            .view
            .iter()
            .map(|&i| self.entries[i].entry.name.clone())
            .collect();
    }

    /// Inverts the selection of every visible entry, directories included
    /// (`cm_MarkInvert`, `TFileView.MarkApplyOnAllFiles`).
    pub fn invert_selection(&mut self) {
        self.selected = self
            .view
            .iter()
            .map(|&i| &self.entries[i])
            .filter(|row| !self.selected.contains(&row.entry.name))
            .map(|row| row.entry.name.clone())
            .collect();
    }

    /// Selects or deselects files with the extension of the cursor's file
    /// (`cm_MarkCurrentExtension` / `cm_UnmarkCurrentExtension`).
    pub fn select_cursor_extension(&mut self, on: bool) {
        let Some(row) = self.cursor_row() else { return };
        let mask = if row.ext().is_empty() {
            // Names without an extension: `*.` would not match; use a mask
            // that excludes every name with a dot.
            MaskList::new("*|*.*?")
        } else {
            MaskList::new(&format!("*.{}", row.ext()))
        };
        self.select_mask(&mask, on, false);
    }

    /// Selects or deselects the files with the cursor's name: with any
    /// extension, or `with_ext` with the same one (upstream
    /// `MarkCurrentName`, `MarkCurrentNameExt`). Case does not count.
    pub fn select_same_name(&mut self, with_ext: bool, on: bool) {
        // In a flat view entries are paths.
        let key = |row: &Row| {
            let path = std::path::Path::new(&row.name);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let stem = match name.rfind('.') {
                Some(dot) if dot > 0 && !with_ext => &name[..dot],
                _ => &name,
            };
            stem.to_lowercase()
        };
        let Some(wanted) = self.cursor_row().map(key) else {
            return;
        };
        self.select_where(on, |row| !row.entry.is_dir_like() && key(row) == wanted);
    }

    /// Selects or deselects the files of the cursor's folder, in a flat view
    /// (upstream `MarkCurrentPath`).
    pub fn select_same_folder(&mut self, on: bool) {
        fn folder(row: &Row) -> Option<&std::path::Path> {
            std::path::Path::new(&row.entry.name).parent()
        }
        let Some(wanted) = self
            .cursor_row()
            .and_then(folder)
            .map(std::path::Path::to_owned)
        else {
            return;
        };
        self.select_where(on, |row| {
            !row.entry.is_dir_like() && folder(row) == Some(&wanted)
        });
    }

    pub fn select_where(&mut self, on: bool, wanted: impl Fn(&Row) -> bool) {
        for &index in &self.view {
            let row = &self.entries[index];
            if !wanted(row) {
            } else if on {
                self.selected.insert(row.entry.name.clone());
            } else {
                self.selected.remove(&row.entry.name);
            }
        }
    }

    /// Selects the entries called `names`, and no others.
    pub fn select_names(&mut self, names: &HashSet<OsString>) {
        self.selected.clear();
        self.select_where(true, |row| names.contains(&row.entry.name));
    }

    /// The selected entries' names as they are shown.
    pub fn selected_in_order(&self) -> impl Iterator<Item = &OsString> {
        self.view
            .iter()
            .map(|&index| &self.entries[index].entry.name)
            .filter(|name| self.selected.contains(*name))
    }

    /// The first and the last file's row; directories come first.
    pub fn file_rows(&self) -> Option<(usize, usize)> {
        let is_file = |&row: &usize| {
            self.entry_row(row)
                .is_some_and(|row| !row.entry.is_dir_like())
        };
        let first = (0..self.len()).find(is_file)?;
        let last = (0..self.len()).rev().find(is_file)?;
        Some((first, last))
    }

    /// What an operation works on: the selected entries in display order,
    /// or the cursor's entry when nothing is selected (upstream
    /// `CloneSelectedOrActiveFiles`). Never `..`, nor files that are
    /// [gone](Row::gone).
    pub fn targets(&self) -> Vec<&Row> {
        let mut targets = self.targets_or_gone();
        targets.retain(|row| !row.gone);
        targets
    }

    /// The same, with files that are gone: for git's commands.
    pub fn targets_or_gone(&self) -> Vec<&Row> {
        if self.selected.is_empty() {
            return self.cursor_or_gone().into_iter().collect();
        }
        self.view
            .iter()
            .map(|&i| &self.entries[i])
            .filter(|row| self.selected.contains(&row.entry.name))
            .collect()
    }

    /// Total size of the selected entries (for the status line);
    /// directories count with their calculated size, if any.
    pub fn selected_bytes(&self) -> u64 {
        self.entries
            .iter()
            .filter(|row| self.selected.contains(&row.entry.name))
            .map(Row::size)
            .sum()
    }

    /// Stores a directory's calculated size; `false` if `name` is gone.
    pub fn set_dir_size(&mut self, name: &OsStr, size: u64) -> bool {
        let Some(row) = self.entries.iter_mut().find(|row| row.entry.name == name) else {
            return false;
        };
        row.dir_size = Some(size);
        if self.sort.place(SortColumn::Size).is_some() {
            let cursor = self.cursor_name();
            self.rebuild(cursor.as_deref());
        }
        true
    }

    /// How many directories are shown.
    pub fn visible_dirs(&self) -> usize {
        self.view
            .iter()
            .filter(|&&i| self.entries[i].entry.is_dir_like() && !self.entries[i].gone)
            .count()
    }

    /// How many of the selected entries are there.
    pub fn selected_there(&self) -> usize {
        let gone = self.entries.iter().filter(|row| row.gone);
        let gone = gone.filter(|row| self.selected.contains(&row.entry.name));
        self.selected.len() - gone.count()
    }

    /// How many of the selected entries are directories.
    pub fn selected_dirs(&self) -> usize {
        self.entries
            .iter()
            .filter(|row| row.entry.is_dir_like() && !row.gone)
            .filter(|row| self.selected.contains(&row.entry.name))
            .count()
    }

    /// Visible files and their total size (for the status line).
    pub fn totals(&self) -> (usize, u64) {
        self.view
            .iter()
            .map(|&i| &self.entries[i])
            .filter(|row| !row.entry.is_dir_like() && !row.gone)
            .fold((0, 0), |(n, bytes), row| (n + 1, bytes + row.entry.size))
    }
}

/// How rows are ordered besides the column (upstream `Sorting` options).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SortRules {
    /// Numbers in names by their value.
    pub natural: bool,
    /// Letters by their code, so capitals first.
    pub case_sensitive: bool,
    /// Where directories are.
    pub folders: FolderSorting,
}

impl SortRules {
    /// From the settings.
    pub fn new(settings: &dc_config::FilesView) -> Self {
        Self {
            natural: settings.natural_sorting,
            case_sensitive: settings.case_sensitive,
            folders: settings.folders,
        }
    }

    fn names(self, a: &Row, b: &Row) -> Ordering {
        let (x, y) = match self.case_sensitive {
            true => (&a.name, &b.name),
            false => (&a.lower, &b.lower),
        };
        let order = match self.natural {
            true => natural_order(x, y),
            false => x.cmp(y),
        };
        order.then_with(|| a.name.cmp(&b.name))
    }
}

/// Names of folders in the order of a list by name.
pub(crate) fn sort_names(names: &mut [OsString], rules: SortRules) {
    let key = |name: &OsString| {
        let text = name.to_string_lossy();
        match rules.case_sensitive {
            true => text.into_owned(),
            false => text.to_lowercase(),
        }
    };
    names.sort_by(|a, b| {
        let (x, y) = (key(a), key(b));
        let order = match rules.natural {
            true => natural_order(&x, &y),
            false => x.cmp(&y),
        };
        order.then_with(|| a.cmp(b))
    });
}

/// Runs of digits by their value, the rest as text: `a2` before `a10`
/// (upstream `StrChunkCmp`). Numbers may have any length.
fn natural_order(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
        let (m, n) = (digits(a), digits(b));
        if m > 0 && n > 0 {
            let (x, y) = (
                a[..m].trim_start_matches('0'),
                b[..n].trim_start_matches('0'),
            );
            let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
            if order != Ordering::Equal {
                return order;
            }
            (a, b) = (&a[m..], &b[n..]);
            continue;
        }
        let (mut x, mut y) = (a.chars(), b.chars());
        match (x.next(), y.next()) {
            (Some(p), Some(q)) if p == q => (a, b) = (x.as_str(), y.as_str()),
            (p, q) => return p.cmp(&q),
        }
    }
}

/// Directories where `rules` want them, then the sort column, ties by name.
fn compare(a: &Row, b: &Row, sort: Sort, rules: SortRules) -> Ordering {
    let by_name = || rules.names(a, b);
    if rules.folders != FolderSorting::LikeFiles {
        let dirs = b.entry.is_dir_like().cmp(&a.entry.is_dir_like());
        if dirs != Ordering::Equal {
            return dirs;
        }
        if rules.folders == FolderSorting::ByNameFirst && a.entry.is_dir_like() {
            return by_name();
        }
    }
    for (column, descending) in sort.columns() {
        let order = match by_column(a, b, column, rules) {
            Key::Order(order) if descending => order.reverse(),
            Key::Order(order) => order,
            Key::Waiting(order) => return order,
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    if sort.descending {
        by_name().reverse()
    } else {
        by_name()
    }
}

enum Key {
    Order(Ordering),
    /// The same in both directions.
    Waiting(Ordering),
}

fn by_column(a: &Row, b: &Row, column: SortColumn, rules: SortRules) -> Key {
    Key::Order(match column {
        SortColumn::Name => rules.names(a, b),
        SortColumn::Ext => a.ext().to_lowercase().cmp(&b.ext().to_lowercase()),
        SortColumn::Size => a.size().cmp(&b.size()),
        SortColumn::Modified => a.entry.modified.cmp(&b.entry.modified),
        SortColumn::Attributes => {
            (a.entry.mode, a.entry.attributes).cmp(&(b.entry.mode, b.entry.attributes))
        }
        SortColumn::Path => {
            (a.path.to_lowercase().cmp(&b.path.to_lowercase())).then_with(|| a.path.cmp(&b.path))
        }
        SortColumn::Created => a.entry.created.cmp(&b.entry.created),
        SortColumn::Accessed => a.entry.accessed.cmp(&b.entry.accessed),
        SortColumn::Owner => {
            let name = |r: &Row| r.entry.uid.map(crate::columns::owner);
            name(a).cmp(&name(b))
        }
        SortColumn::Group => {
            let name = |r: &Row| r.entry.gid.map(crate::columns::group);
            name(a).cmp(&name(b))
        }
        SortColumn::LinkTo => {
            let target = |r: &Row| match &r.entry.kind {
                dc_core::EntryKind::Symlink { target, .. } => Some(target.clone()),
                _ => None,
            };
            target(a).cmp(&target(b))
        }
        SortColumn::State => a.state.cmp(&b.state),
        SortColumn::Plugin(field) => {
            // Files not asked yet wait at the end, either way round.
            match (a.value(field), b.value(field)) {
                (Some(a), Some(b)) => a.cmp_for_sort(b),
                (None, None) => Ordering::Equal,
                (a, b) => return Key::Waiting(a.is_none().cmp(&b.is_none())),
            }
        }
    })
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn flat_view_rows_split_folder_and_name_and_sort_by_folder() {
        let row = |name: &str| {
            Row::new(FileEntry {
                name: name.into(),
                kind: dc_core::EntryKind::File,
                size: 0,
                modified: None,
                accessed: None,
                created: None,
                mode: None,
                uid: None,
                gid: None,
                attributes: None,
            })
        };
        let deep = row("test1234/sub/promises.log");
        assert_eq!(
            (deep.path.as_str(), deep.name.as_str()),
            ("test1234/sub/", "promises.log")
        );
        assert_eq!(row("top.txt").path, "");
        let mut model = PanelModel::default();
        model.replace(vec![
            row("b/x").entry,
            row("top").entry,
            row("A/z").entry,
            row("a/y").entry,
        ]);
        model.set_sort(Sort::default().toggled(SortColumn::Path));
        let order: Vec<_> = (0..model.len())
            .filter_map(|i| model.entry_row(i))
            .map(|r| r.entry.name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(order, ["top", "A/z", "a/y", "b/x"]);
    }

    #[test]
    fn states_sort_the_rows_again() {
        let entry = |name: &str| FileEntry {
            name: name.into(),
            kind: dc_core::EntryKind::File,
            size: 0,
            modified: None,
            accessed: None,
            created: None,
            mode: None,
            uid: None,
            gid: None,
            attributes: None,
        };
        let mut model = PanelModel::default();
        model.replace(vec![entry("a"), entry("b"), entry("c")]);
        model.set_sort(Sort::default().toggled(SortColumn::State));
        let order = |model: &PanelModel| -> String {
            (0..model.len())
                .filter_map(|i| model.entry_row(i))
                .map(|row| row.name.clone())
                .collect()
        };
        assert_eq!(order(&model), "abc");
        model.set_states([2, 2, 1]);
        assert_eq!(order(&model), "cab");
        let revision = model.revision();
        model.set_states([2, 2, 1]);
        assert_eq!(model.revision(), revision);
        assert_eq!(SortColumn::from_key("state"), Some(SortColumn::State));
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use dc_core::EntryKind;

    use super::*;

    fn file(name: &str, size: u64) -> FileEntry {
        FileEntry {
            name: name.into(),
            kind: EntryKind::File,
            size,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(size)),
            accessed: None,
            created: None,
            mode: Some(0o100644),
            uid: None,
            gid: None,
            attributes: None,
        }
    }

    fn dir(name: &str) -> FileEntry {
        FileEntry {
            kind: EntryKind::Dir,
            size: 0,
            ..file(name, 0)
        }
    }

    #[test]
    fn plugin_values_sort_last_for_a_change_and_until_they_are_known() {
        let field = PluginField::new("model", "artist", "");
        let column = SortColumn::Plugin(field);
        assert_eq!(column.key(), "[Plugin(model).artist{}]");
        assert_eq!(SortColumn::from_key(&column.key()), Some(column));
        assert_eq!(SortColumn::from_key("[DC().GETFILENAME{}]"), None);

        let sort = Sort::default().toggled(column);
        let mut model = PanelModel::new(sort, false);
        model.reset(false);
        let files = vec![file("a", 1), file("b", 1), file("c", 1), file("d", 1)];
        model.extend(files.clone());
        let set = |model: &mut PanelModel, name: &str, value: Value| {
            // The index is only a hint.
            let values = vec![(field, value)];
            model.set_values(0, name.as_ref(), &Stamp::of(&file(name, 1)), values);
        };
        set(&mut model, "a", Value::Text("z".into()));
        set(&mut model, "c", Value::Text("B".into()));
        set(&mut model, "d", Value::Empty);
        model.sort_again();
        let names = |model: &PanelModel| -> String {
            (0..model.len())
                .map(|i| model.entry_row(i).unwrap().name.clone())
                .collect()
        };
        assert_eq!(names(&model), "dcab");
        model.set_sort(sort.toggled(column));
        assert_eq!(names(&model), "acdb");

        // A refresh keeps what is still true.
        let mut now = files;
        now[0].size = 2;
        now[2].accessed = Some(SystemTime::now());
        model.replace(now);
        assert_eq!(names(&model), "cdba");
        // Values of the old state come too late.
        set(&mut model, "a", Value::Text("z".into()));
        assert!(
            model
                .entries()
                .iter()
                .all(|r| r.name != "a" || r.values.is_empty())
        );
    }

    #[test]
    fn appended_batches_merge_into_the_same_order_as_a_full_sort() {
        let batches = [
            vec![file("b.txt", 3), dir("zeta"), file(".hidden", 1)],
            vec![file("a.txt", 9), dir("alpha"), file("b.txt2", 3)],
            vec![file("c", 5), file("a.txt0", 1)],
        ];
        for sort in [
            Sort::default().toggled(SortColumn::Name),
            Sort::default().toggled(SortColumn::Size),
            Sort::default().toggled(SortColumn::Ext),
        ] {
            let mut full = PanelModel::new(sort, false);
            full.reset(true);
            full.extend(batches.concat());
            let mut merged = PanelModel::new(sort, false);
            merged.reset(true);
            merged.append(batches[0].clone());
            merged.merge_appended();
            merged.append(batches[1].clone());
            merged.append(batches[2].clone());
            assert!(merged.has_appended());
            assert_eq!(merged.len(), 1 + 2, "appended rows wait for the merge");
            merged.merge_appended();
            assert!(!merged.has_appended());
            assert_eq!(names(&merged), names(&full), "{sort:?}");
        }
    }

    fn names(model: &PanelModel) -> Vec<String> {
        (0..model.len())
            .map(|i| match model.row(i).unwrap() {
                RowRef::Parent => "..".to_owned(),
                RowRef::Entry(row) => row.name.clone(),
            })
            .collect()
    }

    fn model() -> PanelModel {
        let mut model = PanelModel::new(Sort::default(), false);
        model.reset(true);
        model.extend(vec![
            file("b.txt", 30),
            dir("Zdir"),
            file("A.md", 10),
            file(".hidden", 5),
            dir("adir"),
            file("c", 20),
        ]);
        model
    }

    #[test]
    fn calculated_directory_sizes_sort_count_and_survive_a_refresh() {
        let mut model = model();
        model.set_sort(Sort::default().toggled(SortColumn::Size));
        assert!(model.set_dir_size(OsStr::new("adir"), 5));
        assert!(model.set_dir_size(OsStr::new("Zdir"), 500));
        assert!(!model.set_dir_size(OsStr::new("gone"), 1));
        // Size sorts descending; directories stay first.
        assert_eq!(&names(&model)[..3], ["..", "Zdir", "adir"]);
        model.set_selected(1, true);
        model.set_selected(3, true); // b.txt, 30 bytes
        assert_eq!(model.selected_bytes(), 530);
        model.replace(vec![dir("Zdir"), dir("adir"), file("b.txt", 30)]);
        assert_eq!(model.entry_row(1).unwrap().dir_size, Some(500));
        assert_eq!(model.selected_bytes(), 530);
    }

    #[test]
    fn directories_first_names_ignore_case_hidden_left_out() {
        let model = model();
        assert_eq!(names(&model), ["..", "adir", "Zdir", "A.md", "b.txt", "c"]);
    }

    #[test]
    fn sort_by_size_descending_keeps_directories_first() {
        let mut model = model();
        model.set_sort(Sort::default().toggled(SortColumn::Size));
        assert!(model.sort().descending);
        assert_eq!(names(&model), ["..", "Zdir", "adir", "b.txt", "c", "A.md"]);
        model.set_sort(model.sort().toggled(SortColumn::Size));
        assert_eq!(names(&model), ["..", "adir", "Zdir", "A.md", "c", "b.txt"]);
    }

    #[test]
    fn extension_and_stem() {
        let row = Row::new(file("archive.tar.gz", 0));
        assert_eq!((row.stem(), row.ext()), ("archive.tar", "gz"));
        let row = Row::new(file(".bashrc", 0));
        assert_eq!((row.stem(), row.ext()), (".bashrc", ""));
        let row = Row::new(dir("some.dir"));
        assert_eq!((row.stem(), row.ext()), ("some.dir", ""));
    }

    #[test]
    fn cursor_follows_its_entry_across_resort_and_refresh() {
        let mut model = model();
        assert!(model.set_cursor_name(OsStr::new("c")));
        model.set_sort(Sort::default().toggled(SortColumn::Size));
        assert_eq!(model.cursor_row().unwrap().name, "c");
        model.replace(vec![file("c", 20), file("new", 1)]);
        assert_eq!(model.cursor_row().unwrap().name, "c");
    }

    #[test]
    fn deleted_files_are_only_for_git() {
        let mut model = PanelModel::new(Sort::default(), false);
        model.reset(true);
        model.extend(vec![file("a", 1), file("c", 1)]);
        let gone = |names: &[&str]| names.iter().map(|n| (OsString::from(n), false)).collect();
        // "a" is there again.
        model.set_gone(&gone(&["a", "b"]));
        assert_eq!(names(&model), ["..", "a", "b", "c"]);
        assert!(model.set_cursor_name(OsStr::new("b")));
        assert!(model.cursor_row().is_none() && model.targets().is_empty());
        assert_eq!(model.targets_or_gone()[0].name, "b");
        assert_eq!(model.totals().0, 2);
        let revision = model.revision();
        model.set_gone(&gone(&["b"]));
        assert_eq!(model.revision(), revision);

        // Selected with others, those are what an operation gets.
        model.select_all();
        let targets: Vec<_> = model.targets().iter().map(|r| r.name.clone()).collect();
        assert_eq!(targets, ["a", "c"]);
        assert_eq!(
            (model.targets_or_gone().len(), model.selected_there()),
            (3, 2)
        );

        // It stays in a refresh, and under the cursor.
        model.replace(vec![file("a", 1), file("c", 1)]);
        assert_eq!(names(&model), ["..", "a", "b", "c"]);
        assert_eq!(model.cursor_or_gone().unwrap().name, "b");
        // Brought back.
        model.apply_changes(vec![file("b", 5)], &[]);
        assert_eq!(model.cursor_row().unwrap().entry.size, 5);
        model.set_gone(&gone(&["b"]));
        assert!(!model.cursor_row().unwrap().gone);
        // Its deletion was committed.
        model.set_gone(&gone(&["d"]));
        model.select_all();
        model.set_gone(&gone(&[]));
        assert_eq!((names(&model).len(), model.selected_count()), (4, 3));
    }

    #[test]
    fn removed_cursor_entry_keeps_the_row_position() {
        let mut model = model();
        model.set_cursor_name(OsStr::new("b.txt"));
        let row = model.cursor();
        model.apply_changes(vec![file("d", 1)], &["b.txt".into()]);
        assert_eq!(model.cursor(), row);
        assert_eq!(names(&model), ["..", "adir", "Zdir", "A.md", "c", "d"]);
    }

    #[test]
    fn selection_by_name_survives_refresh_and_never_holds_parent() {
        let mut model = model();
        model.set_selected(0, true);
        assert_eq!(model.selected_count(), 0);
        model.select_mask(&MaskList::new("*.txt;*.md"), true, false);
        assert_eq!(model.selected_count(), 2);
        assert_eq!(model.selected_bytes(), 40);
        model.replace(vec![file("b.txt", 1), file("c", 2)]);
        assert_eq!(model.selected_count(), 1);
        let targets: Vec<_> = model.targets().iter().map(|r| r.name.clone()).collect();
        assert_eq!(targets, ["b.txt"]);
    }

    #[test]
    fn targets_fall_back_to_cursor_but_not_parent() {
        let mut model = model();
        model.set_cursor(0);
        assert!(model.targets().is_empty());
        model.set_cursor(1);
        assert_eq!(model.targets()[0].name, "adir");
    }

    #[test]
    fn invert_and_ranges() {
        let mut model = model();
        model.select_range(5, 1, true);
        assert_eq!(model.selected_count(), 5);
        model.invert_selection();
        assert_eq!(model.selected_count(), 0);
        model.set_selected(3, true);
        model.invert_selection();
        let selected: Vec<_> = model.targets().iter().map(|r| r.name.clone()).collect();
        assert_eq!(selected, ["adir", "Zdir", "b.txt", "c"]);
    }

    #[test]
    fn extension_marking() {
        let mut model = model();
        model.set_cursor_name(OsStr::new("c"));
        model.select_cursor_extension(true);
        let names: Vec<_> = model.targets().iter().map(|r| r.name.clone()).collect();
        assert_eq!(names, ["c"]);
        model.set_cursor_name(OsStr::new("b.txt"));
        model.select_cursor_extension(true);
        assert_eq!(model.selected_count(), 2);
    }

    #[test]
    fn hidden_and_filter() {
        let mut model = model();
        model.set_show_hidden(true);
        assert!(names(&model).contains(&".hidden".to_owned()));
        let mut q = QuickSearch::default();
        // Upstream's default: the name starts with the text; folders too.
        model.set_filter(Some("a"), &q);
        assert_eq!(names(&model), ["..", "adir", "A.md"]);
        model.set_filter(Some("md"), &q);
        assert_eq!(names(&model), [".."]);
        q.match_beginning = false;
        q.items = QuickItems::Files;
        model.set_filter(Some("md"), &q);
        assert_eq!(names(&model), ["..", "adir", "Zdir", "A.md"]);
        model.set_filter(Some("b;c"), &q);
        assert_eq!(names(&model), ["..", "adir", "Zdir", "b.txt", "c"]);
        model.set_filter(None, &q);
        assert_eq!(model.len(), 7);
    }

    #[test]
    fn ignore_list_hides_entries_and_their_selection() {
        let mut model = model();
        model.select_all();
        let list = std::sync::Arc::new(dc_core::IgnoreList::new(&["*.txt", "adir/", "/w/c"]));
        model.set_ignore(Some(list.clone()), Some("/w".into()));
        assert_eq!(names(&model), ["..", "Zdir", "A.md"]);
        assert_eq!(
            model.selected_names().count(),
            2,
            "only shown ones stay selected"
        );
        // Elsewhere the absolute line does not match.
        model.set_ignore(Some(list), Some("/v".into()));
        assert_eq!(names(&model), ["..", "Zdir", "A.md", "c"]);
        model.set_ignore(None, None);
        assert_eq!(names(&model), ["..", "adir", "Zdir", "A.md", "b.txt", "c"]);
    }

    #[test]
    fn quick_search_wraps_and_ignores_case() {
        let model = model();
        let q = QuickSearch::default();
        assert_eq!(model.find("a", 0, true, &q), Some(1));
        assert_eq!(model.find("a", 2, true, &q), Some(3));
        assert_eq!(model.find("a", 4, true, &q), Some(1));
        assert_eq!(model.find("A", 0, false, &q), Some(3));
        assert_eq!(model.find("*txt", 0, true, &q), Some(4));
        assert_eq!(model.find("q", 0, true, &q), None);
        let files = QuickSearch {
            items: QuickItems::Files,
            ..q
        };
        assert_eq!(model.find("a", 0, true, &files), Some(3), "folders skipped");
        let case = QuickSearch {
            case_sensitive: true,
            ..q
        };
        assert_eq!(model.find("A", 0, true, &case), Some(3));
    }

    #[test]
    fn comments_reach_rows_present_and_later() {
        let mut model = model();
        model.set_comments(
            [
                ("adir".into(), "a dir".into()),
                ("new.txt".into(), "late".into()),
            ]
            .into_iter()
            .collect(),
        );
        let comment = |m: &PanelModel, name: &str| {
            m.entries
                .iter()
                .find(|r| r.entry.name == name)
                .and_then(|r| r.comment.as_deref().map(str::to_owned))
        };
        assert_eq!(comment(&model, "adir").as_deref(), Some("a dir"));
        model.apply_changes(vec![file("new.txt", 1)], &[]);
        assert_eq!(comment(&model, "new.txt").as_deref(), Some("late"));
        model.reset(true);
        model.extend(vec![file("new.txt", 1)]);
        assert_eq!(
            comment(&model, "new.txt"),
            None,
            "a new folder starts empty"
        );
    }

    #[test]
    fn saved_and_same_named_selections() {
        let mut model = PanelModel::new(Sort::default(), false);
        model.reset(false);
        model.extend(vec![
            dir("A"),
            file("a.txt", 1),
            file("A.jpg", 2),
            file("b/a.txt", 3),
            file("b/c.txt", 4),
            file("ab.txt", 5),
        ]);
        let selected = |model: &PanelModel| {
            let mut names: Vec<String> = model
                .selected_in_order()
                .map(|name| name.to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        assert!(model.set_cursor_name(OsStr::new("a.txt")));
        model.select_same_name(false, true);
        assert_eq!(selected(&model), ["A.jpg", "a.txt", "b/a.txt"]);
        model.select_same_name(true, false);
        assert_eq!(selected(&model), ["A.jpg"]);
        assert!(model.set_cursor_name(OsStr::new("b/c.txt")));
        model.select_same_folder(true);
        assert_eq!(selected(&model), ["A.jpg", "b/a.txt", "b/c.txt"]);
        let names = ["ab.txt", "gone"].map(OsString::from).into_iter().collect();
        model.select_names(&names);
        assert_eq!(selected(&model), ["ab.txt"]);
        let (first, last) = model.file_rows().unwrap();
        assert_eq!((first, last), (1, 5));
    }

    #[test]
    fn numbers_and_folders_in_order() {
        assert_eq!(natural_order("a2", "a10"), Ordering::Less);
        assert_eq!(natural_order("a02b", "a2a"), Ordering::Greater);
        assert_eq!(natural_order("a", "a1"), Ordering::Less);
        assert_eq!(natural_order("é9", "é10"), Ordering::Less);
        let long = "9".repeat(60);
        assert_eq!(natural_order(&long, &format!("1{long}")), Ordering::Less);

        let mut model = PanelModel::new(Sort::default(), false);
        model.reset(false);
        let files = [file("f10", 1), file("F2", 3), file("f1", 2)];
        model.extend(files.into_iter().chain([dir("f3"), dir("a")]).collect());
        let order = |model: &PanelModel| -> Vec<String> {
            (0..model.len())
                .map(|row| model.entry_row(row).unwrap().name.clone())
                .collect()
        };
        assert_eq!(order(&model), ["a", "f3", "f1", "f10", "F2"]);
        let natural = SortRules {
            natural: true,
            ..SortRules::default()
        };
        model.set_rules(natural);
        assert_eq!(order(&model), ["a", "f3", "f1", "F2", "f10"]);
        model.set_rules(SortRules {
            folders: FolderSorting::LikeFiles,
            ..natural
        });
        assert_eq!(order(&model), ["a", "f1", "F2", "f3", "f10"]);
        // Folders by name whatever the column and the direction.
        model.set_rules(SortRules {
            folders: FolderSorting::ByNameFirst,
            ..natural
        });
        model.set_sort(Sort {
            column: SortColumn::Size,
            descending: true,
            ..Sort::default()
        });
        assert_eq!(order(&model), ["a", "f3", "F2", "f1", "f10"]);
        model.set_rules(SortRules {
            case_sensitive: true,
            ..SortRules::default()
        });
        model.set_sort(Sort::default());
        assert_eq!(order(&model), ["a", "f3", "F2", "f1", "f10"]);
    }

    #[test]
    fn several_columns() {
        let mut model = PanelModel::new(Sort::default(), false);
        model.extend(vec![
            file("b.txt", 1),
            file("a.txt", 2),
            file("c.rs", 1),
            file("d.rs", 2),
        ]);
        let names = |model: &PanelModel| -> Vec<String> {
            (0..model.len())
                .filter_map(|i| {
                    Some(
                        model.entries()[model.entry_index(i)?]
                            .entry
                            .name
                            .to_string_lossy()
                            .into_owned(),
                    )
                })
                .collect()
        };
        let sort = Sort::default()
            .toggled(SortColumn::Ext)
            .also(SortColumn::Size);
        model.set_sort(sort);
        assert_eq!(names(&model), ["d.rs", "c.rs", "a.txt", "b.txt"]);
        // Again: the other way round, in the same place.
        let sort = sort.also(SortColumn::Size);
        model.set_sort(sort);
        assert_eq!(names(&model), ["c.rs", "d.rs", "b.txt", "a.txt"]);
        assert_eq!(
            (sort.mark(SortColumn::Ext), sort.mark(SortColumn::Size)),
            (" ▲1".into(), " ▲2".into())
        );
        // As saved.
        let sort = sort.also(SortColumn::Modified);
        assert_eq!(sort.key(), "ext > size > -date");
        assert_eq!(Sort::from_key(&sort.key(), sort.descending), Some(sort));
        assert_eq!(Sort::from_key("nope > size", false), None);
        // A plain click starts over.
        assert_eq!(sort.toggled(SortColumn::Name).key(), "name");
    }
}
