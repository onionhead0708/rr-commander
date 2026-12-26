// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Drag payloads, data formats and file promises.
//!
//! UI-independent: this crate decides *what* a drag offers and encodes it.
//! The UI hands [`DragSource::mime_types`] and [`DragSource::write`] to the
//! platform drag API (`gpui::Window::start_platform_drag` in our GPUI fork).
//! See PLAN.md §5.

pub mod formats;
pub mod icon;
mod payload;
#[cfg(target_os = "linux")]
pub mod portal;
pub mod promise;
mod source;

pub use icon::DragImage;
pub use payload::{DragItem, DragPayload};
pub use promise::{Cancel, FilePromise, PromiseEvent, Staging};
pub use source::{DragSource, DragSourceOptions};
