// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Thumbnails from macOS' Quick Look, as Finder shows them: pictures of all
//! kinds, PDFs, videos, documents (upstream
//! `doublecmd/src/platform/unix/darwin/uquicklook.pas`, with the older
//! interface). macOS keeps a cache of its own.

use std::{path::Path, sync::mpsc, time::Duration};

use block2::RcBlock;
use image::RgbaImage;
use objc2::{AnyThread as _, rc::autoreleasepool};
use objc2_foundation::{NSError, NSSize, NSString, NSURL};
use objc2_quick_look_thumbnailing::{
    QLThumbnailGenerationRequest, QLThumbnailGenerationRequestRepresentationTypes as Types,
    QLThumbnailGenerator, QLThumbnailRepresentation,
};

/// A thumbnail not made by then is given up.
const TIMEOUT: Duration = Duration::from_secs(20);

/// A picture of `path` that fits a square of `edge` pixels, if macOS can
/// make one. Blocks: never call it on the main thread.
pub fn thumbnail(path: &Path, edge: u32) -> Option<RgbaImage> {
    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
        let size = NSSize::new(edge.into(), edge.into());
        // SAFETY: plain calls with valid objects. Only real thumbnails are
        // asked for: files without one show their icon.
        let (generator, request) = unsafe {
            (
                QLThumbnailGenerator::sharedGenerator(),
                QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(
                    QLThumbnailGenerationRequest::alloc(),
                    &url,
                    size,
                    1.0,
                    Types::Thumbnail,
                ),
            )
        };
        let (sender, receiver) = mpsc::channel();
        let done = RcBlock::new(
            move |made: *mut QLThumbnailRepresentation, _: *mut NSError| {
                // SAFETY: null or an object that lives as long as this call.
                let image = unsafe { made.as_ref() }.and_then(|made| {
                    // SAFETY: a getter of a valid object.
                    let image = unsafe { made.NSImage() };
                    let size = image.size();
                    crate::icons_mac::draw(
                        &image,
                        size.width.round() as u32,
                        size.height.round() as u32,
                    )
                });
                // Nobody waits any more after the timeout.
                let _ = sender.send(image);
            },
        );
        // SAFETY: the block has the signature asked for and owns what it
        // uses, which may go to another thread (a channel's sender); the
        // generator keeps it until it has been called.
        unsafe {
            generator.generateBestRepresentationForRequest_completionHandler(&request, &done);
        }
        receiver.recv_timeout(TIMEOUT).unwrap_or_else(|_| {
            tracing::debug!(path = %path.display(), "no thumbnail in time");
            // SAFETY: the request made above.
            unsafe { generator.cancelRequest(&request) };
            None
        })
    })
}
