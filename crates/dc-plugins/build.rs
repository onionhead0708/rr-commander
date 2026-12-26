// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Gives the helper program of the tests the app's Windows manifest, for the
//! code page that plugins see.

use std::{env, fs, path::Path};

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/gpui-pre/resources/windows/gpui.manifest.xml");
    println!("cargo::rerun-if-changed={}", manifest.display());
    let file = Path::new(&env::var("OUT_DIR").unwrap()).join("helper.rc");
    fs::write(
        &file,
        format!("1 24 {:?}\n", manifest.display().to_string()),
    )
    .unwrap();
    embed_resource::compile_for_examples(&file, embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
