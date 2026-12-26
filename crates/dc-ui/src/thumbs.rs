// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The previews the thumbnails view draws, shared by all panels
//! (`dc_platform::thumbnails` makes them).

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::SystemTime};

use dc_platform::thumbnails::{Options, Preview};
use gpui::{App, Global, RenderImage, SharedString};

/// Pixels kept before the longest unused previews go. Several screens
/// full, so what is visible always fits.
const MAX_BYTES: usize = 160 * 1024 * 1024;
/// The same for the number of previews (texts, files without one).
const MAX_COUNT: usize = 20_000;

/// A file and the preview wanted of it; a changed file is another one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub options: Options,
}

/// A picture for GPUI with its size in physical pixels.
#[derive(Clone)]
pub struct Picture {
    pub image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
}

/// A preview ready to draw.
#[derive(Clone)]
pub enum Thumb {
    /// A picture of the file.
    Image(Picture),
    /// A picture to draw over a directory icon.
    Folder(Picture),
    /// The beginning of a text.
    Text(SharedString),
    /// There is none: draw the icon.
    Icon,
}

impl Thumb {
    fn new(preview: Option<Preview>) -> Self {
        match preview {
            Some(Preview::Image(image)) => Self::Image(picture(image)),
            Some(Preview::Folder(image)) => Self::Folder(picture(image)),
            Some(Preview::Text(text)) => Self::Text(text.into()),
            None => Self::Icon,
        }
    }

    fn picture(&self) -> Option<&Picture> {
        match self {
            Self::Image(picture) | Self::Folder(picture) => Some(picture),
            Self::Text(_) | Self::Icon => None,
        }
    }

    fn bytes(&self) -> usize {
        self.picture()
            .map_or(0, |p| p.width as usize * p.height as usize * 4)
    }
}

/// `image` ready to draw.
pub fn picture(mut image: image::RgbaImage) -> Picture {
    let (width, height) = image.dimensions();
    // GPUI draws BGRA.
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Picture {
        image: Arc::new(RenderImage::new(vec![image::Frame::new(image)])),
        width,
        height,
    }
}

struct Entry {
    thumb: Thumb,
    used: u64,
}

/// The previews made so far.
#[derive(Default)]
struct Thumbs {
    found: HashMap<Key, Entry>,
    bytes: usize,
    clock: u64,
}

impl Global for Thumbs {}

impl Thumbs {
    /// Takes out the longest unused previews until a quarter is free.
    fn evict(&mut self, max_bytes: usize, max_count: usize) -> Vec<Thumb> {
        if self.bytes <= max_bytes && self.found.len() <= max_count {
            return Vec::new();
        }
        let mut by_age: Vec<(u64, Key)> = self
            .found
            .iter()
            .map(|(key, entry)| (entry.used, key.clone()))
            .collect();
        by_age.sort_by_key(|(used, _)| *used);
        let mut out = Vec::new();
        for (_, key) in by_age {
            if self.bytes <= max_bytes / 4 * 3 && self.found.len() <= max_count / 4 * 3 {
                break;
            }
            if let Some(entry) = self.found.remove(&key) {
                self.bytes -= entry.thumb.bytes();
                out.push(entry.thumb);
            }
        }
        out
    }
}

/// The preview for `key`, if it was made.
pub fn get(key: &Key, cx: &mut App) -> Option<Thumb> {
    let thumbs = cx.default_global::<Thumbs>();
    thumbs.clock += 1;
    let clock = thumbs.clock;
    thumbs.found.get_mut(key).map(|entry| {
        entry.used = clock;
        entry.thumb.clone()
    })
}

/// Keeps the preview made for `key` (`None`: there is none).
pub fn insert(key: Key, preview: Option<Preview>, cx: &mut App) {
    let thumb = Thumb::new(preview);
    let thumbs = cx.default_global::<Thumbs>();
    thumbs.clock += 1;
    let used = thumbs.clock;
    thumbs.bytes += thumb.bytes();
    let mut gone: Vec<Thumb> = thumbs
        .found
        .insert(key, Entry { thumb, used })
        .map(|old| {
            thumbs.bytes -= old.thumb.bytes();
            old.thumb
        })
        .into_iter()
        .collect();
    gone.extend(thumbs.evict(MAX_BYTES, MAX_COUNT));
    // Free their place in the GPU's memory too.
    for thumb in gone {
        if let Some(picture) = thumb.picture() {
            cx.drop_image(picture.image.clone(), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u64) -> Key {
        Key {
            path: "/x".into(),
            size: n,
            modified: None,
            options: Options {
                width: 10,
                height: 10,
                save: false,
            },
        }
    }

    #[test]
    fn the_longest_unused_go_first() {
        let mut thumbs = Thumbs::default();
        for n in 0..8 {
            let thumb = Thumb::new(Some(Preview::Image(image::RgbaImage::new(10, 10))));
            thumbs.bytes += thumb.bytes();
            // Number 0 was used last.
            let used = if n == 0 { 100 } else { n };
            thumbs.found.insert(key(n), Entry { thumb, used });
        }
        assert_eq!(thumbs.bytes, 3200);
        assert!(thumbs.evict(3200, 8).is_empty());
        assert_eq!(thumbs.evict(2000, 8).len(), 5);
        assert_eq!(thumbs.bytes, 1200);
        assert!(thumbs.found.contains_key(&key(0)));
        assert!(!thumbs.found.contains_key(&key(1)));
    }
}
