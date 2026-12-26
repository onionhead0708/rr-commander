// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Most-recent-first lists: the directory history (`cm_DirHistory`,
//! upstream `glsDirHistory`, `doublecmd/src/fmain.pas:4950`) and the
//! command line history (`cm_ShowCmdLineHistory`, upstream
//! `InsertFirstItem`, `doublecmd/src/udcutils.pas:1009`).

use gpui::{App, BorrowAppContext as _, Global};

/// What was typed in dialogs and windows, shared by all of them. The
/// folders and commands are the workspace's.
#[derive(Default)]
pub struct Typed(pub dc_config::Histories);

impl Global for Typed {}

impl Typed {
    /// The lists as they are now.
    pub fn get(cx: &App) -> dc_config::Histories {
        cx.try_global::<Self>()
            .map(|typed| typed.0.clone())
            .unwrap_or_default()
    }

    /// Puts `text` first in the list `which` gives. Upstream
    /// `InsertFirstItem`: empty text is not kept.
    pub fn add(
        which: impl FnOnce(&mut dc_config::Histories) -> &mut Vec<String>,
        text: &str,
        cx: &mut App,
    ) {
        if text.is_empty() {
            return;
        }
        cx.default_global::<Self>();
        cx.update_global::<Self, _>(|typed, _| {
            let list = which(&mut typed.0);
            remember(list, text.to_owned());
            list.truncate(dc_config::history::KEPT);
        });
    }
}

/// Upstream trims the list to 256 entries (`fmain.pas:4950`).
pub const MAX_ENTRIES: usize = 256;

/// How many directories the popup shows (upstream `gDirHistoryCount`).
pub const MENU_ENTRIES: usize = 30;

/// Puts `item` first: moved there when it is already in the list
/// (compared exactly), inserted otherwise; the oldest entry beyond
/// [`MAX_ENTRIES`] is dropped.
pub fn remember<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if let Some(index) = list.iter().position(|entry| *entry == item) {
        let entry = list.remove(index);
        list.insert(0, entry);
    } else {
        list.insert(0, item);
        list.truncate(MAX_ENTRIES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_items_go_first() {
        let mut list = vec!["b", "c"];
        remember(&mut list, "a");
        assert_eq!(list, ["a", "b", "c"]);
    }

    #[test]
    fn known_items_move_to_the_front() {
        let mut list = vec!["a", "b", "c"];
        remember(&mut list, "c");
        assert_eq!(list, ["c", "a", "b"]);
        remember(&mut list, "c");
        assert_eq!(list, ["c", "a", "b"]);
    }

    #[test]
    fn comparison_is_case_sensitive() {
        let mut list = vec!["ls"];
        remember(&mut list, "LS");
        assert_eq!(list, ["LS", "ls"]);
    }

    #[test]
    fn the_oldest_entry_drops_out() {
        let mut list: Vec<usize> = (0..MAX_ENTRIES).collect();
        remember(&mut list, 999);
        assert_eq!(list.len(), MAX_ENTRIES);
        assert_eq!(list[0], 999);
        assert_eq!(*list.last().unwrap(), MAX_ENTRIES - 2);
    }
}
