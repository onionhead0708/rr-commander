// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Multi-rename presets and options (upstream `TMultiRenamePreset`,
//! `doublecmd/src/fmultirename.pas`, kept in `doublecmd.xml` under
//! `MultiRenamePresets`; options `gMulRen*` of `uglobs.pas` under
//! `Operations/MultiRename`).
//!
//! Upstream keeps "[The last used]" as a preset with a GUID name at the
//! top of the list; here it is [`MultiRename::last_used`], apart from the
//! named presets.

use serde::{Deserialize, Serialize};

/// One saved form (upstream `TMultiRenamePreset`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct RenamePreset {
    /// Shown in the list; compared without case (upstream `Find` uses
    /// `SameText` via `CompareText`).
    pub name: String,
    /// Name mask.
    pub name_mask: String,
    /// Extension mask.
    pub ext_mask: String,
    /// Name style, upstream's index (`dc_core::rename::Style::ALL`).
    pub name_style: usize,
    /// Extension style.
    pub ext_style: usize,
    /// Find text.
    pub find: String,
    /// Replace text.
    pub replace: String,
    /// Find/replace in the extension too (`RepExt`).
    pub include_ext: bool,
    /// Regular expression.
    pub regex: bool,
    /// `$1` substitutions.
    pub use_substitutions: bool,
    /// Match case.
    pub case_sensitive: bool,
    /// First match only.
    pub only_first: bool,
    /// Counter start, as typed.
    pub counter_start: String,
    /// Counter step, as typed.
    pub counter_step: String,
    /// Counter digits, 1 to 10 (upstream stores the list index, 0 for
    /// "01").
    pub counter_width: usize,
    /// Write a rename log.
    pub log: bool,
    /// The log file (may hold `$DC_CONFIG_PATH`-style variables).
    pub log_file: String,
    /// Append to the log.
    pub log_append: bool,
}

impl Default for RenamePreset {
    /// Upstream `LoadPresetsXml` defaults.
    fn default() -> Self {
        Self {
            name: String::new(),
            name_mask: "[N]".into(),
            ext_mask: "[E]".into(),
            name_style: 0,
            ext_style: 0,
            find: String::new(),
            replace: String::new(),
            include_ext: true,
            regex: false,
            use_substitutions: false,
            case_sensitive: false,
            only_first: false,
            counter_start: "1".into(),
            counter_step: "1".into(),
            counter_width: 1,
            log: false,
            log_file: String::new(),
            log_append: false,
        }
    }
}

impl RenamePreset {
    /// The same form, ignoring the name.
    pub fn same_form(&self, other: &Self) -> bool {
        Self {
            name: String::new(),
            ..self.clone()
        } == Self {
            name: String::new(),
            ..other.clone()
        }
    }
}

/// What the window shows when it opens (upstream
/// `TMulRenLaunchBehavior`, in its order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LaunchBehavior {
    /// The last used masks (`mrlbLastMaskUnderLastOne`).
    #[default]
    LastUsed,
    /// The last loaded preset (`mrlbLastPreset`).
    LastPreset,
    /// Fresh masks (`mrlbFreshNew`).
    Fresh,
}

/// Leaving a changed preset (upstream `TMulRenExitModifiedPreset`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExitModified {
    /// Keep the changes only as "last used" (`mrempIgnoreSaveLast`).
    #[default]
    Ignore,
    /// Ask whether to save (`mrempPromptUser`).
    Ask,
    /// Save the preset without asking (`mrempSaveAutomatically`).
    Save,
}

/// Where the log goes (upstream `TMulRenSaveRenamingLog`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LogMode {
    /// Each preset has its own log settings (`mrsrlPerPreset`).
    #[default]
    PerPreset,
    /// Always append to [`MultiRename::log_file`] (`mrsrlAppendSameLog`).
    AppendSame,
}

macro_rules! from_upstream {
    ($t:ty, [$($v:ident),+]) => {
        impl $t {
            /// From upstream's number; unknown numbers give the default.
            pub fn from_upstream(n: i64) -> Self {
                [$(Self::$v),+]
                    .get(usize::try_from(n).unwrap_or(usize::MAX))
                    .copied()
                    .unwrap_or_default()
            }
        }
    };
}
from_upstream!(LaunchBehavior, [LastUsed, LastPreset, Fresh]);
from_upstream!(ExitModified, [Ignore, Ask, Save]);
from_upstream!(LogMode, [PerPreset, AppendSame]);

/// Multi-rename settings and presets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct MultiRename {
    /// What the window shows when it opens.
    pub launch: LaunchBehavior,
    /// Leaving a changed preset.
    pub exit_modified: ExitModified,
    /// Where the log goes.
    pub log_mode: LogMode,
    /// The shared log file of [`LogMode::AppendSame`].
    pub log_file: String,
    /// The shared log goes in a folder per day.
    pub daily_log_dir: bool,
    /// Log old names with their full path.
    pub full_path_in_log: bool,
    /// Put in place of `/` from `[A]` and variables.
    pub invalid_char: String,
    /// The preset loaded last; empty for "last used".
    pub last_preset: String,
    /// The form as it was when the window last closed.
    pub last_used: Option<RenamePreset>,
    /// Named presets, in the user's order.
    pub presets: Vec<RenamePreset>,
}

impl Default for MultiRename {
    /// Upstream `SetDefaultConfigGlobs`.
    fn default() -> Self {
        Self {
            launch: LaunchBehavior::LastUsed,
            exit_modified: ExitModified::Ignore,
            log_mode: LogMode::PerPreset,
            log_file: "$DC_CONFIG_PATH/multirename.log".into(),
            daily_log_dir: false,
            full_path_in_log: false,
            invalid_char: ".".into(),
            last_preset: String::new(),
            last_used: None,
            presets: Vec::new(),
        }
    }
}

impl MultiRename {
    /// The index of the preset called `name`, without case.
    pub fn find(&self, name: &str) -> Option<usize> {
        let lower = name.to_lowercase();
        self.presets
            .iter()
            .position(|p| p.name.to_lowercase() == lower)
    }

    /// Stores `preset` under its name: replaces the one of that name,
    /// else adds it at the end (upstream `SavePreset`). Its index.
    pub fn save(&mut self, preset: RenamePreset) -> usize {
        match self.find(&preset.name) {
            Some(index) => {
                self.presets[index] = preset;
                index
            }
            None => {
                self.presets.push(preset);
                self.presets.len() - 1
            }
        }
    }

    /// Renames preset `index` to `new_name`; another preset of that name
    /// is replaced (upstream `cm_RenamePreset` after "yes"). The renamed
    /// preset's new index.
    pub fn rename(&mut self, index: usize, new_name: &str) -> usize {
        let mut index = index;
        if let Some(other) = self.find(new_name)
            && other != index
        {
            self.presets.remove(other);
            if other < index {
                index -= 1;
            }
        }
        if let Some(preset) = self.presets.get_mut(index) {
            preset.name = new_name.to_owned();
        }
        index
    }

    /// The shared log file of [`LogMode::AppendSame`], unexpanded:
    /// with a `$DC_TODAYSDATE` folder when [`Self::daily_log_dir`]
    /// (upstream `SetOutputGlobalRenameLogFilename`).
    pub fn shared_log_file(&self) -> String {
        if !self.daily_log_dir {
            return self.log_file.clone();
        }
        match self.log_file.rsplit_once('/') {
            Some((dir, name)) => format!("{dir}/$DC_TODAYSDATE/{name}"),
            None => format!("$DC_TODAYSDATE/{}", self.log_file),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> RenamePreset {
        RenamePreset {
            name: name.into(),
            ..RenamePreset::default()
        }
    }

    #[test]
    fn save_rename_and_find_ignore_case() {
        let mut m = MultiRename::default();
        assert_eq!(m.save(named("Photos")), 0);
        assert_eq!(m.save(named("Music")), 1);
        let replaced = RenamePreset {
            name_mask: "[N]_x".into(),
            ..named("PHOTOS")
        };
        assert_eq!(m.save(replaced), 0);
        assert_eq!(m.presets.len(), 2);
        assert_eq!(m.presets[0].name_mask, "[N]_x");
        assert_eq!(m.find("music"), Some(1));
        // A case-only rename keeps the preset.
        assert_eq!(m.rename(1, "MUSIC"), 1);
        assert_eq!(m.presets[1].name, "MUSIC");
        // Renaming onto another name replaces that preset.
        assert_eq!(m.rename(1, "photos"), 0);
        assert_eq!(m.presets.len(), 1);
        assert_eq!(m.presets[0].name, "photos");
        assert_eq!(m.presets[0].name_mask, "[N]");
        assert!(named("a").same_form(&named("b")));
    }

    #[test]
    fn shared_log_file_and_upstream_numbers() {
        let mut m = MultiRename::default();
        assert_eq!(m.shared_log_file(), "$DC_CONFIG_PATH/multirename.log");
        m.daily_log_dir = true;
        assert_eq!(
            m.shared_log_file(),
            "$DC_CONFIG_PATH/$DC_TODAYSDATE/multirename.log"
        );
        assert_eq!(LaunchBehavior::from_upstream(2), LaunchBehavior::Fresh);
        assert_eq!(ExitModified::from_upstream(1), ExitModified::Ask);
        assert_eq!(LogMode::from_upstream(7), LogMode::PerPreset);
    }
}
