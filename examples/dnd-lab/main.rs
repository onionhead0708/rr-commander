// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cargo run --example dnd-lab [DIR]`

fn main() -> anyhow::Result<()> {
    dnd_lab::run(std::env::args_os().nth(1).map(Into::into))
}
