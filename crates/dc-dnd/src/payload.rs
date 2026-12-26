// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

use std::{path::PathBuf, sync::Arc};

use uuid::Uuid;

use crate::promise::FilePromise;

/// One dragged item.
#[derive(Clone)]
pub enum DragItem {
    /// An existing local file or directory (absolute path).
    Path(PathBuf),
    /// A virtual file (archive or remote entry), written only when a target
    /// needs it; never offered as a path that does not exist (ADR-000004).
    Promise(Arc<dyn FilePromise>),
}

impl DragItem {
    /// The file name the target sees.
    pub fn name(&self) -> String {
        match self {
            Self::Path(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned()),
            Self::Promise(promise) => promise.name().to_owned(),
        }
    }

    pub fn is_promise(&self) -> bool {
        matches!(self, Self::Promise(_))
    }
}

impl std::fmt::Debug for DragItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(path) => f.debug_tuple("Path").field(path).finish(),
            Self::Promise(promise) => f.debug_tuple("Promise").field(&promise.name()).finish(),
        }
    }
}

impl PartialEq for DragItem {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Path(a), Self::Path(b)) => a == b,
            (Self::Promise(a), Self::Promise(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for DragItem {}

/// What is being dragged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragPayload {
    /// Identifies this drag; in-app drop targets use it to find the payload.
    pub session_id: Uuid,
    pub items: Vec<DragItem>,
}

impl DragPayload {
    /// A payload of items with a fresh session id.
    pub fn new(items: impl IntoIterator<Item = DragItem>) -> Self {
        Self {
            session_id: Uuid::new_v4(),
            items: items.into_iter().collect(),
        }
    }

    /// A payload of local paths with a fresh session id.
    pub fn from_paths(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        Self::new(paths.into_iter().map(DragItem::Path))
    }

    pub fn has_promises(&self) -> bool {
        self.items.iter().any(DragItem::is_promise)
    }

    /// The local paths, skipping promises.
    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.items.iter().filter_map(|item| match item {
            DragItem::Path(path) => Some(path),
            DragItem::Promise(_) => None,
        })
    }
}
