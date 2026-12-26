// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Embeds the toolbar icons of `assets/dctheme` (see its README): writes
//! `dctheme.rs` with one `(name, size, bytes)` entry per file; size 0 is
//! the SVG. Also gives the About dialog the commit and the compiler.

use std::{env, fmt::Write as _, fs, path::Path, process::Command};

/// The first line a program prints; empty if it fails (no git, no
/// repository).
fn first_line(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| text.lines().next().map(str::to_owned))
        .unwrap_or_default()
}

/// `DBLCMDR_COMMIT`, `DBLCMDR_COMMIT_DATE`, `DBLCMDR_RUSTC` for `about.rs`.
fn build_facts() {
    // Changes with every commit and checkout. A missing file would build
    // this crate again each time.
    let log = first_line("git", &["rev-parse", "--git-path", "logs/HEAD"]);
    if !log.is_empty() && Path::new(&log).exists() {
        println!("cargo::rerun-if-changed={log}");
    }
    let git = |format| first_line("git", &["log", "-1", "--date=short", format]);
    println!("cargo::rustc-env=DBLCMDR_COMMIT={}", git("--format=%h"));
    println!(
        "cargo::rustc-env=DBLCMDR_COMMIT_DATE={}",
        git("--format=%cd")
    );
    // "rustc 1.99.1 (58cf8f9c3 2026-10-13)"
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let rustc = first_line(&rustc, &["--version"]);
    let version = rustc.split_whitespace().nth(1).unwrap_or_default();
    println!("cargo::rustc-env=DBLCMDR_RUSTC={version}");
}

/// The icon and the facts that Explorer shows of the Windows program. GPUI
/// takes its windows' icon from there too: number 1. The manifest is GPUI's
/// (`vendor/patches/0012`).
fn windows_resources() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon/dblcmdr.ico");
    println!("cargo::rerun-if-changed={}", icon.display());
    let version = env!("CARGO_PKG_VERSION");
    let numbers = format!("{},0", version.replace('.', ","));
    let mut text = format!(
        "1 ICON {:?}\n1 VERSIONINFO\nFILEVERSION {numbers}\nPRODUCTVERSION {numbers}\nBEGIN\n",
        icon.display().to_string()
    );
    text.push_str("BLOCK \"StringFileInfo\"\nBEGIN\nBLOCK \"040904B0\"\nBEGIN\n");
    for (name, value) in [
        ("FileDescription", "RR Commander"),
        ("ProductName", "RR Commander"),
        ("OriginalFilename", "dblcmdr.exe"),
        ("FileVersion", version),
        ("ProductVersion", version),
        ("LegalCopyright", "(C) 2026 Raymond Chiu, GPL-3.0-or-later"),
    ] {
        writeln!(text, "VALUE {name:?}, {value:?}").unwrap();
    }
    text.push_str("END\nEND\nBLOCK \"VarFileInfo\"\nBEGIN\n");
    text.push_str("VALUE \"Translation\", 0x409, 1200\nEND\nEND\n");
    let file = Path::new(&env::var("OUT_DIR").unwrap()).join("dblcmdr.rc");
    fs::write(&file, text).unwrap();
    embed_resource::compile(&file, embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    build_facts();
    windows_resources();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/dctheme");
    println!("cargo::rerun-if-changed={}", root.display());
    let mut entries = Vec::new();
    for (dir, size, ext) in [("16", 16, "png"), ("32", 32, "png"), ("scalable", 0, "svg")] {
        let dir = root.join(dir);
        let Ok(files) = fs::read_dir(&dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some(ext) {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            entries.push((name.to_owned(), size, path.display().to_string()));
        }
    }
    entries.sort();
    let mut out = String::from("/// `(name, size, bytes)`; size 0 is an SVG.\n");
    out.push_str("pub const DCTHEME: &[(&str, u32, &[u8])] = &[\n");
    for (name, size, path) in entries {
        writeln!(out, "    ({name:?}, {size}, include_bytes!({path:?})),").unwrap();
    }
    out.push_str("];\n");
    let dest = Path::new(&env::var("OUT_DIR").unwrap()).join("dctheme.rs");
    fs::write(dest, out).unwrap();
}
