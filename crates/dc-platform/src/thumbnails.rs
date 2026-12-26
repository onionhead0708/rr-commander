// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Previews for the thumbnails view (upstream `TThumbnailManager`,
//! `doublecmd/src/uthumbnails.pas`, and its providers in
//! `doublecmd/src/platform/unix/u*thumb.pas`).
//!
//! Made thumbnails go to the desktop's shared cache instead of one of our
//! own, and videos, documents and the like are left to the installed
//! `*.thumbnailer` programs instead of libffmpegthumbnailer (ADR-000067).
//! Everything here reads files: call it off the UI thread.

use std::{
    fs::{self, File},
    io::{BufReader, Cursor, Read},
    path::Path,
};

use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage};

use crate::apps;

/// What a preview is made of.
#[derive(Clone, Debug, PartialEq)]
pub enum Preview {
    /// A picture no larger than asked for (smaller for small pictures).
    Image(RgbaImage),
    /// A picture from inside a directory, half the size asked for; to be
    /// drawn over a directory icon.
    Folder(RgbaImage),
    /// The first lines of a text file.
    Text(String),
}

/// What to make.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Options {
    /// Largest width in physical pixels.
    pub width: u32,
    /// Largest height in physical pixels.
    pub height: u32,
    /// Keep made thumbnails in the cache (upstream `gThumbSave`).
    pub save: bool,
}

/// Directory entries looked at for a picture. Upstream has no limit, which
/// makes it read whole directories of other files.
const FOLDER_ENTRIES: usize = 500;
/// The widest and highest icon a plugin may give.
const ICON_EDGE: u32 = 1024;
/// Pictures in a directory tried before giving up on it.
const FOLDER_TRIES: usize = 5;
/// How much of a text file is read.
const TEXT_BYTES: u64 = 4096;
/// Lines and characters of a line shown of a text file.
const TEXT_LINES: usize = 40;
const TEXT_COLUMNS: usize = 120;

/// The preview of `path`, or `None` when its icon has to do.
pub fn preview(path: &Path, options: Options) -> Option<Preview> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.is_dir() {
        let inner = Options {
            width: (options.width / 2).max(1),
            height: (options.height / 2).max(1),
            ..options
        };
        return folder_picture(path, inner).map(Preview::Folder);
    }
    // Opening a pipe would wait for its other end.
    if !metadata.is_file() || metadata.len() == 0 {
        return None;
    }
    let mime = apps::mime_for_file(path);
    if let Some(image) = picture(path, &mime, options) {
        return Some(Preview::Image(image));
    }
    text(path).map(Preview::Text)
}

/// A picture of the file for the preview, as large as fits `options`: the
/// file itself if it is a picture, else what the desktop makes of it (the
/// first page of a PDF, a frame of a video), which is at most 1024 pixels
/// high and wide. Also the size of the picture itself.
pub fn large(path: &Path, options: Options) -> Option<(RgbaImage, Option<(u32, u32)>)> {
    let mime = apps::mime_for_file(path);
    if mime.starts_with("image/") {
        let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
        if let Some(image) = decode(reader) {
            let size = image.dimensions();
            return Some((fit(image, options), Some(size)));
        }
    }
    let options = Options {
        width: options.width.min(1024),
        height: options.height.min(1024),
        ..options
    };
    picture(path, &mime, options).map(|image| (image, None))
}

/// Upstream `TThumbnailManager.GetPreviewScaleSize`: the size a picture of
/// `width` × `height` gets inside `max`, never below one pixel.
fn scale_size(max: (u32, u32), width: u32, height: u32) -> (u32, u32) {
    let (width, height) = (u64::from(width.max(1)), u64::from(height.max(1)));
    let (max_w, max_h) = (u64::from(max.0), u64::from(max.1));
    let by_width = (max_w, max_w * height / width);
    let by_height = (max_h * width / height, max_h);
    let (w, h) = if by_width.1 <= max_h {
        by_width
    } else {
        by_height
    };
    (w.max(1) as u32, h.max(1) as u32)
}

/// Scales `image` down to fit; smaller pictures stay as they are.
fn fit(image: RgbaImage, options: Options) -> RgbaImage {
    let (width, height) = image.dimensions();
    if width <= options.width && height <= options.height {
        return image;
    }
    let (w, h) = scale_size((options.width, options.height), width, height);
    image::imageops::thumbnail(&image, w, h)
}

/// A picture of the file: from the cache, else made.
fn picture(path: &Path, mime: &str, options: Options) -> Option<RgbaImage> {
    // Small pictures are shown as they are, and not worth a cache entry.
    let reader = || ImageReader::open(path).ok()?.with_guessed_format().ok();
    let is_image = mime.starts_with("image/");
    let dimensions = is_image.then(|| reader()?.into_dimensions().ok()).flatten();
    if dimensions.is_some_and(|(w, h)| w <= options.width && h <= options.height) {
        return decode(reader()?);
    }
    let edge = options.width.max(options.height);
    let store = store::Store::open(path, edge, options.save);
    if let Some(image) = store.as_ref().and_then(|store| store.get()) {
        return Some(fit(image, options));
    }
    let made = dimensions
        .and_then(|_| decode(reader()?))
        .or_else(|| (mime == "audio/mpeg").then(|| cover(path)).flatten())
        .or_else(|| store.as_ref()?.run_thumbnailer(mime))?;
    if let Some(store) = &store {
        store.put(&made);
    }
    Some(fit(made, options))
}

/// Decodes a picture, turned the way its camera data says (upstream shows
/// those lying on their side).
fn decode<R: std::io::BufRead + std::io::Seek>(reader: ImageReader<R>) -> Option<RgbaImage> {
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Some(image.into_rgba8())
}

/// Decodes an icon (PNG, ICO, …) that came from a plugin, made smaller if it is
/// larger than `edge` pixels. Blocking.
pub fn icon(bytes: &[u8], edge: u32) -> Option<RgbaImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(ICON_EDGE);
    limits.max_image_height = Some(ICON_EDGE);
    reader.limits(limits);
    let image = decode(reader)?;
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let longest = width.max(height);
    if longest <= edge {
        return Some(image);
    }
    let scaled = |n: u32| (n * edge / longest).max(1);
    Some(image::imageops::thumbnail(
        &image,
        scaled(width),
        scaled(height),
    ))
}

/// The cover in an MP3 file's ID3 tag (upstream `uaudiothumb.pas`).
fn cover(path: &Path) -> Option<RgbaImage> {
    let tag = id3::Tag::read_from_path(path).ok()?;
    let picture = tag
        .pictures()
        .find(|p| p.picture_type == id3::frame::PictureType::CoverFront)
        .or_else(|| tag.pictures().next())?;
    decode(
        ImageReader::new(Cursor::new(picture.data.as_slice()))
            .with_guessed_format()
            .ok()?,
    )
}

/// The first picture found in a directory (upstream `ufolderthumb.pas`:
/// the first file any provider or image format knows). Goes by name, and
/// through them in order so the picture stays the same.
fn folder_picture(dir: &Path, options: Options) -> Option<RgbaImage> {
    let mut candidates: Vec<_> = fs::read_dir(dir)
        .ok()?
        .take(FOLDER_ENTRIES)
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let mime = apps::mime_for_name(&name.to_string_lossy(), false);
            let shown =
                ["image/", "video/"].iter().any(|t| mime.starts_with(t)) || mime == "audio/mpeg";
            (shown && !name.as_encoded_bytes().starts_with(b".")).then_some((name, mime))
        })
        .collect();
    candidates.sort();
    candidates
        .into_iter()
        .take(FOLDER_TRIES)
        .find_map(|(name, mime)| {
            let path = dir.join(name);
            // No pipes, and nothing empty.
            fs::metadata(&path)
                .ok()
                .filter(|m| m.is_file() && m.len() > 0)?;
            picture(&path, &mime, options)
        })
}

/// The beginning of a text file (upstream `DoCreatePreviewText`), `None`
/// for other files.
fn text(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    BufReader::new(File::open(path).ok()?)
        .take(TEXT_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    text_of(&bytes)
}

fn text_of(bytes: &[u8]) -> Option<String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let is_text = |b: &u8| !b.is_ascii_control() || b"\t\r\n\x0c\x1b".contains(b);
    if !bytes.iter().all(is_text) {
        return None;
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        // The read stopped inside a character.
        Err(err) if err.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..err.valid_up_to()]).into_owned()
        }
        // An 8-bit character set: which one does not matter at this size.
        Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
    };
    let lines: Vec<String> = text
        .lines()
        .take(TEXT_LINES)
        .map(|line| {
            line.replace('\t', "    ")
                .chars()
                .filter(|c| !c.is_control())
                .take(TEXT_COLUMNS)
                .collect()
        })
        .collect();
    let text = lines.join("\n");
    (!text.trim().is_empty()).then_some(text)
}

/// The freedesktop thumbnail cache and thumbnailers.
#[cfg(target_os = "linux")]
mod store {
    use std::{
        path::{Path, PathBuf},
        sync::OnceLock,
        time::Duration,
    };

    use hyprforge_thumbnails::{
        Cache, Lookup, Rgba, Size, Stamp, fit,
        thumbnailers::{Thumbnailer, Thumbnailers},
    };
    use image::RgbaImage;

    /// A thumbnailer still busy after this is stopped.
    const TIMEOUT: Duration = Duration::from_secs(20);

    /// One file's place in the cache.
    pub struct Store {
        /// `None` for files that are not to be cached.
        cache: Option<Cache>,
        path: PathBuf,
        stamp: Stamp,
        size: Size,
        save: bool,
    }

    impl Store {
        pub fn open(path: &Path, edge: u32, save: bool) -> Option<Self> {
            // No thumbnails of thumbnails.
            let cached = path
                .components()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|w| w[0].as_os_str() == ".cache" && w[1].as_os_str() == "thumbnails");
            Some(Self {
                cache: Cache::standard().filter(|_| !cached),
                stamp: Stamp::of(path).ok()?,
                path: path.to_owned(),
                size: Size::for_edge(edge),
                save,
            })
        }

        /// The cached thumbnail, if it is still of the file as it is.
        pub fn get(&self) -> Option<RgbaImage> {
            let cache = self.cache.as_ref()?;
            match cache.get_sized(self.size, &self.path, self.stamp) {
                Lookup::Current(rgba) => to_image(rgba),
                Lookup::Failed | Lookup::Missing => None,
            }
        }

        /// Keeps `image`, scaled to the cache's size.
        pub fn put(&self, image: &RgbaImage) {
            let Some(cache) = self.cache.as_ref().filter(|_| self.save) else {
                return;
            };
            let (width, height) = image.dimensions();
            let edge = self.size.edge();
            let (w, h) = if width > edge || height > edge {
                super::scale_size((edge, edge), width, height)
            } else {
                (width, height)
            };
            let pixels = if (w, h) == (width, height) {
                image.as_raw().clone()
            } else {
                image::imageops::thumbnail(image, w, h).into_raw()
            };
            let rgba = Rgba {
                width: w,
                height: h,
                pixels,
            };
            if let Err(err) = cache.put_sized(self.size, &self.path, self.stamp, &rgba) {
                tracing::debug!(path = %self.path.display(), "thumbnail not saved: {err}");
            }
        }

        /// Once more, with the output where GNOME has it: AppArmor lets
        /// Ubuntu's thumbnailer for PDFs write nowhere else than to
        /// `/tmp/gnome-desktop-*`.
        fn run_confined(&self, thumbnailer: &Thumbnailer) -> Option<RgbaImage> {
            let output = tempfile::Builder::new()
                .prefix("gnome-desktop-")
                .suffix(".png")
                .tempfile_in("/tmp")
                .ok()?;
            let words = thumbnailer.command_line(&self.path, output.path(), self.size.edge());
            let (program, args) = words.split_first()?;
            let child = std::process::Command::new(program)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;
            if !finished(child) {
                return None;
            }
            let made = image::ImageReader::open(output.path())
                .ok()?
                .with_guessed_format()
                .ok()?;
            super::decode(made)
        }

        /// Has an installed thumbnailer make a picture of a `mime` file.
        pub fn run_thumbnailer(&self, mime: &str) -> Option<RgbaImage> {
            static INSTALLED: OnceLock<Thumbnailers> = OnceLock::new();
            let thumbnailer = INSTALLED
                .get_or_init(Thumbnailers::discover)
                .for_mime(mime)?;
            match thumbnailer.run(&self.path, self.size.edge(), TIMEOUT) {
                Ok(Some(made)) => to_image(fit(made, self.size.edge())),
                Ok(None) => self.run_confined(thumbnailer),
                Err(err) => {
                    tracing::debug!(path = %self.path.display(), "{}: {err}", thumbnailer.name);
                    None
                }
            }
        }
    }

    /// Waits for `child`, at most [`TIMEOUT`]; whether it succeeded.
    fn finished(mut child: std::process::Child) -> bool {
        let start = std::time::Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if start.elapsed() < TIMEOUT => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }

    fn to_image(rgba: Rgba) -> Option<RgbaImage> {
        RgbaImage::from_raw(rgba.width, rgba.height, rgba.pixels)
    }
}

/// Quick Look or the Windows shell, which keep caches of their own.
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod store {
    use std::path::{Path, PathBuf};

    use image::RgbaImage;

    pub struct Store {
        path: PathBuf,
        edge: u32,
    }

    impl Store {
        pub fn open(path: &Path, edge: u32, _: bool) -> Option<Self> {
            let path = path.to_owned();
            Some(Self { path, edge })
        }
        /// Made or from the cache: they do not say. What they cannot do is
        /// left to our own decoders.
        pub fn get(&self) -> Option<RgbaImage> {
            #[cfg(target_os = "macos")]
            return crate::thumbnails_mac::thumbnail(&self.path, self.edge);
            #[cfg(target_os = "windows")]
            crate::system_icons::thumbnail(&self.path, self.edge)
        }
        pub fn put(&self, _: &RgbaImage) {}
        pub fn run_thumbnailer(&self, _: &str) -> Option<RgbaImage> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTIONS: Options = Options {
        width: 64,
        height: 64,
        save: false,
    };

    fn write_picture(path: &Path, width: u32, height: u32) {
        RgbaImage::from_pixel(width, height, image::Rgba([200, 10, 10, 255]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn scaled_sizes() {
        assert_eq!(scale_size((128, 128), 400, 200), (128, 64));
        assert_eq!(scale_size((128, 128), 200, 400), (64, 128));
        // Wide, but the cell is wider still.
        assert_eq!(scale_size((200, 50), 400, 200), (100, 50));
        // Tall pictures in a narrow cell: upstream lets these overflow.
        assert_eq!(scale_size((50, 200), 200, 400), (50, 100));
        assert_eq!(scale_size((128, 128), 10_000, 1), (128, 1));
    }

    #[test]
    fn pictures_are_fitted_and_small_ones_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (big, small) = (dir.path().join("big.png"), dir.path().join("small.png"));
        write_picture(&big, 300, 150);
        write_picture(&small, 20, 10);
        let size = |path: &Path| match preview(path, OPTIONS) {
            Some(Preview::Image(image)) => image.dimensions(),
            other => panic!("{other:?}"),
        };
        assert_eq!(size(&big), (64, 32));
        assert_eq!(size(&small), (20, 10));
    }

    #[test]
    fn folders_show_their_first_picture_at_half_size() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(preview(dir.path(), OPTIONS), None);
        fs::write(dir.path().join("a.txt"), "text").unwrap();
        fs::write(dir.path().join("b.png"), "broken").unwrap();
        assert_eq!(preview(dir.path(), OPTIONS), None);
        write_picture(&dir.path().join("c.png"), 100, 100);
        let Some(Preview::Folder(image)) = preview(dir.path(), OPTIONS) else {
            panic!("no folder picture");
        };
        assert_eq!(image.dimensions(), (32, 32));
    }

    #[test]
    fn mp3_covers() {
        use id3::TagLike as _;
        let dir = tempfile::tempdir().unwrap();
        let mut png = Vec::new();
        RgbaImage::new(90, 90)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let path = dir.path().join("song.mp3");
        fs::write(&path, b"").unwrap();
        let mut tag = id3::Tag::new();
        tag.add_frame(id3::frame::Picture {
            mime_type: "image/png".into(),
            picture_type: id3::frame::PictureType::CoverFront,
            description: String::new(),
            data: png,
        });
        tag.write_to_path(&path, id3::Version::Id3v23).unwrap();
        assert_eq!(cover(&path).unwrap().dimensions(), (90, 90));
    }

    #[test]
    fn text_files() {
        assert_eq!(text_of(b"a\tb\r\nc").unwrap(), "a    b\nc");
        assert_eq!(text_of(b"\xEF\xBB\xBFx").unwrap(), "x");
        // Cut inside a character; Latin-1.
        assert_eq!(text_of(b"ab\xC3").unwrap(), "ab");
        assert_eq!(text_of(b"caf\xE9 au").unwrap(), "caf\u{e9} au");
        assert_eq!(text_of(b"\x7fELF\x02\x01\0"), None);
        assert_eq!(text_of(b" \n\n"), None);
    }

    #[cfg(unix)]
    #[test]
    fn pipes_are_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe.png");
        let made = std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap();
        assert!(made.success());
        assert_eq!(preview(&pipe, OPTIONS), None);
        assert_eq!(preview(dir.path(), OPTIONS), None);
    }
}
