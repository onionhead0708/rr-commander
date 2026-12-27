// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The brief and thumbnails views of a file panel (upstream
//! `TBriefFileView`, `doublecmd/src/fileviews/ubrieffileview.pas`, and
//! `TThumbFileView`, `doublecmd/src/fileviews/uthumbfileview.pas`).

use dc_config::{BriefView, BriefWidth, PanelView};
use dc_platform::thumbnails::{Options, preview};
use gpui::{
    AnyElement, ClickEvent, Context, Font, Pixels, Size, Window, canvas, div, point, prelude::*,
    px, uniform_list,
};
use gpui_component::{ActiveTheme as _, scroll::Scrollbar, scroll::ScrollbarMode};

#[cfg(test)]
use super::ROW_HEIGHT;
use super::{FilePanel, ICON_COLUMN, PALE, cell};
use crate::{
    config::Config,
    git::Sign,
    i18n::tr,
    icons::{ICON_SIZE, RowIcon},
    model::{RowRef, SortColumn},
    thumbs::{self, Key, Picture, Thumb},
};

/// Room kept free for the scrollbar.
pub(super) const SCROLLBAR: f32 = 16.0;
/// Text size of the rows.
const TEXT_SIZE: f32 = 13.0;
/// What a thumbnail's cell is larger than the picture (upstream
/// `CalculateColumnWidth`, `CalculateDefaultRowHeight`).
const THUMB_MARGIN: f32 = 4.0;
const THUMB_TEXT: f32 = 20.0;
/// Previews made at a time.
const WORKERS: usize = 4;
/// Smaller pictures are enlarged to this (upstream `zoomInSmallPreview`,
/// to the icon size).
const SMALLEST_PICTURE: f32 = 32.0;
/// Git's sign on an icon, and on a thumbnail.
const SIGN: f32 = 11.0;
const THUMB_SIGN: f32 = 16.0;

/// A cursor key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
}

impl FilePanel {
    /// An arrow key pressed in the preview window.
    pub(crate) fn step_from_preview(
        &mut self,
        direction: dc_platform::preview::Direction,
        cx: &mut Context<Self>,
    ) {
        use dc_platform::preview::Direction;
        let step = match direction {
            Direction::Up => Step::Up,
            Direction::Down => Step::Down,
            Direction::Left => Step::Left,
            Direction::Right => Step::Right,
        };
        self.step(step, false, cx);
    }
}

/// How the files are laid out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Grid {
    view: PanelView,
    /// Brief: files in a column; thumbnails: files in a row.
    line: usize,
    /// Thumbnails: full rows visible.
    rows: usize,
    /// Size of a cell.
    width: f32,
    height: f32,
}

impl Grid {
    /// Names in columns `width` wide, running down first.
    fn brief(width: f32, count: usize, viewport: Size<Pixels>, row_height: f32) -> Self {
        let width = width.max(20.0);
        let height = f32::from(viewport.height);
        let rows = |height: f32| ((height / row_height) as usize).max(1);
        let mut line = rows(height);
        if count.div_ceil(line) as f32 * width > f32::from(viewport.width) {
            // Scrolls sideways: the scrollbar takes some height.
            line = rows(height - SCROLLBAR);
        }
        Self {
            view: PanelView::Brief,
            line,
            rows: line,
            width,
            height: row_height,
        }
    }

    /// Whether the cell of file `index` is in every other row.
    pub(super) fn is_odd(&self, index: usize) -> bool {
        let row = match self.view {
            PanelView::Thumbnails => index / self.line,
            _ => index % self.line,
        };
        row % 2 == 1
    }

    /// Cells for `thumb` sized pictures, sharing the whole width.
    fn thumbnails(thumb: (u32, u32), viewport: Size<Pixels>) -> Self {
        let width = (f32::from(viewport.width) - SCROLLBAR).max(1.0);
        let height = thumb.1 as f32 + THUMB_TEXT + THUMB_MARGIN;
        let line = ((width / (thumb.0 as f32 + THUMB_MARGIN)) as usize).max(1);
        Self {
            view: PanelView::Thumbnails,
            line,
            rows: ((f32::from(viewport.height) / height) as usize).max(1),
            width: (width / line as f32).floor(),
            height,
        }
    }

    /// Where `step` takes the cursor from `cursor` among `count` files
    /// (upstream `TBriefDrawGrid.KeyDown`, `TThumbDrawGrid.KeyDown`).
    fn step(&self, step: Step, cursor: usize, count: usize) -> usize {
        let last = count.saturating_sub(1);
        let forward = |n: usize| cursor.saturating_add(n).min(last);
        let back = |n: usize| cursor.saturating_sub(n);
        if self.view == PanelView::Brief {
            let page = self.line.saturating_sub(1).max(1);
            return match step {
                Step::Up => back(1),
                Step::Down => forward(1),
                Step::Left => back(self.line),
                Step::Right => forward(self.line),
                Step::PageUp => back(page),
                Step::PageDown => forward(page),
            };
        }
        // Upwards the column is kept.
        let up = |rows: usize| back(rows.min(cursor / self.line) * self.line);
        match step {
            Step::Left => back(1),
            Step::Right => forward(1),
            Step::Up => up(1),
            Step::Down => forward(self.line),
            Step::PageUp => up(self.rows),
            Step::PageDown => forward(self.rows * self.line),
        }
    }
}

/// The scroll position that shows column `column` of `width` in a view of
/// `viewport` scrolled to `left`: whole columns, moved no more than needed.
fn reveal_column(column: usize, width: f32, viewport: f32, left: f32) -> f32 {
    let start = column as f32 * width;
    if start < left || width >= viewport {
        start
    } else if start + width > left + viewport {
        ((start + width - viewport) / width).ceil() * width
    } else {
        left
    }
}

impl FilePanel {
    /// The view mode.
    pub fn view(&self) -> PanelView {
        self.view
    }

    /// Shows the files in another way; cursor and selection stay.
    pub fn set_view(&mut self, view: PanelView, cx: &mut Context<Self>) {
        if self.view == view {
            return;
        }
        if view == PanelView::Thumbnails {
            self.before_thumbnails = self.view;
        }
        self.view = view;
        self.grid = None;
        self.resize = None;
        self.press = None;
        self.wanted.clear();
        // The columns may have been scrolled sideways.
        let handle = self.scroll.0.borrow().base_handle.clone();
        handle.set_offset(point(px(0.0), handle.offset().y));
        self.scroll_to_cursor();
        cx.notify();
    }

    /// `cm_ThumbnailsView`: to the thumbnails, and back to the view before
    /// (upstream `ToggleOrNotToOrFromThumbnailsView`).
    pub fn toggle_thumbnails(&mut self, cx: &mut Context<Self>) {
        let view = if self.view == PanelView::Thumbnails {
            self.before_thumbnails
        } else {
            PanelView::Thumbnails
        };
        self.set_view(view, cx);
        self.remember_folder_view(cx);
    }

    /// A cursor key; with `select` the files passed are marked.
    pub(super) fn step(&mut self, step: Step, select: bool, cx: &mut Context<Self>) {
        if let Some(grid) = self.grid {
            let row = grid.step(step, self.model.cursor(), self.model.len());
            return self.move_to(row, select, cx);
        }
        let page = self.page_rows();
        let delta = match step {
            Step::Up => -1,
            Step::Down => 1,
            Step::Left | Step::PageUp => -page,
            Step::Right | Step::PageDown => page,
        };
        self.move_by(delta, select, cx)
    }

    /// Measures the place of the file list; the grids depend on it.
    pub(super) fn measure(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let panel = cx.entity();
        canvas(
            move |bounds, _, cx| {
                if panel.read(cx).viewport == bounds.size {
                    return;
                }
                // Not while drawing.
                cx.defer(move |cx| {
                    panel.update(cx, |panel, cx| {
                        panel.viewport = bounds.size;
                        if panel.view != PanelView::Columns {
                            panel.reveal.set(true);
                        }
                        cx.notify();
                    })
                })
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// The header of the brief and thumbnails views: five equal parts to
    /// sort by (upstream `TFileViewFixedHeader`).
    pub(super) fn render_sort_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let sort = self.model.sort();
        let border = theme.border;
        let parts = [
            (tr("Name"), SortColumn::Name),
            (tr("Ext"), SortColumn::Ext),
            (tr("Size"), SortColumn::Size),
            (tr("Date"), SortColumn::Modified),
            (tr("Attr"), SortColumn::Attributes),
        ];
        div()
            .id("panel-sort-header")
            .h(px(self.row_height() + 2.0))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .bg(theme.list_head)
            .border_b_1()
            .border_color(border)
            .text_color(theme.muted_foreground)
            .children(parts.into_iter().map(|(label, by)| {
                let arrow = sort.mark(by);
                div()
                    .id(label)
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .px_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .border_r_1()
                    .border_color(border)
                    .cursor_pointer()
                    .child(format!("{label}{arrow}"))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.click_header(by, event, cx)
                    }))
            }))
    }

    // --- brief ----------------------------------------------------------------

    /// Upstream `TBriefDrawGrid.CalculateColumnWidth`.
    fn brief_width(&mut self, options: BriefView, window: &Window) -> f32 {
        let viewport = f32::from(self.viewport.width);
        match options.columns {
            BriefWidth::FixedWidth => return viewport.min(options.fixed_width as f32),
            BriefWidth::FixedCount => {
                return (viewport / options.fixed_count.max(1) as f32).floor();
            }
            BriefWidth::Auto => {}
        }
        if self.model.len() <= 1 && self.model.has_parent() {
            return (viewport / 3.0).floor();
        }
        let revision = self.model.revision();
        let longest = match self.longest_name {
            Some((of, _, width)) if of == revision => width,
            // Measuring every name takes a while: during a big listing only
            // when it has doubled, and once more when it is done.
            Some((_, count, width)) if self.loading && self.model.len() < 2 * count => width,
            _ => {
                let offset = usize::from(self.model.has_parent());
                let names = (offset..self.model.len())
                    .filter_map(|i| Some(self.model.entry_row(i)?.name.as_str()));
                let width = longest_name(names, &window.text_style().font(), window);
                self.longest_name = Some((revision, self.model.len(), width));
                width
            }
        };
        let width = (longest + ICON_COLUMN + 4.0).ceil();
        if width > viewport {
            viewport - 4.0
        } else {
            width
        }
    }

    pub(super) fn render_brief(
        &mut self,
        active: bool,
        scale: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.viewport.width <= px(0.0) {
            return div().into_any_element();
        }
        let options = Config::get(cx).settings.brief_view;
        let count = self.model.len();
        let width = self.brief_width(options, window);
        let grid = Grid::brief(width, count, self.viewport, self.row_height());
        self.grid = Some(grid);
        let viewport = f32::from(self.viewport.width);
        let content = count.div_ceil(grid.line) as f32 * grid.width;
        let mut left = -f32::from(self.brief_scroll.offset().x);
        if self.reveal.take() {
            left = reveal_column(self.model.cursor() / grid.line, grid.width, viewport, left);
        }
        let left = left.clamp(0.0, (content - viewport).max(0.0));
        self.brief_scroll.set_offset(point(px(-left), px(0.0)));
        let first = (left / grid.width) as usize;
        let last = ((left + viewport) / grid.width) as usize + 1;
        let cells: Vec<_> = (first * grid.line..(last * grid.line).min(count))
            .map(|index| self.render_brief_cell(index, active, scale, grid, options, cx))
            .collect();
        div()
            .size_full()
            .child(
                // With only this axis scrolling, the wheel moves sideways.
                div()
                    .id("brief")
                    .size_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.brief_scroll)
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .h_full()
                            .w(px(content))
                            .children(cells),
                    ),
            )
            .child(Scrollbar::horizontal(&self.brief_scroll).mode(ScrollbarMode::Always))
            .into_any_element()
    }

    fn render_brief_cell(
        &self,
        index: usize,
        active: bool,
        scale: u32,
        grid: Grid,
        options: BriefView,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon = self.row_icon(index, (ICON_SIZE, scale), cx);
        let (name, ext) = match self.model.row(index) {
            Some(RowRef::Entry(row)) if options.align_extensions && !row.ext().is_empty() => {
                (row.stem().to_owned(), row.ext().to_owned())
            }
            Some(RowRef::Entry(row)) => (row.name.clone(), String::new()),
            _ => ("..".to_owned(), String::new()),
        };
        let field = self.rename_field(index, cx);
        let renaming = field.is_some();
        self.row_shell(index, active, cx)
            .absolute()
            .left(px((index / grid.line) as f32 * grid.width))
            .top(px((index % grid.line) as f32 * grid.height))
            .w(px(grid.width))
            .h(px(grid.height))
            .flex()
            .flex_row()
            .items_center()
            .child(self.icon_place(index, icon, scale, cx))
            .child(match field {
                Some(field) => div().flex_1().min_w_0().child(field),
                None => cell(name).flex_1().min_w_0(),
            })
            .when(!renaming && !ext.is_empty(), |d| {
                d.child(div().flex_none().pl_1().pr_2().child(ext))
            })
    }

    // --- thumbnails -------------------------------------------------------------

    pub(super) fn render_thumbnails(
        &mut self,
        active: bool,
        scale: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.viewport.width <= px(0.0) {
            return div().into_any_element();
        }
        let grid = Grid::thumbnails(Config::get(cx).settings.thumbnails.size(), self.viewport);
        self.grid = Some(grid);
        if self.reveal.take() {
            self.scroll.scroll_to_item(
                self.model.cursor() / grid.line,
                gpui::ScrollStrategy::Nearest,
            );
        }
        let count = self.model.len();
        div()
            .size_full()
            .child(
                uniform_list(
                    "thumbnails",
                    count.div_ceil(grid.line),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        // What is visible now is all that is still wanted.
                        this.wanted.clear();
                        let count = this.model.len();
                        let rows = range
                            .map(|row| {
                                let first = row * grid.line;
                                div().flex().flex_row().h(px(grid.height)).children(
                                    (first..(first + grid.line).min(count)).map(|index| {
                                        this.render_thumbnail(index, active, scale, grid, cx)
                                    }),
                                )
                            })
                            .collect::<Vec<_>>();
                        this.make_previews(cx);
                        rows
                    }),
                )
                .track_scroll(&self.scroll)
                .size_full(),
            )
            .child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always))
            .into_any_element()
    }

    /// The preview to ask for the file in row `index`: files of the local
    /// file system only (upstream `fspDirectAccess`).
    fn preview_key(&self, index: usize, scale: u32, cx: &Context<Self>) -> Option<Key> {
        let row = self.model.entry_row(index).filter(|row| !row.gone)?;
        let options = Config::get(cx).settings.thumbnails;
        let (width, height) = options.size();
        Some(Key {
            path: self.location.local_dir()?.join(&row.entry.name),
            size: row.entry.size,
            modified: row.entry.modified,
            options: Options {
                width: width * scale,
                height: height * scale,
                save: options.save,
            },
        })
    }

    /// Starts making the previews still wanted, a few at a time.
    fn make_previews(&mut self, cx: &mut Context<Self>) {
        while self.making.len() < WORKERS && !self.wanted.is_empty() {
            let key = self.wanted.remove(0);
            if !self.making.insert(key.clone()) {
                continue;
            }
            let wanted = key.clone();
            let made = crate::location::off_ui(move || preview(&wanted.path, wanted.options));
            cx.spawn(async move |this, cx| {
                // A broken file may make a decoder panic: no preview.
                let made = made.await.ok().flatten();
                this.update(cx, |this, cx| {
                    thumbs::insert(key.clone(), made, cx);
                    if this.making.remove(&key) {
                        this.make_previews(cx);
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    fn render_thumbnail(
        &mut self,
        index: usize,
        active: bool,
        scale: u32,
        grid: Grid,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let thumb = self.preview_key(index, scale, cx).and_then(|key| {
            let made = thumbs::get(&key, cx);
            if made.is_none() && !self.making.contains(&key) {
                self.wanted.push(key);
            }
            made
        });
        let (width, height) = Config::get(cx).settings.thumbnails.size();
        // Half the cell, the whole one under a picture from a directory.
        let icon_size = match &thumb {
            Some(Thumb::Folder(_)) => width.min(height),
            _ => (width.min(height) / 2).clamp(16, 64),
        };
        let icon = match &thumb {
            Some(Thumb::Image(_) | Thumb::Text(_)) => None,
            _ => (self.row_icon(index, (icon_size, scale), cx))
                .map(|icon| icon.draw(icon_size as f32).into_any_element()),
        };
        let name = match self.model.row(index) {
            Some(RowRef::Entry(row)) => row.name.clone(),
            _ => "..".to_owned(),
        };
        let theme = cx.theme();
        let picture = |p: &Picture| {
            let (w, h) = picture_size(p, scale, (width, height));
            gpui::img(p.image.clone()).w(px(w)).h(px(h))
        };
        let frame = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .children(icon)
            .when(self.is_ignored(index, cx), |frame| frame.opacity(PALE));
        let frame = match &thumb {
            Some(Thumb::Image(p)) => frame.child(picture(p)),
            Some(Thumb::Folder(p)) => frame.child(
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(picture(p)),
            ),
            Some(Thumb::Text(text)) => {
                let size = (height as f32 / 16.0).max(4.0);
                frame.items_start().justify_start().child(
                    div()
                        .size_full()
                        .p_0p5()
                        .bg(theme.background)
                        .text_color(theme.foreground)
                        .text_size(px(size))
                        .line_height(px(size + 2.0))
                        .whitespace_nowrap()
                        .child(text.clone()),
                )
            }
            _ => frame,
        };
        let field = self.rename_field(index, cx);
        self.row_shell(index, active, cx)
            .flex_none()
            .w(px(grid.width))
            .h(px(grid.height))
            .flex()
            .flex_col()
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(frame)
                    .children(self.sign(index, cx).map(|sign| {
                        sign_picture(sign, THUMB_SIGN, scale, cx)
                            .right(px(3.0))
                            .bottom(px(3.0))
                    })),
            )
            .child(
                match field {
                    Some(field) => div().child(field),
                    None => cell(name),
                }
                .flex_none()
                .w_full()
                .h(px(THUMB_TEXT - 2.0))
                .px_0p5(),
            )
    }
}

/// The icon in front of a name.
impl FilePanel {
    /// The icon of row `index` in front of the name, with git's sign on it.
    pub(super) fn icon_place(
        &self,
        index: usize,
        icon: Option<RowIcon>,
        scale: u32,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon = icon.map(|icon| icon.draw(ICON_SIZE as f32));
        div()
            .relative()
            .w(px(ICON_COLUMN))
            .h(px(ICON_SIZE as f32))
            .flex_none()
            .child(match self.is_pale(index, cx) {
                true => div().opacity(PALE).children(icon),
                false => div().children(icon),
            })
            .children(self.sign(index, cx).map(|sign| {
                let left = ICON_SIZE as f32 - SIGN + 3.0;
                sign_picture(sign, SIGN, scale, cx)
                    .left(px(left))
                    .bottom(px(-2.0))
            }))
    }
}

/// Git's sign, `size` logical pixels wide and high, to be put into a corner.
fn sign_picture(sign: Sign, size: f32, scale: u32, cx: &Context<FilePanel>) -> gpui::Img {
    let pixels = crate::line_icons::device_pixels(size, scale as f32);
    gpui::img(sign.picture(cx.theme().is_dark(), pixels))
        .absolute()
        .size(px(size))
}

/// The logical size to draw a picture at; small ones are enlarged up to
/// [`SMALLEST_PICTURE`] (upstream `zoomInSmallPreview`).
fn picture_size(picture: &Picture, scale: u32, cell: (u32, u32)) -> (f32, f32) {
    let (w, h) = (
        picture.width as f32 / scale as f32,
        picture.height as f32 / scale as f32,
    );
    let smallest = SMALLEST_PICTURE.min(cell.0.min(cell.1) as f32);
    if w >= smallest || h >= smallest {
        return (w, h);
    }
    let zoom = smallest / w.max(h);
    (w * zoom, h * zoom)
}

/// The width of the longest name plus upstream's `WWW`. Adds up the
/// widths of the characters, as shaping a hundred thousand names would
/// take seconds.
fn longest_name<'a>(names: impl Iterator<Item = &'a str>, font: &Font, window: &Window) -> f32 {
    let text = window.text_system();
    let font = text.resolve_font(font);
    let size = px(TEXT_SIZE);
    let mut widths = std::collections::HashMap::<char, f32>::new();
    let mut width = |c: char| {
        *widths.entry(c).or_insert_with(|| {
            // Characters of other fonts (CJK, emoji) are about a square.
            text.advance(font, size, c)
                .map(|advance| f32::from(advance.width))
                .ok()
                .filter(|w| *w > 0.0)
                .unwrap_or(TEXT_SIZE)
        })
    };
    let ascii: Vec<f32> = (0..128u8).map(|b| width(char::from(b))).collect();
    let longest = names
        .map(|name| {
            name.chars()
                .map(|c| match ascii.get(c as usize) {
                    Some(width) => *width,
                    None => width(c),
                })
                .sum::<f32>()
        })
        .fold(0.0, f32::max);
    longest + 3.0 * ascii[usize::from(b'W')]
}

#[cfg(test)]
mod tests {
    use gpui::size;

    use super::*;

    #[test]
    fn brief_rows_leave_room_for_the_scrollbar() {
        let view = size(px(300.0), px(105.0));
        // Ten files in two columns fit.
        assert_eq!(Grid::brief(150.0, 10, view, ROW_HEIGHT).line, 5);
        // Eleven need a third column, so the scrollbar shows.
        assert_eq!(Grid::brief(150.0, 11, view, ROW_HEIGHT).line, 4);
        assert_eq!(
            Grid::brief(150.0, 3, size(px(300.0), px(5.0)), ROW_HEIGHT).line,
            1
        );
    }

    #[test]
    fn brief_keys() {
        let grid = Grid::brief(100.0, 12, size(px(400.0), px(100.0)), ROW_HEIGHT);
        assert_eq!(grid.line, 5);
        let step = |s, at| grid.step(s, at, 12);
        // Up and down run on into the next column.
        assert_eq!(step(Step::Down, 4), 5);
        assert_eq!(step(Step::Up, 5), 4);
        assert_eq!(step(Step::Down, 11), 11);
        assert_eq!(step(Step::Right, 3), 8);
        // Past the ends: the last and the first file.
        assert_eq!(step(Step::Right, 8), 11);
        assert_eq!(step(Step::Left, 3), 0);
        assert_eq!(step(Step::PageDown, 0), 4);
        assert_eq!(step(Step::PageUp, 2), 0);
        assert_eq!(grid.step(Step::Down, 0, 0), 0);
    }

    #[test]
    fn thumbnail_keys() {
        let grid = Grid::thumbnails((100, 100), size(px(332.0), px(260.0)));
        assert_eq!((grid.line, grid.rows), (3, 2));
        let step = |s, at| grid.step(s, at, 11);
        assert_eq!(step(Step::Right, 2), 3);
        assert_eq!(step(Step::Left, 3), 2);
        assert_eq!(step(Step::Down, 1), 4);
        // Nothing below: the last file. Nothing above: stays.
        assert_eq!(step(Step::Down, 8), 10);
        assert_eq!(step(Step::Up, 1), 1);
        assert_eq!(step(Step::Up, 4), 1);
        assert_eq!(step(Step::PageDown, 1), 7);
        assert_eq!(step(Step::PageUp, 5), 2);
        assert_eq!(step(Step::PageUp, 10), 4);
    }

    #[test]
    fn revealing_columns() {
        // Three and a half columns visible.
        assert_eq!(reveal_column(1, 100.0, 350.0, 0.0), 0.0);
        assert_eq!(reveal_column(3, 100.0, 350.0, 0.0), 100.0);
        assert_eq!(reveal_column(0, 100.0, 350.0, 200.0), 0.0);
        assert_eq!(reveal_column(2, 400.0, 350.0, 0.0), 800.0);
    }
}
