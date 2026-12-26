// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The helper's side of the calls to a content plugin.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use crate::{
    wdx::{
        abi::FT_FIELDEMPTY,
        buffer::{Piece, ValueBuffer},
        decode::Decoder,
        lua::Script,
        module::{FileName, Module},
        wire::{WdxCall, WdxInfo, WdxReply},
    },
    wire::{Failure, RawText},
};

/// Parts of a full text are collected up to this many bytes,
const TEXT_LEN: usize = 32 * 1024;
/// or for this long.
const TEXT_TIME: Duration = Duration::from_millis(50);
/// No message has more of a text, in bytes.
const MAX_PART: usize = 1024 * 1024;

/// Serves one plugin once it is loaded.
#[derive(Default)]
pub struct Server {
    plugin: Option<Plugin>,
    reader: Option<Reader>,
}

/// What was loaded: a library or a script.
enum Plugin {
    Library(Module),
    Script(Script),
}

impl Plugin {
    fn load(path: &Path, config_dir: &Path) -> Result<Self, Failure> {
        let extension = path.extension().unwrap_or_default();
        // As upstream decides (`TWDXModuleList.Load`).
        if extension.eq_ignore_ascii_case("lua") {
            Script::load(path, config_dir).map(Self::Script)
        } else {
            Module::load(path, config_dir).map(Self::Library)
        }
    }

    fn info(&self) -> &WdxInfo {
        match self {
            Self::Library(module) => module.info(),
            Self::Script(script) => script.info(),
        }
    }

    fn close_text(&self, path: &RawText, name: &FileName, field: i32) {
        match self {
            Self::Library(module) => module.close_text(path, name, field),
            Self::Script(script) => script.close_text(path, field),
        }
    }
}

/// A full text that is being read.
struct Reader {
    path: RawText,
    name: FileName,
    field: i32,
    /// In bytes.
    offset: i32,
    decoder: Decoder,
    /// What was read, of which `sent` bytes are with the app already.
    text: String,
    sent: usize,
    ended: bool,
}

impl Reader {
    fn new(path: RawText, field: i32) -> Self {
        Self {
            name: FileName::new(&path),
            path,
            field,
            offset: 0,
            decoder: Decoder::default(),
            text: String::new(),
            sent: 0,
            ended: false,
        }
    }

    fn close(&self, plugin: &Plugin) {
        // Otherwise the plugin has opened nothing.
        if self.offset > 0 && !self.ended {
            plugin.close_text(&self.path, &self.name, self.field);
        }
    }

    /// The next piece, and whether the plugin has closed the file itself;
    /// `None` if it was cancelled.
    fn piece(
        &self,
        plugin: &Plugin,
        buffer: &mut ValueBuffer,
    ) -> Result<Option<(Option<Piece>, bool)>, Failure> {
        match plugin {
            Plugin::Library(module) => {
                let (path, name) = (&self.path, &self.name);
                let result = module.value(path, name, self.field, self.offset, buffer)?;
                Ok(result.map(|(code, _)| (buffer.piece(code), code == FT_FIELDEMPTY)))
            }
            Plugin::Script(script) => {
                let bytes = script.text(&self.path, self.field, self.offset);
                Ok(bytes.map(|bytes| match bytes.is_empty() {
                    true => (None, true),
                    false => (Some(Piece::Bytes(bytes)), false),
                }))
            }
        }
    }

    /// The next parts (`CheckPluginFullText`,
    /// `doublecmd/src/ufindfiles.pas`).
    fn read(&mut self, plugin: &Plugin) -> Result<WdxReply, Failure> {
        let start = Instant::now();
        let mut buffer = ValueBuffer::new();
        while !self.ended && self.text.len() < TEXT_LEN {
            let Some((piece, closed)) = self.piece(plugin, &mut buffer)? else {
                return Ok(WdxReply::Cancelled);
            };
            // A text too long for the offset ends where that does.
            let offset = piece
                .as_ref()
                .and_then(|piece| self.offset.checked_add(piece.len().try_into().ok()?));
            match &piece {
                Some(Piece::Bytes(bytes)) => self.decoder.bytes(bytes, &mut self.text),
                Some(Piece::Wide(units)) => self.decoder.wide(units, &mut self.text),
                None => {}
            }
            match offset {
                Some(offset) => self.offset = offset,
                None => {
                    if !closed {
                        self.close(plugin);
                    }
                    self.decoder.end(&mut self.text);
                    self.ended = true;
                }
            }
            if start.elapsed() >= TEXT_TIME {
                break;
            }
        }
        Ok(self.part())
    }

    /// What the app gets next: scripts may give a whole text at once, too
    /// much for one message.
    fn part(&mut self) -> WdxReply {
        let rest = &self.text[self.sent..];
        let text = rest[..rest.floor_char_boundary(MAX_PART)].to_owned();
        self.sent += text.len();
        let all = self.sent == self.text.len();
        if all {
            self.text.clear();
            self.sent = 0;
        }
        WdxReply::Text {
            text,
            last: all && self.ended,
        }
    }
}

impl Server {
    /// Before the process ends.
    pub fn finish(&self) {
        match &self.plugin {
            Some(Plugin::Library(module)) => module.finalize(),
            Some(Plugin::Script(script)) => script.finalize(),
            None => {}
        }
    }

    pub fn call(&mut self, call: WdxCall) -> Result<WdxReply, Failure> {
        if let WdxCall::Load { plugin, config_dir } = call {
            let plugin = Plugin::load(&plugin.into_path(), &config_dir.into_path())?;
            let info = plugin.info().clone();
            self.plugin = Some(plugin);
            return Ok(WdxReply::Loaded(info));
        }
        let Some(plugin) = &self.plugin else {
            return Err(Failure::Load("no plugin was loaded".into()));
        };
        let reader = self.reader.take();
        let mut reader = match (&call, reader) {
            (WdxCall::MoreText, Some(reader)) => reader,
            (WdxCall::MoreText, None) => {
                return Ok(WdxReply::Text {
                    text: String::new(),
                    last: true,
                });
            }
            (_, reader) => {
                if let Some(reader) = reader {
                    reader.close(plugin);
                }
                match call {
                    WdxCall::Text { path, field } => Reader::new(path, field),
                    WdxCall::Values { path, fields } => return values(plugin, &path, &fields),
                    _ => return Ok(WdxReply::Closed),
                }
            }
        };
        let reply = reader.read(plugin)?;
        if !matches!(reply, WdxReply::Text { last: true, .. }) {
            self.reader = Some(reader);
        }
        Ok(reply)
    }
}

fn values(plugin: &Plugin, path: &RawText, fields: &[(i32, i32)]) -> Result<WdxReply, Failure> {
    let values = match plugin {
        Plugin::Library(module) => module.values(path, fields)?,
        Plugin::Script(script) => fields
            .iter()
            .map(|&(field, unit)| script.value(path, field, unit))
            .collect(),
    };
    Ok(values.map_or(WdxReply::Cancelled, WdxReply::Values))
}
