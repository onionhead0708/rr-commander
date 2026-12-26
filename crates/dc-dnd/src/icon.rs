// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The image shown under the pointer during a drag.
//!
//! Drawn in code (no image files, no font): a sheet of paper or a folder, up to
//! three stacked for a multi-selection, and a badge with the item count. The UI
//! converts [`DragImage`] into the platform type (`gpui::DragIcon`).

/// Straight-alpha RGBA image with a hotspot.
#[derive(Clone, PartialEq, Eq)]
pub struct DragImage {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, row-major, not premultiplied.
    pub rgba: Vec<u8>,
    /// The image pixel that sits under the pointer. Negative: the image is
    /// drawn below-right of the pointer, so the drop target stays visible
    /// (and, on X11, the image window is never the window under the pointer).
    pub hotspot: (i32, i32),
}

impl std::fmt::Debug for DragImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("hotspot", &self.hotspot)
            .finish_non_exhaustive()
    }
}

const SIZE: u32 = 56;
/// Distance of the image from the pointer, in pixels.
const POINTER_GAP: i32 = 12;

const PAPER: Rgba = [255, 255, 255, 255];
const OUTLINE: Rgba = [96, 104, 116, 255];
const FOLD: Rgba = [214, 220, 228, 255];
const LINES: Rgba = [176, 186, 198, 255];
const FOLDER: Rgba = [242, 190, 84, 255];
const FOLDER_BACK: Rgba = [214, 156, 52, 255];
const BADGE: Rgba = [47, 95, 168, 255];
const BADGE_TEXT: Rgba = [255, 255, 255, 255];

type Rgba = [u8; 4];

/// Renders the drag image for `count` items, the first of which is a
/// directory or not: the kind of the first item, the number of items as a
/// stack, and a count badge for more than one item. Does no I/O.
pub fn render(count: usize, first_is_dir: bool) -> DragImage {
    let mut canvas = Canvas::new(SIZE, SIZE);
    let sheets = count.clamp(1, 3);
    // Back sheets first, each 4 px up-left of the one in front of it.
    for index in (0..sheets).rev() {
        let offset = 4.0 * index as f32;
        let (x, y) = (14.0 - offset, 16.0 - offset);
        if first_is_dir && index == 0 {
            draw_folder(&mut canvas, x - 4.0, y + 4.0);
        } else {
            draw_sheet(&mut canvas, x, y, index == 0);
        }
    }
    if count > 1 {
        draw_badge(&mut canvas, count);
    }
    DragImage {
        width: canvas.width,
        height: canvas.height,
        rgba: canvas.into_rgba(),
        hotspot: (-POINTER_GAP, -POINTER_GAP),
    }
}

fn draw_sheet(canvas: &mut Canvas, x: f32, y: f32, front: bool) {
    let (w, h) = (28.0, 36.0);
    canvas.fill_rounded_rect(x, y, x + w, y + h, 3.0, OUTLINE);
    canvas.fill_rounded_rect(x + 1.0, y + 1.0, x + w - 1.0, y + h - 1.0, 2.0, PAPER);
    if front {
        // Folded corner and text lines.
        canvas.fill_rect(x + w - 9.0, y + 1.0, x + w - 1.0, y + 9.0, FOLD);
        for line in 0..4 {
            let ly = y + 13.0 + 5.0 * line as f32;
            let end = if line == 3 { x + 16.0 } else { x + w - 6.0 };
            canvas.fill_rect(x + 5.0, ly, end, ly + 2.0, LINES);
        }
    }
}

fn draw_folder(canvas: &mut Canvas, x: f32, y: f32) {
    let (w, h) = (36.0, 28.0);
    // Tab, back, front.
    canvas.fill_rounded_rect(x, y, x + 14.0, y + 8.0, 2.0, FOLDER_BACK);
    canvas.fill_rounded_rect(x, y + 4.0, x + w, y + h, 3.0, FOLDER_BACK);
    canvas.fill_rounded_rect(x + 1.0, y + 9.0, x + w - 1.0, y + h - 1.0, 2.0, FOLDER);
}

fn draw_badge(canvas: &mut Canvas, count: usize) {
    let text = if count > 999 {
        "999+".to_owned()
    } else {
        count.to_string()
    };
    const SCALE: f32 = 2.0;
    let text_w = text_width(&text) as f32 * SCALE;
    let text_h = GLYPH_H as f32 * SCALE;
    let (pad_x, pad_y) = (4.0, 3.0);
    let badge_w = (text_w + 2.0 * pad_x).max(text_h + 2.0 * pad_y);
    let badge_h = text_h + 2.0 * pad_y;
    let right = SIZE as f32 - 1.0;
    let (x0, y0) = (right - badge_w, SIZE as f32 - badge_h - 1.0);
    canvas.fill_rounded_rect(
        x0 - 1.0,
        y0 - 1.0,
        right + 1.0,
        y0 + badge_h + 1.0,
        badge_h / 2.0 + 1.0,
        PAPER,
    );
    canvas.fill_rounded_rect(x0, y0, right, y0 + badge_h, badge_h / 2.0, BADGE);
    let mut pen = x0 + (badge_w - text_w) / 2.0;
    for ch in text.chars() {
        let rows = glyph(ch);
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..GLYPH_W {
                if bits & (1 << (GLYPH_W - 1 - col)) != 0 {
                    let px = pen + col as f32 * SCALE;
                    let py = y0 + pad_y + row as f32 * SCALE;
                    canvas.fill_rect(px, py, px + SCALE, py + SCALE, BADGE_TEXT);
                }
            }
        }
        pen += (GLYPH_W + 1) as f32 * SCALE;
    }
}

const GLYPH_W: u32 = 3;
const GLYPH_H: u32 = 5;

/// 3×5 bitmap glyphs for the count badge; each row's low 3 bits, MSB left.
fn glyph(ch: char) -> [u8; GLYPH_H as usize] {
    match ch {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        '+' => [0b000, 0b010, 0b111, 0b010, 0b000],
        _ => [0; GLYPH_H as usize],
    }
}

fn text_width(text: &str) -> u32 {
    let n = text.chars().count() as u32;
    n * (GLYPH_W + 1) - 1
}

/// A tiny straight-alpha software canvas with anti-aliased rounded rectangles.
struct Canvas {
    width: u32,
    height: u32,
    /// Premultiplied RGBA in 0..=1 while drawing.
    pixels: Vec<[f32; 4]>,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![[0.0; 4]; (width * height) as usize],
        }
    }

    fn fill_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba) {
        self.fill_rounded_rect(x0, y0, x1, y1, 0.0, color);
    }

    /// Fills the rectangle `[x0, x1) × [y0, y1)` with corner radius `r`,
    /// using the signed distance to the shape as pixel coverage.
    fn fill_rounded_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, color: Rgba) {
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        let r = r.min(hw).min(hh).max(0.0);
        let from_x = x0.floor().max(0.0) as u32;
        let to_x = (x1.ceil() as u32).min(self.width);
        let from_y = y0.floor().max(0.0) as u32;
        let to_y = (y1.ceil() as u32).min(self.height);
        for py in from_y..to_y {
            for px in from_x..to_x {
                let (sx, sy) = (px as f32 + 0.5 - cx, py as f32 + 0.5 - cy);
                let qx = sx.abs() - (hw - r);
                let qy = sy.abs() - (hh - r);
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                let distance = outside + qx.max(qy).min(0.0) - r;
                let coverage = (0.5 - distance).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.blend(px, py, color, coverage);
                }
            }
        }
    }

    fn blend(&mut self, x: u32, y: u32, color: Rgba, coverage: f32) {
        let alpha = f32::from(color[3]) / 255.0 * coverage;
        let dst = &mut self.pixels[(y * self.width + x) as usize];
        for channel in 0..3 {
            let src = f32::from(color[channel]) / 255.0 * alpha;
            dst[channel] = src + dst[channel] * (1.0 - alpha);
        }
        dst[3] = alpha + dst[3] * (1.0 - alpha);
    }

    fn into_rgba(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for [r, g, b, a] in self.pixels {
            let unpremultiply = |c: f32| {
                if a > 0.0 {
                    (c / a).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            out.extend([
                (unpremultiply(r) * 255.0).round() as u8,
                (unpremultiply(g) * 255.0).round() as u8,
                (unpremultiply(b) * 255.0).round() as u8,
                (a * 255.0).round() as u8,
            ]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha_at(image: &DragImage, x: u32, y: u32) -> u8 {
        image.rgba[((y * image.width + x) * 4 + 3) as usize]
    }

    #[test]
    fn image_has_consistent_size_and_offset_hotspot() {
        let image = render(1, false);
        assert_eq!(image.rgba.len(), (image.width * image.height * 4) as usize);
        assert!(image.hotspot.0 < 0 && image.hotspot.1 < 0);
    }

    #[test]
    fn single_item_has_no_badge_but_many_do() {
        let corner = (SIZE - 4, SIZE - 6);
        let one = render(1, false);
        let many = render(1000, false);
        assert_eq!(alpha_at(&one, corner.0, corner.1), 0);
        assert_eq!(alpha_at(&many, corner.0, corner.1), 255);
    }

    #[test]
    fn corners_are_transparent_and_sheet_is_opaque() {
        let image = render(1, false);
        assert_eq!(alpha_at(&image, 0, 0), 0);
        assert_eq!(alpha_at(&image, 20, 40), 255);
    }

    #[test]
    fn badge_text_fits_for_large_counts() {
        assert_eq!(text_width("999+"), 15);
        let image = render(123_456, true);
        assert_eq!(image.rgba.len(), (SIZE * SIZE * 4) as usize);
    }
}
