// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `dblcmdr [--import-doublecmd[=DIR]] [LEFT_DIR [RIGHT_DIR]]`

// No console window beside the released program.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    // First: plugins run in this program started again (ADR-000068).
    dc_plugins::host::run_if_requested();
    dc_ui::run(dc_ui::Options::parse(std::env::args_os().skip(1))?)
}
