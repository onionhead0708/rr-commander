// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! `cm_QuickView`: the file under the cursor, shown in place of the other
//! panel's files (ADR-000132; upstream `doublecmd/src/uquickviewpanel.pas`).
//! Text is drawn here. The rest is Quick Look's on macOS and that of the
//! preview handlers on Windows; elsewhere, or without a handler, a picture or
//! the text of an office file.

use std::{
    cell::Cell, ffi::OsString, path::Path, path::PathBuf, rc::Rc, sync::Arc, time::Duration,
};
use std::{io::Read as _, time::SystemTime};

use dc_dnd::Cancel;
use dc_platform::{preview_view::PreviewView, thumbnails};
use futures::StreamExt as _;
use gpui::{
    Bounds, Context, Entity, ListHorizontalSizingBehavior, Pixels, Render, ScrollStrategy,
    SharedString, Task, UniformListScrollHandle, Window, canvas, div, prelude::*, px, uniform_list,
};
use gpui_component::ActiveTheme as _;
use raw_window_handle::HasWindowHandle;

use crate::{
    config::Config,
    format,
    i18n::{tr, trf},
    location::Location,
    thumbs::Picture,
    workspace::{SideId, Workspace, bounds_probe},
};

/// The cursor rests this long before its file is shown.
const REST: Duration = Duration::from_millis(120);
/// The same where the file has to be extracted or fetched first.
const REST_COPY: Duration = Duration::from_millis(400);
/// Larger files are not extracted or fetched on the way.
const MAX_COPY: u64 = 16 * 1024 * 1024;
/// How much of a text is shown.
const TEXT_BYTES: usize = 4 * 1024 * 1024;
/// How much of a line.
const LINE_CHARS: usize = 2000;

/// What the pane shows.
enum Content {
    /// Nothing: no file, or it is being read.
    Nothing,
    Text {
        lines: Arc<Vec<SharedString>>,
        /// The longest one, which makes the width.
        longest: usize,
    },
    Picture(Picture),
    /// The system's view shows it.
    Native,
    /// Its icon and what is known.
    Details {
        is_dir: bool,
    },
}

/// A file read for the pane, off the UI thread.
struct Loaded {
    content: Raw,
    info: String,
}

/// [`Content`] that can go between threads.
enum Raw {
    Text(Vec<SharedString>),
    Picture(image::RgbaImage),
    Native,
    Details { is_dir: bool },
}

/// How to read a file.
#[derive(Clone, Copy)]
struct Wish {
    /// Room for pictures in physical pixels.
    width: u32,
    height: u32,
    /// Keep thumbnails made.
    save: bool,
    /// Whether the system has a view for a file.
    native: fn(&Path) -> bool,
}

/// Text to people, but Quick Look shows what it means.
const RICH: &[&str] = &[
    "html",
    "htm",
    "xhtml",
    "svg",
    "rtf",
    "csv",
    "tsv",
    "webarchive",
    "ics",
    "vcf",
];

/// Reads the file at `path`. Blocking.
fn load(path: &Path, wish: Wish) -> Loaded {
    let details = |is_dir| Loaded {
        content: Raw::Details { is_dir },
        info: String::new(),
    };
    let Ok(about) = std::fs::metadata(path) else {
        return details(false);
    };
    if !about.is_file() {
        // Opening a pipe would wait for its other end.
        return match about.is_dir() && (wish.native)(path) {
            true => Loaded {
                content: Raw::Native,
                info: String::new(),
            },
            false => details(about.is_dir()),
        };
    }
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let rich = RICH.contains(&ext.as_str()) && (wish.native)(path);
    if !rich && let Some((text, encoding, whole)) = read_text(path) {
        let lines = lines_of(&text, "    ");
        let count = match whole {
            true if lines.len() == 1 => tr("1 line").to_owned(),
            true => trf!("{} lines", lines.len()),
            false => tr("the beginning").to_owned(),
        };
        return Loaded {
            info: format!("{encoding}, {count}"),
            content: Raw::Text(lines),
        };
    }
    if (wish.native)(path) {
        return Loaded {
            content: Raw::Native,
            info: String::new(),
        };
    }
    if dc_vfs_archive::office::is_office(path)
        && let Ok(text) = dc_vfs_archive::office::text(path, TEXT_BYTES, &|| false)
        && !text.trim().is_empty()
    {
        let table = matches!(ext.as_str(), "ods" | "ots") || ext.starts_with("xl");
        return Loaded {
            content: Raw::Text(lines_of(&text, if table { " │ " } else { "    " })),
            info: tr("text only").to_owned(),
        };
    }
    let options = thumbnails::Options {
        width: wish.width,
        height: wish.height,
        save: wish.save,
    };
    match thumbnails::large(path, options) {
        Some((image, size)) => Loaded {
            content: Raw::Picture(image),
            info: size.map(|(w, h)| format!("{w} × {h}")).unwrap_or_default(),
        },
        None => details(false),
    }
}

/// The beginning of the file at `path` if it is text, its encoding, and
/// whether that is all of it.
fn read_text(path: &Path) -> Option<(String, &'static str, bool)> {
    let mut file = std::fs::File::open(path).ok()?;
    // Enough to tell; a large picture is not read for nothing.
    let mut bytes = Vec::new();
    file.by_ref().take(8192).read_to_end(&mut bytes).ok()?;
    let utf16 = bytes.starts_with(b"\xFF\xFE") || bytes.starts_with(b"\xFE\xFF");
    let is_text = |b: &u8| !b.is_ascii_control() || b"\t\r\n\x0c\x1b".contains(b);
    if !utf16 && !bytes.iter().all(is_text) {
        return None;
    }
    file.take((TEXT_BYTES - bytes.len()) as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let whole = bytes.len() <= TEXT_BYTES;
    bytes.truncate(TEXT_BYTES);
    let (text, encoding) = decode(&bytes);
    Some((text, encoding, whole))
}

fn decode(bytes: &[u8]) -> (String, &'static str) {
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _) = encoding.decode_without_bom_handling(&bytes[bom..]);
        return (text.into_owned(), encoding.name());
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), "UTF-8"),
        // The read stopped inside a character.
        Err(err) if err.error_len().is_none() => (
            String::from_utf8_lossy(&bytes[..err.valid_up_to()]).into_owned(),
            "UTF-8",
        ),
        Err(_) => {
            let (text, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
            (text.into_owned(), "windows-1252")
        }
    }
}

fn lines_of(text: &str, tab: &str) -> Vec<SharedString> {
    text.lines()
        .map(|line| {
            let line = line
                .get(..line.floor_char_boundary(LINE_CHARS * 4))
                .unwrap_or(line);
            let mut shown = String::with_capacity(line.len());
            for c in line.chars().take(LINE_CHARS) {
                match c {
                    '\t' => shown.push_str(tab),
                    c if c.is_control() => {}
                    c => shown.push(c),
                }
            }
            shown.into()
        })
        .collect()
}

/// The pane that covers a panel.
pub(crate) struct PreviewPane {
    name: SharedString,
    /// Size, date and kind.
    info: SharedString,
    /// Size and date.
    facts: String,
    content: Content,
    scroll: UniformListScrollHandle,
    /// The place of the file, for its size in pixels.
    area: Rc<Cell<Bounds<Pixels>>>,
    scale: f32,
    native: Option<Rc<PreviewView>>,
    /// Files it could not show after all.
    _failed: Task<()>,
    /// The file it was given.
    loaded: Option<PathBuf>,
    loading: Option<Task<()>>,
}

impl PreviewPane {
    fn new(area: Bounds<Pixels>, window: &Window, cx: &mut Context<Self>) -> Self {
        // Window's own `window_handle` is GPUI's.
        let handle = HasWindowHandle::window_handle(window).ok();
        let (sender, mut failed) = futures::channel::mpsc::unbounded();
        Self {
            name: SharedString::default(),
            info: SharedString::default(),
            facts: String::new(),
            content: Content::Nothing,
            scroll: UniformListScrollHandle::new(),
            area: Rc::new(Cell::new(area)),
            scale: window.scale_factor(),
            native: handle
                .and_then(|handle| PreviewView::new(handle.as_raw(), sender))
                .map(Rc::new),
            _failed: cx.spawn(async move |this, cx| {
                while let Some(path) = failed.next().await {
                    let told = this.update(cx, |this: &mut Self, cx| {
                        // Not if another file is on its way.
                        if this.loaded.as_ref() == Some(&path) {
                            this.load_with(path, false, cx);
                        }
                    });
                    if told.is_err() {
                        break;
                    }
                }
            }),
            loaded: None,
            loading: None,
        }
    }

    /// Another file: its name and facts at once, the rest when read. The one
    /// before stays until then.
    fn announce(&mut self, file: &Shown, cx: &mut Context<Self>) {
        self.name = file.name.to_string_lossy().into_owned().into();
        self.facts = match file.is_dir {
            true => format::time(file.modified),
            false => format!(
                "{}   {}",
                format::size(file.size),
                format::time(file.modified)
            ),
        };
        self.info = self.facts.clone().into();
        self.loaded = None;
        self.loading = None;
        cx.notify();
    }

    fn set(&mut self, content: Content, info: &str, cx: &mut Context<Self>) {
        if let Content::Picture(old) = std::mem::replace(&mut self.content, content) {
            cx.drop_image(old.image, None);
        }
        self.info = match info.is_empty() {
            true => self.facts.clone().into(),
            false => format!("{}   {info}", self.facts).into(),
        };
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn load(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.load_with(path, self.native.is_some(), cx);
    }

    fn load_with(&mut self, path: PathBuf, native: bool, cx: &mut Context<Self>) {
        self.loaded = None;
        let size = self.area.get().size;
        let pixels = |points: Pixels| ((f32::from(points) * self.scale) as u32).clamp(64, 8192);
        let wish = Wish {
            width: pixels(size.width),
            height: pixels(size.height),
            save: Config::get(cx).settings.thumbnails.save,
            native: match native {
                true => PreviewView::can_show,
                false => |_| false,
            },
        };
        let read = {
            let path = path.clone();
            crate::location::file_task(move || load(&path, wish))
        };
        // A newer file takes the place of this one.
        self.loading = Some(cx.spawn(async move |this, cx| {
            let loaded = read.await;
            let _ = this.update(cx, |this, cx| {
                let content = match loaded.content {
                    Raw::Text(lines) => Content::Text {
                        longest: (0..lines.len())
                            .max_by_key(|&at| lines[at].chars().count())
                            .unwrap_or(0),
                        lines: Arc::new(lines),
                    },
                    Raw::Picture(image) => Content::Picture(crate::thumbs::picture(image)),
                    Raw::Native => {
                        if let Some(view) = &this.native {
                            view.show(&path);
                        }
                        this.loaded = Some(path);
                        Content::Native
                    }
                    Raw::Details { is_dir } => Content::Details { is_dir },
                };
                this.set(content, &loaded.info, cx);
            });
        }));
    }

    /// The system's view shows while nothing of ours is over it.
    fn uncover(&self, uncovered: bool) {
        if let Some(view) = &self.native {
            view.set_hidden(!(uncovered && matches!(self.content, Content::Native)));
        }
    }
}

impl Render for PreviewPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        self.scale = window.scale_factor();
        let scale = self.scale;
        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(theme.colors.list);
        let body = match &self.content {
            Content::Nothing => body,
            Content::Text { lines, longest } => {
                let shown = lines.clone();
                body.child(
                    uniform_list("preview-text", lines.len(), move |range, _, _| {
                        range
                            .map(|at| {
                                div()
                                    .px_2()
                                    .whitespace_nowrap()
                                    // An empty line is as high as others.
                                    .child(match shown[at].is_empty() {
                                        true => " ".into(),
                                        false => shown[at].clone(),
                                    })
                            })
                            .collect()
                    })
                    .size_full()
                    .font_family(theme.mono_font_family.clone())
                    .with_width_from_item(Some(*longest))
                    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                    .track_scroll(&self.scroll),
                )
            }
            Content::Picture(picture) => body.flex().items_center().justify_center().child(
                gpui::img(picture.image.clone())
                    .w(px(picture.width as f32 / scale))
                    .h(px(picture.height as f32 / scale))
                    .max_w_full()
                    .max_h_full()
                    .object_fit(gpui::ObjectFit::Contain),
            ),
            Content::Native => {
                let view = self.native.clone();
                body.child(
                    canvas(
                        move |bounds, _, _| {
                            if let Some(view) = &view {
                                let n = |points: Pixels| f64::from(f32::from(points));
                                view.set_frame(
                                    n(bounds.origin.x),
                                    n(bounds.origin.y),
                                    n(bounds.size.width),
                                    n(bounds.size.height),
                                );
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                )
            }
            Content::Details { is_dir } => {
                let ext = Path::new(self.name.as_ref())
                    .extension()
                    .map(|ext| ext.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let size = (64, scale.ceil() as u32);
                let icon = crate::icons::icon(&self.name, &ext, *is_dir, size, || None, cx);
                body.flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .children(icon.map(|icon| icon.draw(64.0)))
                    .child(self.name.clone())
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(match is_dir {
                                true => tr("Folder"),
                                false => tr("No preview. F3 opens the file."),
                            }),
                    )
            }
        };
        let line = || {
            div()
                .flex_none()
                .px_2()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                line()
                    .bg(theme.colors.list)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(self.name.clone()),
            )
            .child(body.child(bounds_probe(&self.area)))
            .child(
                line()
                    .bg(crate::style::bar(&theme))
                    .border_t_1()
                    .border_color(theme.border)
                    .text_color(theme.muted_foreground)
                    .child(self.info.clone()),
            )
    }
}

/// The file shown, and what it was like (upstream `IsShownFile`).
#[derive(Clone, PartialEq)]
struct Shown {
    dir: Location,
    name: OsString,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

/// The preview over a panel.
pub(crate) struct PanelPreview {
    /// The side it covers.
    side: SideId,
    pane: Entity<PreviewPane>,
    shown: Option<Shown>,
    /// The next file, soon.
    follow: Option<Task<()>>,
    /// Stops the copy being made.
    copying: Option<Cancel>,
}

impl Drop for PanelPreview {
    fn drop(&mut self) {
        if let Some(copying) = &self.copying {
            copying.cancel();
        }
    }
}

impl Workspace {
    /// Whether the preview is open.
    pub(crate) fn panel_preview_open(&self) -> bool {
        self.panel_preview.is_some()
    }

    /// The pane, if it covers `side`.
    pub(crate) fn pane_over(&self, side: SideId, cx: &gpui::App) -> Option<Entity<PreviewPane>> {
        let preview = self.panel_preview.as_ref().filter(|p| p.side == side)?;
        preview.pane.read(cx).uncover(self.dialog.is_none());
        Some(preview.pane.clone())
    }

    /// A click on something of ours: the system's view loses the keys.
    pub(crate) fn preview_loses_focus(&self, cx: &gpui::App) {
        if let Some(preview) = &self.panel_preview
            && let Some(view) = &preview.pane.read(cx).native
        {
            view.give_back_focus();
        }
    }

    /// `cm_QuickView`: shows the file under the cursor over the other panel,
    /// or that panel's files again.
    pub(crate) fn toggle_panel_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel_preview.take().is_some() {
            return cx.notify();
        }
        let side = self.active.other();
        let area = self.list_bounds[side as usize].get();
        let pane = cx.new(|cx| PreviewPane::new(area, window, cx));
        self.panel_preview = Some(PanelPreview {
            side,
            pane,
            shown: None,
            follow: None,
            copying: None,
        });
        // The keys stay with the files.
        self.focus_active(window, cx);
        self.follow_panel_preview(cx);
        cx.notify();
    }

    /// The covered side was made the active one: its files are wanted
    /// (upstream `QuickViewClose` in the same places).
    pub(crate) fn uncover_side(&mut self, side: SideId) {
        if self.panel_preview.as_ref().is_some_and(|p| p.side == side) {
            self.panel_preview = None;
        }
    }

    /// Shows the file now under the cursor, if it is another one or has
    /// changed.
    pub(crate) fn follow_panel_preview(&mut self, cx: &mut Context<Self>) {
        if self.panel_preview.is_none() {
            return;
        }
        let file = {
            let panel = self.active_panel().read(cx);
            panel.model().cursor_row().map(|row| Shown {
                dir: panel.location().clone(),
                name: row.entry.name.clone(),
                is_dir: row.entry.is_dir_like(),
                size: row.entry.size,
                modified: row.entry.modified,
            })
        };
        let Some(preview) = &mut self.panel_preview else {
            return;
        };
        if file.is_some() && preview.shown == file {
            return;
        }
        let first = preview.shown.is_none();
        preview.follow = None;
        if let Some(copying) = preview.copying.take() {
            copying.cancel();
        }
        preview.shown = file.clone();
        let pane = preview.pane.clone();
        let Some(file) = file else {
            // On `..`.
            if !pane.read(cx).name.is_empty() {
                pane.update(cx, |pane, cx| {
                    pane.loading = None;
                    (pane.name, pane.facts) = Default::default();
                    pane.set(Content::Nothing, "", cx);
                });
            }
            return;
        };
        pane.update(cx, |pane, cx| pane.announce(&file, cx));
        if let Location::Local(dir) = &file.dir {
            let path = dir.join(&file.name);
            let rest = cx
                .background_executor()
                .timer(if first { Duration::ZERO } else { REST });
            preview.follow = Some(cx.spawn(async move |_, cx| {
                rest.await;
                pane.update(cx, |pane, cx| pane.load(path, cx));
            }));
            return;
        }
        if file.is_dir || file.size > MAX_COPY {
            let is_dir = file.is_dir;
            return pane.update(cx, |pane, cx| pane.set(Content::Details { is_dir }, "", cx));
        }
        let cancel = Cancel::new();
        preview.copying = Some(cancel.clone());
        let original = crate::copies::Original {
            dir: file.dir,
            name: file.name,
            size: file.size,
            modified: file.modified,
        };
        let rest = cx.background_executor().timer(REST_COPY);
        preview.follow = Some(cx.spawn(async move |_, cx| {
            rest.await;
            let made = crate::location::off_ui(move || crate::copies::fetch(&original, &cancel));
            let made = made.await;
            pane.update(cx, |pane, cx| match made {
                Ok(Ok(copy)) => pane.load(copy, cx),
                Ok(Err(err)) => pane.set(Content::Details { is_dir: false }, &err.to_string(), cx),
                Err(_) => pane.set(Content::Details { is_dir: false }, "", cx),
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WISH: Wish = Wish {
        width: 100,
        height: 100,
        save: false,
        native: |_| false,
    };

    #[test]
    fn texts_and_their_encodings() {
        let dir = tempfile::tempdir().unwrap();
        let read = |bytes: &[u8]| {
            let path = dir.path().join("a.txt");
            std::fs::write(&path, bytes).unwrap();
            read_text(&path)
        };
        let is = |text: &str, encoding| Some((text.to_owned(), encoding, true));
        assert_eq!(read("né".as_bytes()), is("né", "UTF-8"));
        assert_eq!(read(b"\xEF\xBB\xBFa"), is("a", "UTF-8"));
        assert_eq!(read(b"n\xE9 "), is("né ", "windows-1252"));
        assert_eq!(read(b"\xFF\xFEa\0b\0"), is("ab", "UTF-16LE"));
        assert_eq!(read(b"a\0b"), None);
        let long = vec![b'x'; TEXT_BYTES + 5];
        let (text, _, whole) = read(&long).unwrap();
        assert!(text.len() == TEXT_BYTES && !whole);
    }

    #[test]
    fn lines_are_ready_to_draw() {
        assert_eq!(lines_of("a\tb\r\n\u{1b}c\n", "  "), ["a  b", "c"]);
        let long = "é".repeat(LINE_CHARS + 10);
        assert_eq!(lines_of(&long, " ")[0].chars().count(), LINE_CHARS);
        assert_eq!(
            lines_of(&"😀".repeat(9000), " ")[0].chars().count(),
            LINE_CHARS
        );
    }

    #[test]
    fn what_is_shown_how() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let html = file("a.html", b"<b>x</b>");
        assert!(matches!(load(&html, WISH).content, Raw::Text(_)));
        let mac = Wish {
            native: |_| true,
            ..WISH
        };
        assert!(matches!(load(&html, mac).content, Raw::Native));
        assert!(matches!(
            load(&file("a.rs", b"fn"), mac).content,
            Raw::Text(_)
        ));
        let odd = file("a.bin", b"\0\x01");
        assert!(matches!(
            load(&odd, WISH).content,
            Raw::Details { is_dir: false }
        ));
        assert!(matches!(load(&odd, mac).content, Raw::Native));
        assert!(matches!(
            load(dir.path(), WISH).content,
            Raw::Details { is_dir: true }
        ));
        let picture = dir.path().join("a.png");
        image::RgbaImage::new(300, 200).save(&picture).unwrap();
        let loaded = load(&picture, WISH);
        let Raw::Picture(image) = loaded.content else {
            panic!("no picture");
        };
        assert_eq!(image.dimensions(), (100, 66));
        assert_eq!(loaded.info, "300 × 200");
    }
}
