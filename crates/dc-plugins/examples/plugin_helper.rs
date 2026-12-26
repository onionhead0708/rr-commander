// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The helper process of the tests. Started as
//! `plugin_helper PLUGIN CONFIG_DIR ARCHIVE` it lists the archive, with
//! itself as helper, as the app does.

use std::path::PathBuf;

use dc_plugins::{WcxFileSource, WcxPlugin};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    dc_plugins::host::run_if_requested();
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    let [plugin, config_dir, archive] = &args[..] else {
        return Err("usage: plugin_helper PLUGIN CONFIG_DIR ARCHIVE".into());
    };
    let plugin = WcxPlugin::new(plugin.clone(), config_dir.clone());
    for item in WcxFileSource::open(plugin, archive)?.index()?.items() {
        println!("{}", item.path);
    }
    Ok(())
}
