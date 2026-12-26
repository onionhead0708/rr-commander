// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File icons and thumbnails on Windows, as Explorer shows them (upstream
//! `TPixMapManager`, `doublecmd/src/upixmapmanager.pas`, and
//! `doublecmd/src/platform/win/uthumbnailprovider.pas`). The calls block and
//! belong on a worker thread.

use std::path::Path;

use image::RgbaImage;
use windows::{
    Win32::{
        Foundation::SIZE,
        Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
            GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
        },
        Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
        },
        UI::{
            Controls::{IImageList, ILD_TRANSPARENT},
            Shell::{
                IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_FLAGS,
                SHGFI_ICON, SHGFI_OVERLAYINDEX, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES,
                SHGetFileInfoW, SHGetImageList, SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE,
                SHIL_SMALL, SIIGBF_THUMBNAILONLY,
            },
            WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO},
        },
    },
    core::PCWSTR,
};

use crate::shell_windows::{on_shell_thread, wide};

/// Larger pictures are never taken.
const MAX_PIXELS: i32 = 4096;

/// The icon of files with the extension `ext`, or of a folder.
pub fn for_type(ext: &str, is_dir: bool, pixels: u32) -> Option<RgbaImage> {
    let (name, attributes) = match (is_dir, ext.is_empty()) {
        (true, _) => ("folder".to_owned(), FILE_ATTRIBUTE_DIRECTORY),
        (false, true) => ("file".to_owned(), FILE_ATTRIBUTE_NORMAL),
        (false, false) => (format!("file.{ext}"), FILE_ATTRIBUTE_NORMAL),
    };
    let flags = SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES;
    on_shell_thread(|| icon(Path::new(&name), attributes, flags, pixels)).flatten()
}

/// The icon of the file at `path`: programs and shortcuts have their own.
pub fn for_file(path: &Path, pixels: u32) -> Option<RgbaImage> {
    let flags = SHGFI_SYSICONINDEX | SHGFI_ICON | SHGFI_OVERLAYINDEX;
    on_shell_thread(|| icon(path, FILE_FLAGS_AND_ATTRIBUTES(0), flags, pixels)).flatten()
}

fn icon(
    path: &Path,
    attributes: FILE_FLAGS_AND_ATTRIBUTES,
    flags: SHGFI_FLAGS,
    pixels: u32,
) -> Option<RgbaImage> {
    let name = wide(path);
    let mut info = SHFILEINFOW::default();
    let size = size_of::<SHFILEINFOW>() as u32;
    // SAFETY: the text ends in zero, and `info` has the size given.
    let found = unsafe {
        SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            attributes,
            Some(&mut info),
            size,
            flags,
        )
    };
    if !info.hIcon.is_invalid() {
        // Only asked for because the overlay comes with it.
        // SAFETY: the icon was made for us and is not used.
        let _ = unsafe { DestroyIcon(info.hIcon) };
    }
    if found == 0 {
        return None;
    }
    let index = info.iIcon & 0x00FF_FFFF;
    // The arrow of a shortcut (`INDEXTOOVERLAYMASK`).
    let overlay = (info.iIcon as u32 >> 24) << 8;
    let from_list = |list: u32| {
        // SAFETY: plain calls with a valid object; the icon is ours to end.
        unsafe {
            let list: IImageList = SHGetImageList(list as i32).ok()?;
            let icon = list.GetIcon(index, ILD_TRANSPARENT.0 | overlay).ok()?;
            let image = draw(icon);
            let _ = DestroyIcon(icon);
            image
        }
    };
    match pixels {
        0..=16 => from_list(SHIL_SMALL),
        17..=32 => from_list(SHIL_LARGE),
        33..=48 => from_list(SHIL_EXTRALARGE),
        // An icon without a large picture sits in a corner of an empty one.
        _ => from_list(SHIL_JUMBO)
            .filter(|image| {
                (image.enumerate_pixels()).any(|(x, y, pixel)| (x > 48 || y > 48) && pixel[3] != 0)
            })
            .or_else(|| from_list(SHIL_EXTRALARGE)),
    }
}

/// An icon that a plugin made (an `HICON`) as a PNG file; ended if `destroy`
/// says so. `None` if it is no icon.
pub fn take_icon(icon: *mut std::ffi::c_void, destroy: bool) -> Option<Vec<u8>> {
    let icon = HICON(icon);
    if icon.is_invalid() {
        return None;
    }
    let image = draw(icon);
    if destroy {
        // SAFETY: the plugin gave it to us; the system checks the handle.
        let _ = unsafe { DestroyIcon(icon) };
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image?.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

/// The picture of an icon.
fn draw(icon: HICON) -> Option<RgbaImage> {
    let mut parts = ICONINFO::default();
    // SAFETY: a valid icon; the bitmaps made for us are freed below.
    unsafe { GetIconInfo(icon, &mut parts) }.ok()?;
    let image = read(parts.hbmColor).map(|(mut image, has_alpha)| {
        // Icons from before Windows XP say in a second picture where they
        // are not.
        if !has_alpha && let Some((mask, _)) = read(parts.hbmMask) {
            for (pixel, mask) in image.pixels_mut().zip(mask.pixels()) {
                pixel[3] = if mask[0] == 0 { 255 } else { 0 };
            }
        }
        image
    });
    for bitmap in [parts.hbmColor, parts.hbmMask] {
        if !bitmap.is_invalid() {
            // SAFETY: made by `GetIconInfo` for us, and not used any more.
            let _ = unsafe { DeleteObject(bitmap.into()) };
        }
    }
    image
}

/// The pixels of a bitmap, and whether any of them has an alpha value; if
/// not, all are made opaque.
fn read(bitmap: HBITMAP) -> Option<(RgbaImage, bool)> {
    if bitmap.is_invalid() {
        return None;
    }
    let mut about = BITMAP::default();
    let size = size_of::<BITMAP>() as i32;
    // SAFETY: a valid bitmap, and `about` has the size given.
    let known = unsafe { GetObjectW(bitmap.into(), size, Some((&raw mut about).cast())) };
    let (width, height) = (about.bmWidth, about.bmHeight);
    let sensible = 1..=MAX_PIXELS;
    if known == 0 || !sensible.contains(&width) || !sensible.contains(&height) {
        return None;
    }
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // The first row is the top one.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bytes = vec![0u8; width as usize * height as usize * 4];
    // SAFETY: `bytes` has room for `height` rows of 32-bit pixels, as
    // `info` describes them. The screen's context is given back.
    let rows = unsafe {
        let screen = GetDC(None);
        let rows = GetDIBits(
            screen,
            bitmap,
            0,
            height as u32,
            Some(bytes.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, screen);
        rows
    };
    if rows != height {
        return None;
    }
    let pixels = bytes.as_chunks_mut::<4>().0;
    let has_alpha = pixels.iter().any(|pixel| pixel[3] != 0);
    for pixel in pixels {
        pixel.swap(0, 2);
        if !has_alpha {
            pixel[3] = 255;
        }
    }
    RgbaImage::from_raw(width as u32, height as u32, bytes).map(|image| (image, has_alpha))
}

/// A picture of `path` that fits a square of `edge` pixels, if a program on
/// this computer can make one. Windows keeps a cache of its own.
pub fn thumbnail(path: &Path, edge: u32) -> Option<RgbaImage> {
    let name = wide(path);
    let edge = i32::try_from(edge).ok()?.clamp(1, MAX_PIXELS);
    let made = on_shell_thread(|| {
        // SAFETY: the text ends in zero, and the bitmap is ours to free.
        unsafe {
            let item: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None).ok()?;
            // Files without a real thumbnail show their icon.
            let size = SIZE { cx: edge, cy: edge };
            let bitmap = item.GetImage(size, SIIGBF_THUMBNAILONLY).ok()?;
            let image = read(bitmap);
            let _ = DeleteObject(bitmap.into());
            image
        }
    });
    let (mut image, has_alpha) = made.flatten()?;
    if has_alpha {
        super::icons::unmultiply(&mut image);
    }
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_drawn(image: &RgbaImage) -> bool {
        image.pixels().any(|pixel| pixel[3] == 255)
    }

    #[test]
    fn icons_of_kinds_and_files() {
        let folder = for_type("", true, 16).unwrap();
        let text = for_type("txt", false, 16).unwrap();
        assert!(is_drawn(&folder) && is_drawn(&text));
        assert_ne!(folder, text);
        assert!(for_type("txt", false, 32).unwrap().width() >= 32);
        assert!(is_drawn(&for_type("surely-none", false, 64).unwrap()));

        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let own = for_file(&system.join("explorer.exe"), 32).unwrap();
        assert!(is_drawn(&own));
        assert_ne!(own, for_type("exe", false, 32).unwrap());
        assert!(for_file(&system.join("none.exe"), 32).is_none());
    }

    #[test]
    fn icons_of_plugins() {
        use windows::Win32::UI::WindowsAndMessaging::{IDI_APPLICATION, LoadIconW};
        // SAFETY: an icon of the system, which is not to be ended.
        let icon = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap();
        let png = take_icon(icon.0, false).unwrap();
        let image = image::load_from_memory(&png).unwrap().into_rgba8();
        assert!(is_drawn(&image));
        assert_eq!(take_icon(std::ptr::null_mut(), true), None);
        assert_eq!(take_icon(0x1234 as _, true), None);
    }

    #[test]
    fn windows_makes_thumbnails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("red.png");
        let red = image::Rgba([200, 10, 20, 255]);
        RgbaImage::from_pixel(600, 300, red).save(&path).unwrap();
        let image = thumbnail(&path, 128).unwrap();
        assert!(image.width() <= 128 && image.height() <= 128);
        let middle = image.get_pixel(image.width() / 2, image.height() / 2);
        assert!(middle[0] > 150 && middle[2] < 80, "{middle:?}");

        let text = dir.path().join("a.surely-none");
        std::fs::write(&text, b"x").unwrap();
        assert!(thumbnail(&text, 128).is_none());
    }
}
