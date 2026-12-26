// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Operation options (upstream `ufilesourceoperationoptions.pas`), with the
//! upstream defaults (`doublecmd/src/uglobs.pas:2133`).

/// What to do when a target file exists (`TFileSourceOperationOptionFileExists`).
/// Append and resume are only offered in the question.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileExists {
    /// Ask each time (default).
    #[default]
    Ask,
    /// Skip.
    Skip,
    /// Overwrite.
    Overwrite,
    /// Overwrite if the target is older than the source.
    OverwriteOlder,
    /// Overwrite if the target is smaller than the source.
    OverwriteSmaller,
    /// Overwrite if the target is larger than the source.
    OverwriteLarger,
    /// Copy under a free "copy" name.
    AutoRenameSource,
    /// Rename the existing target to a free "copy" name first.
    AutoRenameTarget,
}

/// What to do when a target directory exists
/// (`TFileSourceOperationOptionDirectoryExists`; delete is never offered
/// by upstream copy/move).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DirExists {
    /// Ask each time (default).
    #[default]
    Ask,
    /// Skip the directory.
    Skip,
    /// Merge into it.
    CopyInto,
}

/// Whether to copy symlinks or what they point to
/// (`TFileSourceOperationOptionSymLink`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Symlinks {
    /// Ask for each link (upstream default).
    #[default]
    Ask,
    /// Copy what the link points to.
    Follow,
    /// Copy the link itself.
    DontFollow,
}

/// When a property cannot be set on a copy
/// (`TFileSourceOperationOptionSetPropertyError`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PropertyErrors {
    /// Ask (upstream default).
    #[default]
    Ask,
    /// Stop setting that property.
    DontSet,
    /// Ignore all such errors.
    Ignore,
}

/// Naming scheme for "copy" names (upstream `tDuplicatedRename`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DuplicateRename {
    /// `Copy (1) name.ext` (upstream default).
    #[default]
    LegacyWithCopy,
    /// `name (2).ext`.
    LikeWindows7,
    /// `name(2).ext`.
    LikeTotalCommander,
}

/// Which properties a copy carries over (upstream `TCopyAttributesOptions`;
/// defaults as upstream `uglobs.pas`: `gOperationOptionCopy*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyAttributes {
    /// Mode bits (upstream `caoCopyAttributes`; default on).
    pub mode: bool,
    /// Modification and access times (`caoCopyTime`; default on).
    pub times: bool,
    /// Owner and group (`caoCopyOwnership`; default off: only root can give
    /// a file away).
    pub ownership: bool,
    /// Extended attributes, which also carry POSIX ACLs on Linux
    /// (`caoCopyXattributes`; default on).
    pub xattrs: bool,
}

impl Default for CopyAttributes {
    fn default() -> Self {
        Self {
            mode: true,
            times: true,
            ownership: false,
            xattrs: true,
        }
    }
}

impl CopyAttributes {
    /// Whether `property` is copied.
    pub fn get(&self, property: Property) -> bool {
        match property {
            Property::Mode => self.mode,
            Property::Times => self.times,
            Property::Ownership => self.ownership,
            Property::Xattrs => self.xattrs,
        }
    }

    /// Turns copying `property` on or off.
    pub fn set(&mut self, property: Property, on: bool) {
        match property {
            Property::Mode => self.mode = on,
            Property::Times => self.times = on,
            Property::Ownership => self.ownership = on,
            Property::Xattrs => self.xattrs = on,
        }
    }
}

/// One property of [`CopyAttributes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Property {
    /// Mode bits.
    Mode,
    /// Times.
    Times,
    /// Owner and group.
    Ownership,
    /// Extended attributes.
    Xattrs,
}
