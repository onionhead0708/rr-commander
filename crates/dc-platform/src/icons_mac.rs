// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! File icons on macOS, from `NSWorkspace`, as Finder shows them (upstream
//! `TPixMapManager`, `doublecmd/src/upixmapmanager.pas`). The calls block
//! and belong on a worker thread.

use std::path::Path;

use image::RgbaImage;
use objc2::{AnyThread as _, rc::autoreleasepool};
use objc2_app_kit::{
    NSBitmapImageRep, NSDeviceRGBColorSpace, NSGraphicsContext, NSImage, NSImageNameFolder,
    NSWorkspace,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

/// Larger pictures are never asked for.
const MAX_PIXELS: u32 = 1024;

/// The icon of files with the extension `ext`, or of a folder.
pub fn for_type(ext: &str, is_dir: bool, pixels: u32) -> Option<RgbaImage> {
    autoreleasepool(|_| {
        let icon = if is_dir {
            // SAFETY: a constant string that AppKit defines.
            NSImage::imageNamed(unsafe { NSImageNameFolder })?
        } else {
            // Its successor wants a `UTType`, and gives the same picture.
            #[allow(deprecated)]
            NSWorkspace::sharedWorkspace().iconForFileType(&NSString::from_str(ext))
        };
        draw(&icon, pixels, pixels)
    })
}

/// The icon of the file or folder at `path`: programs have their own.
pub fn for_file(path: &Path, pixels: u32) -> Option<RgbaImage> {
    autoreleasepool(|_| {
        let path = NSString::from_str(path.to_str()?);
        let icon = NSWorkspace::sharedWorkspace().iconForFile(&path);
        draw(&icon, pixels, pixels)
    })
}

/// `picture` drawn `width` × `height` pixels large.
pub(crate) fn draw(picture: &NSImage, width: u32, height: u32) -> Option<RgbaImage> {
    let (width, height) = (width.clamp(1, MAX_PIXELS), height.clamp(1, MAX_PIXELS));
    let (wide, high) = (width as isize, height as isize);
    // SAFETY: a null `planes` makes AppKit allocate (and clear) the pixels;
    // the numbers describe 8-bit RGBA without padding, and the colour space
    // is a constant string that AppKit defines.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            wide,
            high,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            wide * 4,
            32,
        )
    }?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?;
    // The current context belongs to this thread.
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    let size = NSSize::new(width.into(), height.into());
    picture.drawInRect(NSRect::new(NSPoint::new(0.0, 0.0), size));
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();

    let data = bitmap.bitmapData();
    if data.is_null() {
        return None;
    }
    let len = width as usize * height as usize * 4;
    // SAFETY: the bitmap made above owns `height` rows of `width * 4` bytes
    // and lives to the end of this function; nothing draws into it any more.
    let mut bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    super::icons::unmultiply(&mut bytes);
    RgbaImage::from_raw(width, height, bytes)
}
