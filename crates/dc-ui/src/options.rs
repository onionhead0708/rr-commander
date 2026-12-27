// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The Options window (`cm_Options`, upstream `TfrmOptions`,
//! `doublecmd/src/foptions.pas`): a page tree on the left, the page on the
//! right, OK / Cancel / Apply. Its pages so far: Fonts (upstream
//! `foptionsfonts.pas`), Tools ▸ Viewer, Editor, Differ
//! (`foptionstools*.pas`), Terminal (`foptionsterminal.pas`) and File
//! operations (`foptionsfileoperations.pas`), Mouse ▸ Drag & drop
//! (`foptionsdragdrop.pas`), Files views ▸ Brief view
//! (`foptionsbriefview.pas`) and Thumbnails (upstream on its Miscellaneous
//! page, `foptionsmisc.pas`), Colors ▸ File types
//! (`foptionsfiletypescolors.pas`). Works on a
//! copy; Apply and OK store it in the settings file and redraw every window.

use dc_config::{
    BriefView, BriefWidth, Color, ExternalTool, FileColor, FileOperations, FolderTabs,
    FolderViewOptions, Font, Fonts, Inherit, ProgressKind, TabDoubleClick, Terminal,
    TerminalCommand, Thumbnails,
};
use dc_core::options::DuplicateRename;
use gpui::{
    AppContext as _, BorrowAppContext as _, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent,
    PathPromptOptions, Render, SharedString, Subscription, Window, div, prelude::*, px, size,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, IndexPath, Root, TitleBar,
    checkbox::Checkbox,
    input::{Input, InputState, Textarea, TextareaState},
    radio::RadioGroup,
    select::{SearchableVec, Select, SelectState},
};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    dialog::button,
    fonts::{Place, UiFont},
    i18n::{tr, trf},
    workspace::Workspace,
};

/// The first entry of the font lists.
const SYSTEM_FONT: &str = "(System font)";
/// Upstream's limits for a font size (`TDCFontOptions.MinValue/MaxValue`).
const SIZES: std::ops::RangeInclusive<f32> = 6.0..=200.0;

impl Workspace {
    /// `cm_Options`: opens the Options window (or raises it).
    pub(crate) fn open_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_options_at(None, None, window, cx);
    }

    /// The Options window with `page` chosen (`cm_ConfigHotKeys`, …).
    pub(crate) fn open_options_page(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_options_at(Some(page), None, window, cx);
    }

    /// `cm_FileAssoc`: the actions for the type of the file under the cursor
    /// (upstream `MakeUsInPositionToWorkWithActiveFile`).
    pub(crate) fn open_file_types(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let file = panel.model().cursor_row().map(|row| {
            let word = match row.entry.is_dir_like() {
                true => dc_config::file_types::FOLDER,
                false => row.ext(),
            };
            (row.name.clone(), word.to_lowercase())
        });
        self.open_options_at(Some(Page::FileAssociations), file, window, cx);
    }

    fn open_options_at(
        &mut self,
        page: Option<Page>,
        file: Option<(String, String)>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let show = move |view: &Entity<OptionsWindow>, window: &mut Window, cx: &mut gpui::App| {
            if let Some(page) = page {
                view.update(cx, |this, cx| {
                    this.page = page;
                    if let Some((name, word)) = &file {
                        this.associations
                            .update(cx, |page, cx| page.show_for(name, word, window, cx));
                    }
                    cx.notify();
                });
            }
        };
        if let Some(handle) = self.options_window
            && handle
                .update(cx, |root, window, cx| {
                    window.activate_window();
                    let view = root
                        .downcast::<Root>()
                        .ok()
                        .map(|root| root.read(cx).view().clone());
                    if let Some(view) = view.and_then(|view| view.downcast().ok()) {
                        show(&view, window, cx);
                    }
                })
                .is_ok()
        {
            return;
        }
        let bounds = gpui::Bounds::centered(None, size(px(900.0), px(600.0)), cx);
        let main = (_window.window_handle(), cx.entity().downgrade());
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(720.0), px(460.0))),
            |window, cx| {
                window.set_window_title(tr("Options — RR Commander"));
                let view = cx.new(|cx| OptionsWindow::new(main, window, cx));
                view.update(cx, |this, cx| window.focus(&this.focus, cx));
                show(&view, window, cx);
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        match opened {
            Ok(handle) => self.options_window = Some(handle.into()),
            Err(err) => tracing::error!("cannot open the Options window: {err:#}"),
        }
    }
}

/// The pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Fonts,
    Viewer,
    Editor,
    Differ,
    Merge,
    Terminal,
    FileOperations,
    DragDrop,
    BriefView,
    Thumbnails,
    FolderViews,
    FileTypes,
    Hotkeys,
    FolderTabs,
    Configuration,
    Behaviors,
    Tooltips,
    FilesViews,
    Language,
    Layout,
    QuickSearch,
    Misc,
    AutoRefresh,
    IgnoreList,
    Git,
    Archivers,
    FileAssociations,
    PanelColors,
    Log,
    /// A page that opens one of the editors of their own.
    Link(Editor),
}

/// The editor windows that have a page in upstream's Options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Editor {
    Columns,
    Plugins,
    Toolbar,
    FavoriteTabs,
    Hotlist,
}

impl Editor {
    /// What the page says, and the button's text.
    fn texts(self) -> (&'static str, &'static str) {
        match self {
            Self::Columns => (
                tr(
                    "Column sets (columns, widths, the file systems they are for) are \
                 edited in their own window, as from a column header's menu.",
                ),
                tr("Edit column sets…"),
            ),
            Self::Plugins => (
                tr(
                    "Plugins of every kind (archives, file systems, columns, search) \
                 are set up in their own window.",
                ),
                tr("Configure plugins…"),
            ),
            Self::Toolbar => (
                tr("The toolbar's buttons are edited in their own window."),
                tr("Edit the toolbar…"),
            ),
            Self::FavoriteTabs => (
                tr("Favorite tabs are edited in their own window."),
                tr("Edit favorite tabs…"),
            ),
            Self::Hotlist => (
                tr("The directory hotlist is edited in its own window."),
                tr("Edit the directory hotlist…"),
            ),
        }
    }
}

/// Upstream's limits for the copy buffer in KiB and the wipe passes.
const BUFFER_KIB: std::ops::RangeInclusive<u32> = 1..=1_048_576;
const WIPE_PASSES: std::ops::RangeInclusive<u32> = 1..=100;
/// Upstream's limits for the brief view's columns and the thumbnails.
const BRIEF_WIDTH: std::ops::RangeInclusive<u32> = 1..=1000;
const BRIEF_COUNT: std::ops::RangeInclusive<u32> = 1..=100;
const THUMB_SIZE: std::ops::RangeInclusive<u32> = 16..=512;
/// Upstream's limit for a tab title's length.
const TITLE_LIMIT: std::ops::RangeInclusive<u32> = 1..=999;
/// How many remembered folders the file may hold (ADR-000100).
const REMEMBERED_FOLDERS: std::ops::RangeInclusive<u32> = 10..=100_000;

/// The whole number in a field, or a message naming `what` and the range.
fn parse_number(
    text: &str,
    range: &std::ops::RangeInclusive<u32>,
    what: &str,
) -> Result<u32, String> {
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|n| range.contains(n))
        .ok_or_else(|| {
            format!(
                "{what} is a number from {} to {}",
                range.start(),
                range.end()
            )
        })
}

/// The page tree: label, the page it shows, indent.
/// In upstream's order (`doublecmd/src/frames/foptionsframe.pas:368`).
const TREE: [(&str, Page, u8); 38] = [
    ("Language", Page::Language, 0),
    ("Behaviors", Page::Behaviors, 0),
    ("Tools", Page::Viewer, 0),
    ("Viewer", Page::Viewer, 1),
    ("Editor", Page::Editor, 1),
    ("Differ", Page::Differ, 1),
    ("Merge", Page::Merge, 1),
    ("Terminal", Page::Terminal, 1),
    ("Fonts", Page::Fonts, 0),
    ("Colors", Page::PanelColors, 0),
    ("File panels", Page::PanelColors, 1),
    ("File types", Page::FileTypes, 1),
    ("Keyboard", Page::Hotkeys, 0),
    ("Hot keys", Page::Hotkeys, 1),
    ("Mouse", Page::DragDrop, 0),
    ("Drag & drop", Page::DragDrop, 1),
    ("Files views", Page::FilesViews, 0),
    ("Brief view", Page::BriefView, 1),
    ("Thumbnails", Page::Thumbnails, 1),
    ("Folder views", Page::FolderViews, 1),
    ("Custom columns", Page::Link(Editor::Columns), 1),
    ("Plugins", Page::Link(Editor::Plugins), 0),
    ("Layout", Page::Layout, 0),
    ("Toolbar", Page::Link(Editor::Toolbar), 0),
    ("File operations", Page::FileOperations, 0),
    ("Folder tabs", Page::FolderTabs, 0),
    ("Favorite tabs", Page::Link(Editor::FavoriteTabs), 1),
    ("Log", Page::Log, 0),
    ("Configuration", Page::Configuration, 0),
    ("Quick search/filter", Page::QuickSearch, 0),
    ("Miscellaneous", Page::Misc, 0),
    ("Auto refresh", Page::AutoRefresh, 0),
    ("Ignore list", Page::IgnoreList, 0),
    // Ours.
    ("Git", Page::Git, 0),
    ("Archivers", Page::Archivers, 0),
    ("Tooltips", Page::Tooltips, 0),
    ("File associations", Page::FileAssociations, 0),
    ("Directory hotlist", Page::Link(Editor::Hotlist), 0),
];

/// The pages in tree order, for Alt+Up/Down.
fn pages() -> Vec<Page> {
    TREE.iter()
        .filter(|(label, ..)| !is_group(label))
        .map(|&(_, page, _)| page)
        .collect()
}

/// Tree rows that only group sub-pages: they open the first one and are
/// not shown as chosen.
fn is_group(label: &str) -> bool {
    matches!(label, "Tools" | "Mouse" | "Colors" | "Keyboard")
}

type FontList = SelectState<SearchableVec<SharedString>>;

/// One line of the Fonts page.
struct FontRow {
    place: Place,
    family: Entity<FontList>,
    size: Entity<InputState>,
    bold: bool,
    italic: bool,
}

/// The form of an external tool (upstream `TfrmOptionsToolBase`).
struct ToolForm {
    enabled: bool,
    path: Entity<InputState>,
    parameters: Entity<InputState>,
    run_in_terminal: bool,
    keep_terminal_open: bool,
}

/// A terminal command line: command and parameters.
struct TerminalForm {
    command: Entity<InputState>,
    parameters: Entity<InputState>,
}

/// The main window and its workspace.
type MainWindow = (gpui::AnyWindowHandle, gpui::WeakEntity<Workspace>);

/// The window.
pub struct OptionsWindow {
    focus: FocusHandle,
    /// The main window, where the editors open.
    main: MainWindow,
    page: Page,
    fonts: Vec<FontRow>,
    viewer: ToolForm,
    editor: ToolForm,
    differ: ToolForm,
    merge: ToolForm,
    /// Just run, run and close, run and stay open.
    terminal: [TerminalForm; 3],
    /// The File operations page: its switches live here, its numbers in
    /// the two fields.
    file_ops: FileOperations,
    buffer_kib: Entity<InputState>,
    wipe_passes: Entity<InputState>,
    /// Brief view and thumbnails: switches here, numbers in the fields.
    brief: BriefView,
    brief_width: Entity<InputState>,
    brief_count: Entity<InputState>,
    thumbs: Thumbnails,
    thumb_width: Entity<InputState>,
    thumb_height: Entity<InputState>,
    /// File types colours: the list, the chosen one, and its fields
    /// (written back when another one is chosen and on Apply).
    colors: Vec<FileColor>,
    color_at: Option<usize>,
    color_form: [Entity<InputState>; 5],
    /// Folder tabs: switches here, the title limit in its field.
    folder_tabs: FolderTabs,
    title_limit: Entity<InputState>,
    /// Sorting and view remembered per folder: switches here, the number
    /// in the field.
    folder_views: FolderViewOptions,
    folder_max: Entity<InputState>,
    /// Layout, and the toolbar's switch shown there.
    layout: dc_config::Layout,
    toolbar_enabled: bool,
    /// Quick search/filter.
    quick: dc_config::QuickSearch,
    /// Miscellaneous.
    misc: dc_config::Misc,
    /// Configuration: what the session file keeps.
    session: dc_config::Session,
    /// Auto refresh: switches here, the excluded folders in their field.
    auto_refresh: dc_config::AutoRefresh,
    exclude_dirs: Entity<InputState>,
    /// Ignore list: the switch, and the masks one per line.
    ignore_enabled: bool,
    ignore_text: Entity<TextareaState>,
    /// Behaviors: masks of hidden drives.
    hidden_drives: Entity<InputState>,
    log: dc_config::Log,
    log_file: Entity<InputState>,
    log_count: Entity<InputState>,
    files_view: dc_config::FilesView,
    date_format: Entity<InputState>,
    /// Tooltips over files.
    file_tooltips: bool,
    /// Git repositories, the program, and whether to forget the trusted ones.
    git: dc_config::Git,
    git_program: Entity<InputState>,
    git_forget: bool,
    /// The language's code; empty for the system's.
    language: String,
    /// Keyboard ▸ Hot keys.
    hotkeys: Entity<crate::hotkeys_page::HotkeysPage>,
    /// Archivers: the external archivers.
    archivers: Entity<crate::archivers_page::ArchiversPage>,
    panel_colors: Entity<crate::panel_colors_page::PanelColorsPage>,
    /// File associations: the user's own actions.
    associations: Entity<crate::file_types_page::FileTypesPage>,
    status: Option<String>,
    /// The page's scroll position, for its scrollbar.
    page_scroll: gpui::ScrollHandle,
    /// The page tree's scroll position (it outgrows small windows).
    tree_scroll: gpui::ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

/// What a size field holds: 0 for empty, else a size within [`SIZES`].
fn parse_size(text: &str) -> Result<f32, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(0.0);
    }
    text.replace(',', ".")
        .parse::<f32>()
        .ok()
        .filter(|size| SIZES.contains(size))
        .ok_or(())
}

/// How a size shows in its field.
fn size_text(size: f32) -> String {
    if size <= 0.0 {
        String::new()
    } else if size.fract() == 0.0 {
        format!("{size:.0}")
    } else {
        size.to_string()
    }
}

impl OptionsWindow {
    fn new(main: MainWindow, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Config::get(cx).settings.clone();
        let mut families: Vec<String> = cx.text_system().all_font_names();
        families.sort_by_key(|name| name.to_lowercase());
        families.dedup();
        let mut names: Vec<SharedString> = vec![SYSTEM_FONT.into()];
        names.extend(families.into_iter().map(SharedString::from));

        let mut subscriptions = Vec::new();
        let fonts = Place::ALL
            .iter()
            .map(|&place| {
                let setting = place.setting(&settings.fonts);
                let at = names
                    .iter()
                    .position(|name| !setting.name.is_empty() && name.as_ref() == setting.name)
                    .unwrap_or(0);
                let list = names.clone();
                let family = cx.new(|cx| {
                    SelectState::new(
                        SearchableVec::new(list),
                        Some(IndexPath::new(at)),
                        window,
                        cx,
                    )
                    .searchable(true)
                });
                subscriptions.push(cx.observe(&family, |_, _, cx| cx.notify()));
                let size = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("default")
                        .default_value(size_text(setting.size))
                });
                subscriptions.push(cx.observe(&size, |_, _, cx| cx.notify()));
                FontRow {
                    place,
                    family,
                    size,
                    bold: setting.bold,
                    italic: setting.italic,
                }
            })
            .collect();

        let mut text = |value: &str, hint: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value.to_owned())
            })
        };
        let mut tool = |tool: &ExternalTool, cx: &mut Context<Self>| ToolForm {
            enabled: tool.enabled,
            path: text(&tool.path, "the program", cx),
            parameters: text(&tool.parameters, "%p for the file, else it goes last", cx),
            run_in_terminal: tool.run_in_terminal,
            keep_terminal_open: tool.keep_terminal_open,
        };
        let viewer = tool(&settings.viewer, cx);
        let editor = tool(&settings.editor, cx);
        let differ = tool(&settings.differ, cx);
        let mut merge = tool(&settings.merge, cx);
        merge.parameters = text(
            &settings.merge.parameters,
            "such as {mine} {base} {theirs} {result}",
            cx,
        );
        let mut line = |command: &TerminalCommand, cx: &mut Context<Self>| TerminalForm {
            command: text(&command.command, "found on the system", cx),
            parameters: text(&command.parameters, "{command} for the command", cx),
        };
        let t = &settings.terminal;
        let terminal = [
            line(&t.just_run, cx),
            line(&t.run_and_close, cx),
            line(&t.run_and_stay_open, cx),
        ];
        let buffer_kib = text(
            &(settings.file_operations.buffer_size / 1024)
                .max(1)
                .to_string(),
            "KiB",
            cx,
        );
        let wipe_passes = text(&settings.file_operations.wipe_passes.to_string(), "1", cx);
        let b = settings.brief_view;
        let brief_width = text(&b.fixed_width.to_string(), "pixels", cx);
        let brief_count = text(&b.fixed_count.to_string(), "columns", cx);
        let th = settings.thumbnails;
        let thumb_width = text(&th.width.to_string(), "pixels", cx);
        let thumb_height = text(&th.height.to_string(), "pixels", cx);
        let title_limit = text(&settings.folder_tabs.title_limit.to_string(), "32", cx);
        let folder_max = text(&settings.folder_views.max_folders.to_string(), "2000", cx);
        let exclude_dirs = text(
            &settings.auto_refresh.exclude_dirs,
            "/mnt/slow;/media/me/usb",
            cx,
        );
        let log_file = text(&settings.log.file, "dblcmdr.log beside the settings", cx);
        let log_count = text(&settings.log.keep_files.to_string(), "0", cx);
        let colors = settings.file_colors.clone();
        let color_at = (!colors.is_empty()).then_some(0);
        let first = colors.first().cloned().unwrap_or_else(new_color);
        let color_form = [
            text(&first.name, "a name", cx),
            text(&first.masks, "*.zip;*.7z", cx),
            text(&first.attributes, "any, e.g. d* for folders", cx),
            text(&first.light.to_string(), "#rrggbb, default or none", cx),
            text(&first.dark.to_string(), "#rrggbb, default or none", cx),
        ];
        for input in &color_form {
            subscriptions.push(cx.observe(input, |_, _, cx| cx.notify()));
        }
        let ignore_lines = settings.ignore_list.masks.join("\n");
        let ignore_text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("*.bak;*~\nnode_modules/\n/home/*/secret")
                .default_value(ignore_lines)
        });
        let hidden_drives = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("/snap/*;/dev/loop*")
                .default_value(settings.behavior.hidden_drives.clone())
        });
        subscriptions.push(cx.observe(&hidden_drives, |_, _, cx| cx.notify()));
        let git_program = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("git")
                .default_value(settings.git.program.clone())
        });
        subscriptions.push(cx.observe(&git_program, |_, _, cx| cx.notify()));
        let date_format = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("yyyy-mm-dd hh:nn")
                .default_value(settings.files_view.date_format.clone())
        });
        subscriptions.push(cx.observe(&date_format, |_, _, cx| cx.notify()));
        Self {
            focus: cx.focus_handle(),
            main,
            hidden_drives,
            log_file,
            log_count,
            log: settings.log.clone(),
            files_view: settings.files_view.clone(),
            date_format,
            file_tooltips: settings.tooltips.files,
            git: settings.git.clone(),
            git_program,
            git_forget: false,
            language: settings.language.clone(),
            page: Page::Viewer,
            fonts,
            viewer,
            editor,
            differ,
            merge,
            terminal,
            file_ops: settings.file_operations.clone(),
            buffer_kib,
            wipe_passes,
            brief: b,
            brief_width,
            brief_count,
            thumbs: th,
            thumb_width,
            thumb_height,
            colors,
            color_at,
            color_form,
            folder_tabs: settings.folder_tabs,
            title_limit,
            folder_views: settings.folder_views.clone(),
            folder_max,
            layout: settings.layout,
            toolbar_enabled: settings.toolbar.enabled,
            quick: settings.quick_search,
            misc: settings.misc,
            session: settings.session,
            auto_refresh: settings.auto_refresh.clone(),
            exclude_dirs,
            ignore_enabled: settings.ignore_list.enabled,
            ignore_text,
            hotkeys: cx
                .new(|cx| crate::hotkeys_page::HotkeysPage::new(&settings.hotkeys, window, cx)),
            panel_colors: cx.new(|cx| {
                let colors = settings.panel_colors.clone();
                crate::panel_colors_page::PanelColorsPage::new(colors, window, cx)
            }),
            associations: cx.new(|cx| {
                crate::file_types_page::FileTypesPage::new(settings.file_types.clone(), window, cx)
            }),
            archivers: cx.new(|cx| {
                crate::archivers_page::ArchiversPage::new(
                    crate::archives::stored_multiarc(),
                    window,
                    cx,
                )
            }),
            status: None,
            page_scroll: gpui::ScrollHandle::new(),
            tree_scroll: gpui::ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    /// The font a Fonts line stands for now, or what is wrong with it.
    fn row_font(row: &FontRow, cx: &gpui::App) -> Result<Font, String> {
        let name = row
            .family
            .read(cx)
            .selected_value()
            .filter(|name| name.as_ref() != SYSTEM_FONT)
            .map(|name| name.to_string())
            .unwrap_or_default();
        let size = parse_size(&row.size.read(cx).value()).map_err(|()| {
            format!(
                "{}: the size is a number from {} to {}",
                row.place.label(),
                SIZES.start(),
                SIZES.end()
            )
        })?;
        Ok(Font {
            name,
            size,
            bold: row.bold,
            italic: row.italic,
        })
    }

    fn tool_value(form: &ToolForm, cx: &gpui::App) -> ExternalTool {
        ExternalTool {
            enabled: form.enabled,
            path: form.path.read(cx).value().trim().to_owned(),
            parameters: form.parameters.read(cx).value().trim().to_owned(),
            run_in_terminal: form.run_in_terminal,
            keep_terminal_open: form.keep_terminal_open,
        }
    }

    /// The File operations page's settings, or what is wrong with them.
    fn file_ops_value(&self, cx: &gpui::App) -> Result<FileOperations, String> {
        let number = |input: &Entity<InputState>, range, what| {
            parse_number(&input.read(cx).value(), range, what)
                .map_err(|m| trf!("File operations: {m}", m))
        };
        let mut ops = self.file_ops.clone();
        ops.buffer_size = number(&self.buffer_kib, &BUFFER_KIB, "the buffer size")? * 1024;
        ops.wipe_passes = number(&self.wipe_passes, &WIPE_PASSES, "the number of wipe passes")?;
        Ok(ops)
    }

    /// The chosen colour entry as its fields say, or what is wrong.
    fn color_entry(&self, cx: &gpui::App) -> Result<FileColor, String> {
        let [name, masks, attributes, light, dark] = self
            .color_form
            .each_ref()
            .map(|i| i.read(cx).value().trim().to_owned());
        let colour = |text: &str, which: &str| {
            text.parse::<Color>().map_err(|_| {
                trf!(
                    "File types: the {which} colour is #rrggbb, default or none",
                    which
                )
            })
        };
        Ok(FileColor {
            name,
            masks,
            attributes,
            light: colour(&light, "light")?,
            dark: colour(&dark, "dark")?,
        })
    }

    /// Writes the fields into the chosen entry: whether they were valid.
    fn commit_color(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.color_at else {
            return true;
        };
        match self.color_entry(cx) {
            Ok(entry) => {
                self.colors[at] = entry;
                true
            }
            Err(message) => {
                self.status = Some(message);
                cx.notify();
                false
            }
        }
    }

    /// Chooses entry `at` (after keeping the fields of the one before).
    fn choose_color(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.commit_color(cx) {
            return;
        }
        self.color_at = at;
        let entry = at
            .and_then(|at| self.colors.get(at).cloned())
            .unwrap_or_else(new_color);
        let values = [
            entry.name,
            entry.masks,
            entry.attributes,
            entry.light.to_string(),
            entry.dark.to_string(),
        ];
        for (input, value) in self.color_form.iter().zip(values) {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.notify();
    }

    /// The Files views pages' settings, or what is wrong with them.
    fn views_value(&self, cx: &gpui::App) -> Result<(BriefView, Thumbnails), String> {
        let number = |input: &Entity<InputState>, range, what| {
            parse_number(&input.read(cx).value(), range, what)
        };
        let mut brief = self.brief;
        brief.fixed_width = number(&self.brief_width, &BRIEF_WIDTH, tr("Brief view: the width"))?;
        brief.fixed_count = number(
            &self.brief_count,
            &BRIEF_COUNT,
            tr("Brief view: the number of columns"),
        )?;
        let mut thumbs = self.thumbs;
        thumbs.width = number(&self.thumb_width, &THUMB_SIZE, tr("Thumbnails: the width"))?;
        thumbs.height = number(
            &self.thumb_height,
            &THUMB_SIZE,
            tr("Thumbnails: the height"),
        )?;
        Ok((brief, thumbs))
    }

    /// The form's settings, or the first thing wrong with them.
    fn values(&self, cx: &gpui::App) -> Result<(Fonts, [ExternalTool; 4], Terminal), String> {
        let mut fonts = Fonts::default();
        for row in &self.fonts {
            *row.place.setting_mut(&mut fonts) = Self::row_font(row, cx)?;
        }
        let tools = [
            Self::tool_value(&self.viewer, cx),
            Self::tool_value(&self.editor, cx),
            Self::tool_value(&self.differ, cx),
            Self::tool_value(&self.merge, cx),
        ];
        let names = [tr("Viewer"), tr("Editor"), tr("Differ"), tr("Merge")];
        for (tool, name) in tools.iter().zip(names) {
            if tool.enabled && tool.path.is_empty() {
                return Err(format!("{name}: enter the program, or do not use one"));
            }
        }
        let merge = &tools[3];
        if merge.enabled && !merge.parameters.is_empty() && !merge.parameters.contains("{result}") {
            return Err(tr("Merge: the parameters need {result}, the file to write").to_owned());
        }
        let line = |form: &TerminalForm| TerminalCommand {
            command: form.command.read(cx).value().trim().to_owned(),
            parameters: form.parameters.read(cx).value().trim().to_owned(),
        };
        let terminal = Terminal {
            just_run: line(&self.terminal[0]),
            run_and_close: line(&self.terminal[1]),
            run_and_stay_open: line(&self.terminal[2]),
        };
        Ok((fonts, tools, terminal))
    }

    /// Stores the form in the settings: whether it could.
    fn apply(&mut self, cx: &mut Context<Self>) -> bool {
        let (fonts, [viewer, editor, differ, merge], terminal) = match self.values(cx) {
            Ok(values) => values,
            Err(message) => {
                self.status = Some(message);
                cx.notify();
                return false;
            }
        };
        let file_ops = match self.file_ops_value(cx) {
            Ok(ops) => ops,
            Err(message) => {
                self.status = Some(message);
                cx.notify();
                return false;
            }
        };
        let (brief, thumbs) = match self.views_value(cx) {
            Ok(views) => views,
            Err(message) => {
                self.status = Some(message);
                cx.notify();
                return false;
            }
        };
        if !self.commit_color(cx) {
            return false;
        }
        let mut folder_tabs = self.folder_tabs;
        match parse_number(
            &self.title_limit.read(cx).value(),
            &TITLE_LIMIT,
            tr("Folder tabs: the title length"),
        ) {
            Ok(limit) => folder_tabs.title_limit = limit,
            Err(message) => {
                self.status = Some(message);
                cx.notify();
                return false;
            }
        }
        let mut folder_views = self.folder_views.clone();
        match parse_number(
            &self.folder_max.read(cx).value(),
            &REMEMBERED_FOLDERS,
            tr("Folder views: the number of folders"),
        ) {
            Ok(max) => folder_views.max_folders = max as usize,
            Err(message) => {
                self.status = Some(message);
                cx.notify();
                return false;
            }
        }
        let mut log = self.log.clone();
        log.file = self.log_file.read(cx).value().trim().to_owned();
        match self.log_count.read(cx).value().trim().parse() {
            Ok(count) => log.keep_files = count,
            Err(_) => {
                self.status = Some(tr("Log: the number of files is a whole number").into());
                cx.notify();
                return false;
            }
        }
        let panel_colors = match self.panel_colors.read(cx).value(cx) {
            Ok(colors) => colors,
            Err(message) => {
                self.status = Some(message);
                cx.notify();
                return false;
            }
        };
        let associations = self.associations.update(cx, |page, cx| page.value(cx));
        let file_types = match associations {
            Ok(types) => types,
            Err(message) => {
                self.status = Some(message);
                cx.notify();
                return false;
            }
        };
        let archivers = match self.archivers.update(cx, |page, cx| page.value(cx)) {
            Ok(list) => list,
            Err(message) => {
                self.status = Some(message);
                cx.notify();
                return false;
            }
        };
        let archivers_changed = archivers != crate::archives::stored_multiarc();
        let colors = self.colors.clone();
        let hotkeys = self.hotkeys.read(cx).value();
        let quick = self.quick;
        let misc = self.misc;
        let session = self.session;
        let (layout, toolbar_enabled) = (self.layout, self.toolbar_enabled);
        let hidden_drives = self.hidden_drives.read(cx).value().trim().to_owned();
        let mut files_view = self.files_view.clone();
        files_view.date_format = self.date_format.read(cx).value().trim().to_owned();
        crate::format::configure(&files_view);
        let file_tooltips = self.file_tooltips;
        let mut git = self.git.clone();
        git.program = self.git_program.read(cx).value().trim().to_owned();
        let forget = std::mem::take(&mut self.git_forget);
        let language = self.language.clone();
        let mut auto_refresh = self.auto_refresh.clone();
        auto_refresh.exclude_dirs = self.exclude_dirs.read(cx).value().trim().to_owned();
        let ignore_list = dc_config::IgnoreList {
            enabled: self.ignore_enabled,
            masks: self
                .ignore_text
                .read(cx)
                .value()
                .lines()
                .map(str::trim_end)
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned)
                .collect(),
        };
        let saved = cx.update_global::<Config, _>(|config, _| {
            config.file_colors = crate::colors::FileColors::new(&colors);
            let s = &mut config.settings;
            s.file_colors = colors;
            s.hotkeys = hotkeys;
            s.folder_tabs = folder_tabs;
            s.folder_views = folder_views;
            s.auto_refresh = auto_refresh;
            s.quick_search = quick;
            s.misc = misc;
            s.session = session;
            s.behavior.hidden_drives = hidden_drives;
            s.files_view = files_view;
            s.file_types = file_types;
            s.panel_colors = panel_colors;
            let log_changed = s.log != log;
            s.log = log;
            s.tooltips.files = file_tooltips;
            // Trusted in the main window, perhaps since this one opened.
            git.trusted = match forget {
                true => Vec::new(),
                false => std::mem::take(&mut s.git.trusted),
            };
            s.git = git;
            s.language = language;
            // Changed in the main window, perhaps since this one opened.
            s.layout = dc_config::Layout {
                horizontal_panels: s.layout.horizontal_panels,
                splitter: s.layout.splitter,
                folder_tree: s.layout.folder_tree,
                tree_width: s.layout.tree_width,
                ..layout
            };
            s.toolbar.enabled = toolbar_enabled;
            let ignore_changed = s.ignore_list != ignore_list;
            s.ignore_list = ignore_list;
            s.brief_view = brief;
            s.thumbnails = thumbs;
            s.file_operations = file_ops;
            s.fonts = fonts;
            s.viewer = viewer;
            s.editor = editor;
            s.differ = differ;
            s.merge = merge;
            s.terminal = terminal;
            if ignore_changed {
                config.update_ignore();
            }
            if log_changed {
                crate::log_file::configure(config);
            }
            config.save().map_err(|err| err.to_string())?;
            if archivers_changed {
                crate::archives::save_multiarc(config, archivers)
                    .map_err(|err| format!("multiarc.ini: {err}"))?;
            }
            Ok::<(), String>(())
        });
        // Every window draws with the new fonts; the panels take the
        // ignore list again.
        self.refresh_ignore(cx);
        cx.refresh_windows();
        match saved {
            Ok(()) => {
                self.status = Some(tr("Saved.").into());
                cx.notify();
                true
            }
            Err(err) => {
                self.status = Some(trf!("Not saved: {err}", err));
                cx.notify();
                false
            }
        }
    }

    fn browse(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Choose").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            this.update_in(cx, |this, window, cx| match chosen {
                Ok(Ok(Some(paths))) => {
                    let Some(path) = paths.first() else { return };
                    let Some(form) = this.tool_mut(page) else {
                        return;
                    };
                    form.enabled = true;
                    let text = path.display().to_string();
                    form.path
                        .update(cx, |input, cx| input.set_value(text, window, cx));
                    cx.notify();
                }
                Ok(Err(err)) => {
                    tracing::warn!("file chooser: {err}");
                    this.status = Some(tr("No file chooser here: type the program's path.").into());
                    cx.notify();
                }
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn tool_mut(&mut self, page: Page) -> Option<&mut ToolForm> {
        match page {
            Page::Viewer => Some(&mut self.viewer),
            Page::Editor => Some(&mut self.editor),
            Page::Differ => Some(&mut self.differ),
            Page::Merge => Some(&mut self.merge),
            _ => None,
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        match ks.key.as_str() {
            "escape" if !ks.modifiers.modified() => window.remove_window(),
            "up" | "down" if ks.modifiers.alt => {
                let pages = pages();
                let at = pages.iter().position(|p| *p == self.page).unwrap_or(0);
                let next = if ks.key == "up" {
                    at.saturating_sub(1)
                } else {
                    (at + 1).min(pages.len() - 1)
                };
                self.page = pages[next];
                self.page_scroll.set_offset(gpui::Point::default());
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_fonts(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let mut page = div().flex().flex_col().gap_3();
        for (index, row) in self.fonts.iter().enumerate() {
            let preview = match Self::row_font(row, cx) {
                Ok(font) => UiFont::new(&font, row.place)
                    .apply(div())
                    .min_h(px(24.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(tr("AaBbYyZz 0123 — Screenshot.png"))
                    .into_any_element(),
                Err(message) => div()
                    .text_color(theme.danger)
                    .child(message)
                    .into_any_element(),
            };
            let (bold, italic) = (row.bold, row.italic);
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(row.place.label()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(260.0))
                                    .child(Select::new(&row.family).menu_max_h(px(320.0))),
                            )
                            .child(div().text_color(theme.muted_foreground).child(tr("Size")))
                            .child(div().w(px(70.0)).child(Input::new(&row.size)))
                            .child(
                                Checkbox::new(("bold", index))
                                    .label(tr("Bold"))
                                    .checked(bold)
                                    .on_click(cx.listener(move |this, _: &bool, _, cx| {
                                        this.fonts[index].bold = !bold;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new(("italic", index))
                                    .label(tr("Italic"))
                                    .checked(italic)
                                    .on_click(cx.listener(move |this, _: &bool, _, cx| {
                                        this.fonts[index].italic = !italic;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(preview),
            );
        }
        page.into_any_element()
    }

    fn render_tool(&self, page: Page, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let (form, what) = match page {
            Page::Viewer => (&self.viewer, tr("Use an external viewer (F3)")),
            Page::Editor => (&self.editor, tr("Use an external editor (F4)")),
            Page::Merge => (
                &self.merge,
                tr("Use an external merge tool for git's conflicts"),
            ),
            _ => (&self.differ, tr("Use an external differ")),
        };
        let fallback = match page {
            Page::Viewer => {
                tr("When not used, F3 opens the file with the desktop's default application.")
            }
            Page::Editor => {
                tr("When not used, F4 opens the file with the default application for text.")
            }
            Page::Merge => tr(
                "When not used, the differ merges if it is OxideMerge, Meld, KDiff3 or WinMerge, \
                 else one of these found on the system. They need no parameters. For others, \
                 {mine}, {base}, {theirs} and {result} stand for the files.",
            ),
            _ => tr("When not used, a differ found on the system is started."),
        };
        let label = |text: &'static str| {
            div()
                .w(px(100.0))
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let check = |id: &'static str,
                     text: &'static str,
                     checked: bool,
                     which: fn(&mut ToolForm) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(checked)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    if let Some(form) = this.tool_mut(page) {
                        let value = which(form);
                        *value = !*value;
                    }
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(check("use", what, form.enabled, |f| &mut f.enabled))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(label(tr("Program")))
                    .child(div().flex_1().child(Input::new(&form.path)))
                    .child(
                        button(&theme, "browse".into(), tr("Browse…").into(), false).on_click(
                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.browse(page, window, cx)
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(label(tr("Parameters")))
                    .child(div().flex_1().child(Input::new(&form.parameters))),
            )
            // We wait for the merge tool, which a terminal does not let us.
            .when(page != Page::Merge, |tool| {
                tool.child(check(
                    "terminal",
                    tr("Run in terminal"),
                    form.run_in_terminal,
                    |f| &mut f.run_in_terminal,
                ))
                .child(check(
                    "keep",
                    tr("Keep the terminal open afterwards"),
                    form.keep_terminal_open,
                    |f| &mut f.keep_terminal_open,
                ))
            })
            .child(div().text_color(theme.muted_foreground).child(fallback))
            .into_any_element()
    }

    fn render_terminal(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let titles = [
            tr("Command for just running a terminal (F9):"),
            tr("Command for running a command in a terminal and closing it afterwards:"),
            tr("Command for running a command in a terminal that stays open:"),
        ];
        let label = |text: &'static str| {
            div()
                .w(px(100.0))
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let mut page = div().flex().flex_col().gap_4();
        for (form, title) in self.terminal.iter().zip(titles) {
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().font_weight(gpui::FontWeight::BOLD).child(title))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(label(tr("Command")))
                            .child(div().flex_1().child(Input::new(&form.command))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(label(tr("Parameters")))
                            .child(div().flex_1().child(Input::new(&form.parameters))),
                    ),
            );
        }
        page.child(div().text_color(theme.muted_foreground).child(
            "An empty command uses a terminal found on the system, as before. \
             {command} in the parameters stands for the command to run.",
        ))
        .into_any_element()
    }
}

impl OptionsWindow {
    /// Upstream `TfrmOptionsFileOperations`, without what dblcmdr does not
    /// have (log window, tab select panel in the copy dialog, hash buffer,
    /// rename selecting the name only). The copy dialog's own options
    /// (overwrite, links, attributes) stay in that dialog.
    fn render_file_operations(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let ops = &self.file_ops;
        let title = |text: &'static str| div().font_weight(gpui::FontWeight::BOLD).child(text);
        let check =
            |id: &'static str, text: &'static str, which: fn(&mut FileOperations) -> &mut bool| {
                let mut copy = self.file_ops.clone();
                let checked = *which(&mut copy);
                Checkbox::new(id)
                    .label(text)
                    .checked(checked)
                    .on_click(cx.listener(move |this, _: &bool, _, cx| {
                        let value = which(&mut this.file_ops);
                        *value = !*value;
                        cx.notify();
                    }))
            };
        let number = |text: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().w(px(260.0)).flex_none().child(text))
                .child(div().w(px(100.0)).child(Input::new(input)))
        };
        const KINDS: [ProgressKind; 3] = [
            ProgressKind::SeparateWindow,
            ProgressKind::SeparateWindowMinimized,
            ProgressKind::OperationsPanel,
        ];
        const STYLES: [DuplicateRename; 3] = [
            DuplicateRename::LegacyWithCopy,
            DuplicateRename::LikeWindows7,
            DuplicateRename::LikeTotalCommander,
        ];
        let kind_at = KINDS.iter().position(|k| *k == ops.progress_kind);
        let style_at = STYLES.iter().position(|k| *k == ops.duplicate_rename);
        let c = |id, text, which| check(id, text, which);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(title(tr("User interface")))
            .child(tr("Show the progress of operations at first in:"))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("progress")
                        .children([
                            "a separate window",
                            "a minimized separate window",
                            "the operations strip only",
                        ])
                        .selected_index(kind_at)
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.file_ops.progress_kind = KINDS[*at];
                            cx.notify();
                        })),
                ),
            )
            .child(c("drop-ro", tr("Drop the read-only flag on copies"), |o| {
                &mut o.drop_read_only
            }))
            .child(c(
                "trash",
                tr("Delete to the trash (Shift reverses this)"),
                |o| &mut o.use_trash,
            ))
            .child(div().pt_2().child(tr("Show a confirmation window for:")))
            .child(
                div()
                    .pl_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(c("c-copy", tr("Copying"), |o| &mut o.confirmations.copy))
                    .child(c("c-move", tr("Moving"), |o| &mut o.confirmations.move_))
                    .child(c("c-delete", tr("Deleting"), |o| {
                        &mut o.confirmations.delete
                    }))
                    .child(c("c-trash", tr("Deleting to the trash"), |o| {
                        &mut o.confirmations.delete_to_trash
                    }))
                    .child(c("c-ro", tr("Deleting read-only files"), |o| {
                        &mut o.confirmations.delete_read_only
                    }))
                    .child(c("c-hidden", tr("Deleting hidden files"), |o| {
                        &mut o.confirmations.delete_hidden_system
                    }))
                    .child(c("c-verify", tr("Verifying checksums"), |o| {
                        &mut o.confirmations.verify_checksum
                    }))
                    .child(c("c-test", tr("Testing archives"), |o| {
                        &mut o.confirmations.test_archive
                    })),
            )
            .child(div().pt_3().child(title(tr("Executing operations"))))
            .child(number(
                tr("Buffer size for file operations (KiB):"),
                &self.buffer_kib,
            ))
            .child(number(tr("Number of wipe passes:"), &self.wipe_passes))
            .child(c(
                "comments",
                tr("Process comments with files and folders (descript.ion)"),
                |o| &mut o.process_comments,
            ))
            .child(c(
                "skip",
                tr("Skip errors of file operations without asking"),
                |o| &mut o.skip_errors,
            ))
            .child(div().pt_2().child(tr("Duplicated name auto-rename style:")))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("dup-style")
                        .children([
                            tr("DC legacy: Copy (x) filename.ext"),
                            tr("Windows: filename (x).ext"),
                            tr("Other: filename(x).ext"),
                        ])
                        .selected_index(style_at)
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.file_ops.duplicate_rename = STYLES[*at];
                            cx.notify();
                        })),
                ),
            )
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "Overwriting, links, copied attributes and verifying: Options in the copy dialog (F5, then F2).",
            )))
            .into_any_element()
    }
}

impl OptionsWindow {
    /// Upstream `TfrmOptionsDragDrop`: its dialog switch, plus the drop
    /// effect without keys, which upstream keeps only in the config file
    /// (`DefaultDropEffect`). Text drops into panels are not supported, so
    /// their formats are left out.
    fn render_drag_drop(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let ops = &self.file_ops;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Checkbox::new("dialog-on-drop")
                    .label(tr("Show the copy/move dialog after a drop"))
                    .checked(ops.dialog_on_drop)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.file_ops.dialog_on_drop = !this.file_ops.dialog_on_drop;
                        cx.notify();
                    })),
            )
            .child(div().pt_2().child(tr("A drop without modifier keys:")))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("drop-effect")
                        .children([
                            "copies (Shift or Ctrl moves)",
                            "moves (Shift or Ctrl copies)",
                        ])
                        .selected_index(Some(usize::from(!ops.drop_copies)))
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.file_ops.drop_copies = *at == 0;
                            cx.notify();
                        })),
                ),
            )
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "Alt or the right mouse button asks: Copy, Move or Link. Ctrl+Shift links.",
            )))
            .into_any_element()
    }
}

/// A label and a short number field on one line.
fn number_row(text: &'static str, input: &Entity<InputState>) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(div().w(px(220.0)).flex_none().child(text))
        .child(div().w(px(100.0)).child(Input::new(input)))
}

impl OptionsWindow {
    /// Upstream `TfrmOptionsBriefView`.
    fn render_brief_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        const WIDTHS: [BriefWidth; 3] = [
            BriefWidth::Auto,
            BriefWidth::FixedWidth,
            BriefWidth::FixedCount,
        ];
        let at = WIDTHS.iter().position(|w| *w == self.brief.columns);
        let title = |text: &'static str| div().font_weight(gpui::FontWeight::BOLD).child(text);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(title(tr("Show file extensions")))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("brief-ext")
                        .children([
                            "directly after the name",
                            "aligned at the column's right edge",
                        ])
                        .selected_index(Some(usize::from(self.brief.align_extensions)))
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.brief.align_extensions = *at == 1;
                            cx.notify();
                        })),
                ),
            )
            .child(div().pt_3().child(title(tr("Column size"))))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("brief-width")
                        .children([
                            "auto (the longest name)",
                            "fixed column width",
                            "fixed number of columns",
                        ])
                        .selected_index(at)
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.brief.columns = WIDTHS[*at];
                            cx.notify();
                        })),
                ),
            )
            .child(
                div()
                    .pt_2()
                    .child(number_row(tr("Column width (pixels):"), &self.brief_width)),
            )
            .child(number_row(tr("Number of columns:"), &self.brief_count))
            .into_any_element()
    }

    /// Upstream's thumbnail group of `TfrmOptionsMisc`.
    fn render_thumbnails(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(number_row(
                tr("Thumbnail width (pixels):"),
                &self.thumb_width,
            ))
            .child(number_row(
                tr("Thumbnail height (pixels):"),
                &self.thumb_height,
            ))
            .child(
                Checkbox::new("thumb-save")
                    .label(tr("Keep made thumbnails in the desktop's thumbnail cache"))
                    .checked(self.thumbs.save)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.thumbs.save = !this.thumbs.save;
                        cx.notify();
                    })),
            )
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "The cache is shared with the file manager of the desktop.",
            )))
            .into_any_element()
    }
}

/// A new File types entry (upstream's Add: no name, black).
fn new_color() -> FileColor {
    FileColor {
        name: String::new(),
        masks: "*".into(),
        attributes: String::new(),
        light: Color::Default,
        dark: Color::Default,
    }
}

/// How a colour looks on screen; `None` for theme colours.
impl OptionsWindow {
    /// Upstream `TfrmOptionsFileTypesColors`: the categories in their order
    /// (the first that matches a file colours it), Up/Down in place of
    /// upstream's drag sorting, and a light and a dark colour per entry.
    fn render_file_types(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let dark = theme.is_dark();
        // The chosen entry shows as its fields say now.
        let live = self.color_entry(cx).ok();
        let mut list = div()
            .id("color-list")
            .w(px(200.0))
            .h(px(280.0))
            .flex_none()
            .overflow_y_scroll()
            .border_1()
            .border_color(theme.border);
        for (index, entry) in self.colors.iter().enumerate() {
            let chosen = self.color_at == Some(index);
            let shown = if chosen {
                live.as_ref().unwrap_or(entry)
            } else {
                entry
            };
            let color = crate::panel_colors::fixed(if dark { shown.dark } else { shown.light });
            let name = if shown.name.is_empty() {
                shown.masks.clone()
            } else {
                shown.name.clone()
            };
            list = list.child(
                div()
                    .id(("color", index))
                    .h(px(22.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(chosen, |row| row.bg(theme.list_active))
                    .when(!chosen, |row| row.hover(|row| row.bg(theme.list_hover)))
                    .when_some(color, |row, color| row.text_color(color))
                    .child(name)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.choose_color(Some(index), window, cx)
                    })),
            );
        }
        let act =
            |id: &'static str, text: &'static str| button(&theme, id.into(), text.into(), false);
        let buttons = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(act("c-add", tr("Add")).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    if !this.commit_color(cx) {
                        return;
                    }
                    this.colors.push(new_color());
                    this.color_at = None;
                    this.choose_color(Some(this.colors.len() - 1), window, cx);
                },
            )))
            .child(act("c-delete", tr("Delete")).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    let Some(at) = this.color_at else { return };
                    this.colors.remove(at);
                    this.color_at = None;
                    let next = (!this.colors.is_empty()).then(|| at.min(this.colors.len() - 1));
                    this.choose_color(next, window, cx);
                },
            )))
            .child(
                act("c-up", tr("Up"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.move_color(-1, cx))),
            )
            .child(
                act("c-down", tr("Down"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.move_color(1, cx))),
            );
        let labels = [
            tr("Name"),
            tr("Masks"),
            tr("Attributes"),
            tr("Light colour"),
            tr("Dark colour"),
        ];
        let mut form = div().flex_1().min_w_0().flex().flex_col().gap_2();
        if self.color_at.is_some() {
            let colours = live.as_ref().map(|e| [e.light, e.dark]);
            for (index, (input, label)) in self.color_form.iter().zip(labels).enumerate() {
                let swatch = colours
                    .and_then(|c| index.checked_sub(3).map(|i| c[i]))
                    .map(|c| {
                        div()
                            .size(px(20.0))
                            .flex_none()
                            .border_1()
                            .border_color(theme.border)
                            .when_some(crate::panel_colors::fixed(c), |d, c| d.bg(c))
                    });
                form = form.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(90.0)).flex_none().child(label))
                        .child(div().flex_1().child(Input::new(input)))
                        .children(swatch),
                );
            }
        } else {
            form = form.child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(tr("No category chosen.")),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().font_weight(gpui::FontWeight::BOLD).child(tr(
                "File types colours (the first category that matches a file colours it)",
            )))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .child(list)
                    .child(buttons)
                    .child(form),
            )
            .child(div().text_color(theme.muted_foreground).child(tr(
                "Masks are separated by ; (e.g. *.zip;*.7z). Attributes like d* match \
                 folders. \"default\" keeps the theme's text colour.",
            )))
            .into_any_element()
    }

    /// Moves the chosen entry up (`-1`) or down (`1`).
    fn move_color(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(at) = self.color_at else { return };
        if !self.commit_color(cx) {
            return;
        }
        let Some(to) = at
            .checked_add_signed(by)
            .filter(|to| *to < self.colors.len())
        else {
            return;
        };
        self.colors.swap(at, to);
        self.color_at = Some(to);
        cx.notify();
    }
}

impl OptionsWindow {
    /// A page for an editor of its own: a sentence and a button.
    fn render_link(&self, editor: Editor, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let (text, label) = editor.texts();
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap_3()
            .child(text)
            .child(
                button(&theme, "open-editor".into(), label.into(), false).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.open_editor(editor, cx)),
                ),
            )
            .into_any_element()
    }

    /// Opens `editor` from the main window (it reads the workspace).
    fn open_editor(&mut self, editor: Editor, cx: &mut Context<Self>) {
        let (handle, workspace) = self.main.clone();
        let opened = handle.update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| match editor {
                Editor::Columns => {
                    let shown = ws.active_panel().read(cx).shown_column_set(cx);
                    ws.open_columns_editor(&shown, window, cx)
                }
                Editor::Plugins => {
                    ws.open_plugins_editor(window, cx);
                }
                Editor::Toolbar => ws.open_toolbar_editor(None, window, cx),
                Editor::FavoriteTabs => ws.open_favorites_editor(None, window, cx),
                Editor::Hotlist => ws.work_with_hotlist(&["action=config".to_owned()], window, cx),
            })
        });
        if !matches!(opened, Ok(Ok(_))) {
            self.status = Some(tr("The main window is gone.").into());
            cx.notify();
        }
    }
}

impl OptionsWindow {
    /// Upstream `TfrmOptionsBehavior`, the options dblcmdr has.
    fn render_behaviors(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(tr("Hide these drives (masks, separated by ;)"))
            .child(div().pl_4().child(Input::new(&self.hidden_drives)))
            .child(div().pl_4().text_color(theme.muted_foreground).child(tr(
                "Matched against the mount point (/snap/*) and the device (/dev/loop*). \
                 Hidden drives leave the drive list and the drive line.",
            )))
            .into_any_element()
    }

    /// Upstream `TfrmOptionsFilesViews`.
    /// Upstream `TfrmOptionsLog`.
    fn render_log(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        type Flag = fn(&mut dc_config::Log) -> &mut bool;
        const OPERATIONS: [(&str, Flag); 7] = [
            ("Copy/Move/Create link/symlink", |l| &mut l.files),
            ("Delete", |l| &mut l.delete),
            ("Create/Delete directories", |l| &mut l.folders),
            ("Pack/Unpack", |l| &mut l.archives),
            ("Servers and file system plugins", |l| &mut l.remote),
            ("External command line execution", |l| &mut l.programs),
            ("Start/shutdown", |l| &mut l.session),
        ];
        const RESULTS: [(&str, Flag); 3] = [
            ("Log successful operations", |l| &mut l.successes),
            ("Log errors", |l| &mut l.errors),
            ("Log information messages", |l| &mut l.info),
        ];
        let theme = cx.theme().clone();
        let title = |text: &'static str| {
            div()
                .pt_2()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(text)
        };
        let mut now = self.log.clone();
        let mut check = |label: &'static str, flag: Flag, cx: &mut Context<Self>| {
            Checkbox::new(label)
                .label(tr(label))
                .checked(*flag(&mut now))
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    let on = flag(&mut this.log);
                    *on = !*on;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(title(tr("File operation log file")))
            .child(check("Create a log file:", |l| &mut l.enabled, cx))
            .child(div().pl_4().child(Input::new(&self.log_file)))
            .child(div().pl_4().child(check(
                "Include date in log filename",
                |l| &mut l.date_in_name,
                cx,
            )))
            .child(
                div()
                    .pl_4()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(tr("With the date: files to keep (0: all)"))
                    .child(div().w(px(70.0)).child(Input::new(&self.log_count))),
            )
            .child(title(tr("Log operations")))
            .children(OPERATIONS.map(|(label, flag)| check(label, flag, cx)))
            .child(title(tr("Operation status")))
            .children(RESULTS.map(|(label, flag)| check(label, flag, cx)))
            .when_some(crate::log_file::last_error(), |page, err| {
                page.child(
                    div()
                        .text_color(theme.danger)
                        .child(trf!("The log could not be written: {err}", err)),
                )
            })
            .into_any_element()
    }

    fn render_files_views(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        use dc_config::FolderSorting::*;
        const FOLDERS: [(dc_config::FolderSorting, &str); 3] = [
            (ByNameFirst, "sort by name and show first"),
            (LikeFilesFirst, "sort like files and show first"),
            (LikeFiles, "sort like files"),
        ];
        const SIZES: [(&str, &str); 7] = [
            ("", "1.5 M, 1.5 G: the unit that fits"),
            ("PERSFLOAT", "1.5 MB, 1.5 GB: the unit that fits"),
            ("BYTE", "Bytes"),
            ("KILO", "Kilobytes"),
            ("MEGA", "Megabytes"),
            ("GIGA", "Gigabytes"),
            ("TERA", "Terabytes"),
        ];
        let theme = cx.theme().clone();
        let title = |text: &'static str| div().font_weight(gpui::FontWeight::SEMIBOLD).child(text);
        let v = &self.files_view;
        let pattern = self.date_format.read(cx).value().trim().to_owned();
        let example = match pattern.as_str() {
            "" => jiff::Zoned::now().strftime("%Y-%m-%d %H:%M").to_string(),
            pattern => crate::columns::format_date_time(pattern, &jiff::Zoned::now()),
        };
        let check = |id: &'static str,
                     text: &'static str,
                     on: bool,
                     set: fn(&mut dc_config::FilesView),
                     cx: &mut Context<Self>| {
            Checkbox::new(id)
                .label(text)
                .checked(on)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    set(&mut this.files_view);
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(title(tr("Sorting")))
            .child(check(
                "natural",
                tr("Numbers by their value: file2 before file10"),
                v.natural_sorting,
                |v| v.natural_sorting = !v.natural_sorting,
                cx,
            ))
            .child(check(
                "case",
                tr("Capital letters before small ones"),
                v.case_sensitive,
                |v| v.case_sensitive = !v.case_sensitive,
                cx,
            ))
            .child(tr("Sorting directories:"))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("folder-sorting")
                        .children(FOLDERS.map(|(_, text)| tr(text)))
                        .selected_index(FOLDERS.iter().position(|(f, _)| *f == v.folders))
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.files_view.folders = FOLDERS[*at].0;
                            cx.notify();
                        })),
                ),
            )
            .child(div().pt_2().child(title(tr("Renaming in the list"))))
            .child(check(
                "rename-name",
                tr("Select only the name, not the extension"),
                v.rename_selects_name,
                |v| v.rename_selects_name = !v.rename_selects_name,
                cx,
            ))
            .child(check(
                "rename-click",
                tr("Rename when the file under the cursor is clicked again"),
                v.rename_on_click,
                |v| v.rename_on_click = !v.rename_on_click,
                cx,
            ))
            .child(check(
                "rename-mouse",
                tr("A click elsewhere keeps the new name"),
                v.rename_mouse_confirms,
                |v| v.rename_mouse_confirms = !v.rename_mouse_confirms,
                cx,
            ))
            .child(div().pt_2().child(title(tr("Formatting"))))
            .child(check(
                "brackets",
                tr("Show square brackets around directories"),
                v.dir_brackets,
                |v| v.dir_brackets = !v.dir_brackets,
                cx,
            ))
            .child(tr("Date and time format:"))
            .child(
                div()
                    .pl_4()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(div().w(px(220.0)).child(Input::new(&self.date_format)))
                    .child(example),
            )
            .child(div().pl_4().text_color(theme.muted_foreground).child(tr(
                "yyyy year, mm month, mmm its name, dd day, ddd weekday, hh hour, nn minute, \
                 ss second, am/pm. A column can have a format of its own.",
            )))
            .child(tr("File size format:"))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("size-format")
                        .children(SIZES.map(|(_, text)| tr(text)))
                        .selected_index(SIZES.iter().position(|(key, _)| *key == v.size_format))
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.files_view.size_format = SIZES[*at].0.to_owned();
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    /// Upstream `TfrmOptionsLanguage`.
    fn render_language(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let languages = crate::i18n::languages();
        let chosen = match self.language.as_str() {
            "" => Some(0),
            code => languages
                .iter()
                .position(|(c, _)| *c == code)
                .map(|at| at + 1),
        };
        let names = std::iter::once(tr("The system's language"))
            .chain(languages.iter().map(|(_, name)| *name));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_color(theme.muted_foreground).child(tr(
                "Another language is used after RR Commander is started again.",
            )))
            .child(div().text_color(theme.muted_foreground).child(tr(
                "The translations are Double Commander's; texts it does not have stay English.",
            )))
            .child(
                RadioGroup::vertical("language")
                    .children(names)
                    .selected_index(chosen)
                    .on_click(cx.listener(move |this, at: &usize, _, cx| {
                        this.language = match at.checked_sub(1) {
                            Some(at) => languages[at].0.to_owned(),
                            None => String::new(),
                        };
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn render_tooltips(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Checkbox::new("tooltips-files")
                    .label(tr("Show a tooltip for files in the panels"))
                    .checked(self.file_tooltips)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.file_tooltips = !this.file_tooltips;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .pl_4()
                    .text_color(theme.muted_foreground)
                    .child(tr("It shows the name, the date modified and the size.")),
            )
            .into_any_element()
    }

    /// Upstream `TfrmOptionsConfiguration`: what is kept between runs.
    /// Settings are saved at once, so there is no "save on exit".
    fn render_configuration(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let s = self.session;
        let check = |id: &'static str,
                     text: &'static str,
                     on: bool,
                     disabled: bool,
                     which: fn(&mut dc_config::Session) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(on)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    let value = which(&mut this.session);
                    *value = !*value;
                    cx.notify();
                }))
        };
        let file = Config::get(cx)
            .path
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "none (settings are not saved)".into());
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(tr("Keep for the next start"))
            .child(
                div()
                    .pl_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(check(
                        "session-tabs",
                        tr("The open folder tabs"),
                        s.tabs,
                        false,
                        |s| &mut s.tabs,
                    ))
                    .child(div().pl_6().child(check(
                        "session-history",
                        "with each tab's folder history, and the folders visited",
                        s.history,
                        false,
                        |s| &mut s.history,
                    )))
                    .child(check(
                        "session-window",
                        tr("The main window's size and place"),
                        s.window,
                        false,
                        |s| &mut s.window,
                    ))
                    .child(check(
                        "session-commands",
                        tr("The commands of the command line"),
                        s.commands,
                        false,
                        |s| &mut s.commands,
                    ))
                    .child(check(
                        "session-masks",
                        tr("The file masks typed"),
                        s.masks,
                        false,
                        |s| &mut s.masks,
                    ))
                    .child(check(
                        "session-search",
                        tr("The texts and folders typed in Find Files"),
                        s.search,
                        false,
                        |s| &mut s.search,
                    )),
            )
            .child(div().pt_2().child(tr("Settings file")))
            .child(div().pl_4().child(file))
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "Settings are saved as soon as they change (OK, Apply, the editors). \
                 The tabs and the window go to tabs.toml beside them, what was typed \
                 to history.toml, which only you can read.",
            )))
            .into_any_element()
    }

    /// Upstream `TfrmOptionsMisc`, the options dblcmdr has (thumbnails are
    /// on their own page).
    fn render_misc(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let m = self.misc;
        let check = |id: &'static str,
                     text: &'static str,
                     on: bool,
                     which: fn(&mut dc_config::Misc) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(on)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    let value = which(&mut this.misc);
                    *value = !*value;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(check(
                "misc-root",
                tr("Changing the drive goes to its root (otherwise to the folder last used there)"),
                m.go_to_root,
                |m| &mut m.go_to_root,
            ))
            .child(check(
                "misc-title",
                tr("Show the active folder in the window title"),
                m.path_in_title,
                |m| &mut m.path_in_title,
            ))
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "Thumbnail size and caching are under Files views ▸ Thumbnails.",
            )))
            .into_any_element()
    }

    /// Upstream `TfrmOptionsLayout`, the parts dblcmdr has.
    fn render_layout(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let l = self.layout;
        let check = |id: &'static str,
                     text: &'static str,
                     on: bool,
                     disabled: bool,
                     which: fn(&mut dc_config::Layout) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(on)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    let value = which(&mut this.layout);
                    *value = !*value;
                    cx.notify();
                }))
        };
        let column = || div().pl_4().flex().flex_col().gap_2();
        let mut main = column();
        if crate::chrome::MENU_IN_WINDOW {
            main = main.child(check(
                "layout-menu",
                tr("Menu row"),
                l.main_menu,
                false,
                |l| &mut l.main_menu,
            ));
        }
        main = main
            .child(
                Checkbox::new("layout-toolbar")
                    .label(tr("Toolbar"))
                    .checked(self.toolbar_enabled)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.toolbar_enabled = !this.toolbar_enabled;
                        cx.notify();
                    })),
            )
            .child(check(
                "layout-cmdline",
                tr("Command line"),
                l.command_line,
                false,
                |l| &mut l.command_line,
            ))
            .child(check(
                "layout-keys",
                tr("Function key buttons"),
                l.function_keys,
                false,
                |l| &mut l.function_keys,
            ))
            .child(check(
                "layout-ops",
                tr("Strip of running operations (always there when progress goes only there)"),
                l.operations_panel,
                false,
                |l| &mut l.operations_panel,
            ));
        let panel = column()
            .child(check(
                "layout-drive-bar",
                tr("Drive bar: a button for every drive"),
                l.drive_bar,
                false,
                |l| &mut l.drive_bar,
            ))
            .child(div().pl_6().child(check(
                "layout-drive-bars",
                tr("One above each panel (off: one for the active panel)"),
                l.two_drive_bars,
                !l.drive_bar,
                |l| &mut l.two_drive_bars,
            )))
            .child(check(
                "layout-drive",
                tr("Drive button"),
                l.drive_button,
                false,
                |l| &mut l.drive_button,
            ))
            .child(check(
                "layout-space",
                tr("Free space"),
                l.free_space,
                false,
                |l| &mut l.free_space,
            ))
            .child(
                div()
                    .pl_6()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(check(
                        "layout-space-short",
                        tr("Short: \"X free\" (the whole text as tooltip)"),
                        l.short_free_space,
                        !l.free_space,
                        |l| &mut l.short_free_space,
                    ))
                    .child(check(
                        "layout-space-bar",
                        tr("A bar of how full the drive is"),
                        l.free_space_bar,
                        !l.free_space,
                        |l| &mut l.free_space_bar,
                    )),
            )
            .child(check(
                "layout-tabs",
                tr("Folder tabs"),
                l.tabs,
                false,
                |l| &mut l.tabs,
            ))
            .child(check(
                "layout-path",
                tr("Path bar"),
                l.path_bar,
                false,
                |l| &mut l.path_bar,
            ))
            .child(check(
                "layout-header",
                tr("Column header"),
                l.column_header,
                false,
                |l| &mut l.column_header,
            ))
            .child(check(
                "layout-status",
                tr("Status line"),
                l.status_bar,
                false,
                |l| &mut l.status_bar,
            ));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(tr("Main window"))
            .child(main)
            .child(div().pt_2().child(tr("Each panel")))
            .child(panel)
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "The drive line's * / .. ~ < > buttons always show. Hidden parts keep \
                 their keys: Alt+F1/Alt+F2 list the drives, Ctrl+D the hotlist.",
            )))
            .into_any_element()
    }

    /// Upstream `TfrmOptionsQuickSearchFilter`.
    fn render_quick_search(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        use dc_config::QuickItems;
        let theme = cx.theme().clone();
        let q = self.quick;
        let check = |id: &'static str,
                     text: &'static str,
                     on: bool,
                     which: fn(&mut dc_config::QuickSearch) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(on)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    let value = which(&mut this.quick);
                    *value = !*value;
                    cx.notify();
                }))
        };
        let group = |title: &'static str| div().pt_2().child(title);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(tr("The typed text matches"))
            .child(
                div()
                    .pl_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(check(
                        "quick-beginning",
                        "at the beginning of the name",
                        q.match_beginning,
                        |q| &mut q.match_beginning,
                    ))
                    .child(check(
                        "quick-ending",
                        "up to the end of the name (before the extension)",
                        q.match_ending,
                        |q| &mut q.match_ending,
                    )),
            )
            .child(group(tr("Case")))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("quick-case")
                        .children(["sensitive", "insensitive"])
                        .selected_index(Some(usize::from(!q.case_sensitive)))
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.quick.case_sensitive = *at == 0;
                            cx.notify();
                        })),
                ),
            )
            .child(group(tr("Look at")))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("quick-items")
                        .children(["files", "folders", "files and folders"])
                        .selected_index(Some(match q.items {
                            QuickItems::Files => 0,
                            QuickItems::Folders => 1,
                            QuickItems::Both => 2,
                        }))
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.quick.items = match at {
                                0 => QuickItems::Files,
                                1 => QuickItems::Folders,
                                _ => QuickItems::Both,
                            };
                            cx.notify();
                        })),
                ),
            )
            .child(group(tr("Options")))
            .child(
                div()
                    .pl_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(check(
                        "quick-accents",
                        tr("Ignore accents (é matches e)"),
                        q.ignore_accents,
                        |q| &mut q.ignore_accents,
                    ))
                    .child(check(
                        "quick-auto-hide",
                        tr("Hide the filter bar when the cursor moves on (the filter stays)"),
                        q.filter_auto_hide,
                        |q| &mut q.filter_auto_hide,
                    )),
            )
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "Several masks: separate them with ; or , (a;b). Ctrl+F starts the filter; \
                 the entries not looked at always stay in a filtered list.",
            )))
            .into_any_element()
    }

    /// Upstream `TfrmOptionsAutoRefresh`. Takes effect for folders opened
    /// from then on.
    fn render_auto_refresh(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let auto = self.auto_refresh.clone();
        let watching = auto.names || auto.attributes;
        let check = |id: &'static str,
                     text: &'static str,
                     on: bool,
                     disabled: bool,
                     which: fn(&mut dc_config::AutoRefresh) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(on)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    let value = which(&mut this.auto_refresh);
                    *value = !*value;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(tr("Refresh the file list when"))
            .child(
                div()
                    .pl_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(check(
                        "watch-names",
                        "files are created, deleted or renamed",
                        auto.names,
                        false,
                        |a| &mut a.names,
                    ))
                    .child(check(
                        "watch-attributes",
                        "size, date or attributes change",
                        auto.attributes,
                        false,
                        |a| &mut a.attributes,
                    )),
            )
            .child(div().pt_2().child(tr("Don't refresh")))
            .child(
                div()
                    .pl_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(check(
                        "watch-foreground",
                        "while the main window is in the background (refresh when it comes back)",
                        auto.only_foreground,
                        !watching,
                        |a| &mut a.only_foreground,
                    ))
                    .child(check(
                        "watch-exclude",
                        "in these folders and their sub-folders (separated by ;):",
                        auto.exclude,
                        !watching,
                        |a| &mut a.exclude,
                    ))
                    .child(div().pl_6().w(px(480.0)).child(
                        Input::new(&self.exclude_dirs).disabled(!watching || !auto.exclude),
                    )),
            )
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "Applies to folders opened from now on; Ctrl+R refreshes by hand.",
            )))
            .into_any_element()
    }

    /// Git repositories (ADR-000172); upstream has no such page.
    fn render_git(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let git = &self.git;
        let check = |id: &'static str,
                     text: &'static str,
                     on: bool,
                     disabled: bool,
                     which: fn(&mut dc_config::Git) -> &mut bool| {
            Checkbox::new(id)
                .label(text)
                .checked(on)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    let value = which(&mut this.git);
                    *value = !*value;
                    cx.notify();
                }))
        };
        let trusted = Config::get(cx).settings.git.trusted.len();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(check(
                "git-enabled",
                tr("Git integration"),
                git.enabled,
                false,
                |g| &mut g.enabled,
            ))
            .child(
                div()
                    .pl_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(check(
                        "git-toolbar",
                        tr("A git toolbar under the toolbar"),
                        git.toolbar,
                        !git.enabled,
                        |g| &mut g.toolbar,
                    ))
                    .child(check(
                        "git-marks",
                        tr("Signs on the icons of changed files"),
                        git.marks,
                        !git.enabled,
                        |g| &mut g.marks,
                    ))
                    .child(check(
                        "git-ignored",
                        tr("Files ignored by git are paler"),
                        git.dim_ignored,
                        !git.enabled,
                        |g| &mut g.dim_ignored,
                    ))
                    .child(check(
                        "git-column",
                        tr("A State column in git folders"),
                        git.column,
                        !git.enabled,
                        |g| &mut g.column,
                    ))
                    .child(check(
                        "git-network",
                        tr("Also on network drives (can be slow)"),
                        git.network,
                        !git.enabled,
                        |g| &mut g.network,
                    )),
            )
            .child(
                div()
                    .pt_2()
                    .child(tr("The git program (empty: the installed one):")),
            )
            .child(
                div()
                    .pl_4()
                    .w(px(480.0))
                    .child(Input::new(&self.git_program).disabled(!git.enabled)),
            )
            .when(trusted > 0, |page| {
                page.child(
                    div().pt_2().child(
                        Checkbox::new("git-forget")
                            .label(trf!(
                                "Forget which repositories I trust ({trusted})",
                                trusted
                            ))
                            .checked(self.git_forget)
                            .on_click(cx.listener(|this, _: &bool, _, cx| {
                                this.git_forget = !this.git_forget;
                                cx.notify();
                            })),
                    ),
                )
            })
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "A repository can name programs that git runs just to show the status. \
                 For such a repository nothing is shown until you click on \
                 \"git: not trusted\" under the panel and say that you trust it.",
            )))
            .into_any_element()
    }

    /// Upstream `TfrmOptionsIgnoreList`; the list is kept in the settings
    /// rather than a file of its own (ADR-000101).
    fn render_ignore_list(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let enabled = self.ignore_enabled;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Checkbox::new("ignore-enabled")
                    .label(tr("Don't show the files and folders below"))
                    .checked(enabled)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.ignore_enabled = !this.ignore_enabled;
                        cx.notify();
                    })),
            )
            .child(div().text_color(theme.muted_foreground).child(tr(
                "One mask list per line (*.bak;*~). A line starting with / \
                     matches the full path; a line ending with / only folders.",
            )))
            .child(
                Textarea::new(&self.ignore_text)
                    .h(px(300.0))
                    .disabled(!enabled),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(
                        button(
                            &theme,
                            "ignore-add".into(),
                            tr("Add selected names").into(),
                            false,
                        )
                        .when(!enabled, |b| b.opacity(0.5).cursor_default())
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.add_ignored(false, window, cx),
                        )),
                    )
                    .child(
                        button(
                            &theme,
                            "ignore-add-path".into(),
                            tr("Add selected names with full path").into(),
                            false,
                        )
                        .when(!enabled, |b| b.opacity(0.5).cursor_default())
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.add_ignored(true, window, cx),
                        )),
                    ),
            )
            .into_any_element()
    }

    /// Upstream `FillIgnoreList`: the active panel's selection (or the
    /// cursor's entry) goes at the end of the list.
    fn add_ignored(&mut self, full_path: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ignore_enabled {
            return;
        }
        let (handle, workspace) = self.main.clone();
        let names = handle.update(cx, |_, _, cx| {
            workspace.read_with(cx, |ws, cx| {
                let panel = ws.active_panel().read(cx);
                let dir = match panel.location() {
                    crate::location::Location::Local(dir) => Some(dir.clone()),
                    _ => None,
                };
                panel
                    .model()
                    .targets()
                    .into_iter()
                    .map(|row| match (&dir, full_path) {
                        (Some(dir), true) => {
                            dir.join(&row.entry.name).to_string_lossy().into_owned()
                        }
                        _ => row.name.clone(),
                    })
                    .collect::<Vec<_>>()
            })
        });
        let Ok(Ok(names)) = names else {
            self.status = Some(tr("The main window is gone.").into());
            cx.notify();
            return;
        };
        if names.is_empty() {
            return;
        }
        self.ignore_text.update(cx, |text, cx| {
            let mut value = text.value().to_string();
            if !value.is_empty() && !value.ends_with('\n') {
                value.push('\n');
            }
            value.push_str(&names.join("\n"));
            text.set_value(value, window, cx);
        });
        cx.notify();
    }

    /// Hands the panels of the main window the new ignore list.
    fn refresh_ignore(&self, cx: &mut Context<Self>) {
        let (handle, workspace) = self.main.clone();
        let _ = handle.update(cx, |_, _, cx| {
            workspace.update(cx, |ws, cx| ws.refresh_ignore(cx))
        });
    }

    /// Upstream `TfrmOptionsTabs`, the options dblcmdr has.
    fn render_folder_tabs(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let tabs = self.folder_tabs;
        let check =
            |id: &'static str, text: &'static str, which: fn(&mut FolderTabs) -> &mut bool| {
                let mut copy = tabs;
                Checkbox::new(id)
                    .label(text)
                    .checked(*which(&mut copy))
                    .on_click(cx.listener(move |this, _: &bool, _, cx| {
                        let value = which(&mut this.folder_tabs);
                        *value = !*value;
                        cx.notify();
                    }))
            };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(check(
                "tabs-visible",
                tr("Show the tab row also when there is only one tab"),
                |t| &mut t.always_visible,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(check("tabs-limit", tr("Limit tab title length to"), |t| {
                        &mut t.limit_title
                    }))
                    .child(div().w(px(70.0)).child(Input::new(&self.title_limit)))
                    .child(tr("characters")),
            )
            .child(check(
                "tabs-asterisk",
                tr("Show locked tabs with an asterisk *"),
                |t| &mut t.show_asterisk,
            ))
            .child(check(
                "tabs-near",
                tr("Open new tabs next to the current tab (else at the end)"),
                |t| &mut t.open_near_current,
            ))
            .child(div().pt_2().child(tr("A double click on a tab:")))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("tabs-dblclick")
                        .children(["does nothing", "closes the tab"])
                        .selected_index(Some(usize::from(
                            tabs.double_click == TabDoubleClick::CloseTab,
                        )))
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.folder_tabs.double_click = if *at == 1 {
                                TabDoubleClick::CloseTab
                            } else {
                                TabDoubleClick::Nothing
                            };
                            cx.notify();
                        })),
                ),
            )
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "A middle click always closes a tab. Locked tabs are not closed.",
            )))
            .into_any_element()
    }
}

impl OptionsWindow {
    /// Sorting and view remembered per folder (ADR-000100; not upstream).
    fn render_folder_views(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        const VIEWS: [dc_config::PanelView; 3] = [
            dc_config::PanelView::Columns,
            dc_config::PanelView::Brief,
            dc_config::PanelView::Thumbnails,
        ];
        // The sorts the header and the Show menu offer.
        const SORTS: [(&str, &str); 5] = [
            ("name", "Name"),
            ("ext", "Extension"),
            ("size", "Size"),
            ("date", "Date"),
            ("attr", "Attributes"),
        ];
        let theme = cx.theme().clone();
        let options = self.folder_views.clone();
        let title = |text: &'static str| div().font_weight(gpui::FontWeight::BOLD).child(text);
        let view_at = VIEWS.iter().position(|v| *v == options.default.view);
        let sort_at = SORTS
            .iter()
            .position(|(key, _)| *key == options.default.sort);
        let count = crate::folder_views::FolderStore::count(cx);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Checkbox::new("folders-remember")
                    .label(tr("Remember sorting and view for each folder"))
                    .checked(options.remember)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.folder_views.remember = !this.folder_views.remember;
                        cx.notify();
                    })),
            )
            .child(title(tr("A folder you have not changed shows")))
            .child(
                div().pl_4().child(
                    RadioGroup::vertical("folders-inherit")
                        .children([
                            "the default view (below)",
                            "the view of the nearest folder above it that has one",
                        ])
                        .selected_index(Some(usize::from(options.inherit == Inherit::Parent)))
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.folder_views.inherit = if *at == 1 {
                                Inherit::Parent
                            } else {
                                Inherit::Default
                            };
                            cx.notify();
                        })),
                ),
            )
            .child(title(tr("The default view")))
            .child(
                div().pl_4().child(
                    RadioGroup::horizontal("folders-view")
                        .children([tr("Columns"), tr("Brief"), tr("Thumbnails")])
                        .selected_index(view_at)
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.folder_views.default.view = VIEWS[*at];
                            cx.notify();
                        })),
                ),
            )
            .child(title(tr("The default sorting")))
            .child(
                div().pl_4().child(
                    RadioGroup::horizontal("folders-sort")
                        .children(SORTS.map(|(_, label)| tr(label)))
                        .selected_index(sort_at)
                        .on_click(cx.listener(|this, at: &usize, _, cx| {
                            this.folder_views.default.sort = SORTS[*at].0.to_owned();
                            cx.notify();
                        })),
                ),
            )
            .child(
                div().pl_4().child(
                    Checkbox::new("folders-descending")
                        .label(tr("Largest, newest or last first"))
                        .checked(options.default.descending)
                        .on_click(cx.listener(|this, _: &bool, _, cx| {
                            this.folder_views.default.descending =
                                !this.folder_views.default.descending;
                            cx.notify();
                        })),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .pt_2()
                    .child(tr("Keep at most"))
                    .child(div().w(px(80.0)).child(Input::new(&self.folder_max)))
                    .child(tr("folders (the longest unused go first)")),
            )
            .child(
                div().flex().flex_row().items_center().gap_2().pt_2().child(
                    crate::dialog::button(
                        &theme,
                        "folders-forget".into(),
                        match count {
                            1 => tr("Forget all (1 folder)").to_owned(),
                            n => trf!("Forget all ({n} folders)", n),
                        }
                        .into(),
                        false,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let count = crate::folder_views::FolderStore::forget_all(cx);
                        this.status = Some(match count {
                            1 => tr("Forgot 1 folder.").to_owned(),
                            n => trf!("Forgot {n} folders.", n),
                        });
                        // Open panels show the folder as it is.
                        cx.refresh_windows();
                        cx.notify();
                    })),
                ),
            )
            .child(div().pt_2().text_color(theme.muted_foreground).child(tr(
                "Folders in archives, on servers and in plugins are remembered until the \
                 program ends. Nothing is remembered in a flat view. A column header's \
                 menu and Show ▸ Reset folder view put a folder back.",
            )))
            .into_any_element()
    }
}

impl Render for OptionsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rows = div()
            .id("tree")
            .size_full()
            .flex()
            .flex_col()
            .py_1()
            .track_scroll(&self.tree_scroll)
            .overflow_y_scroll()
            .children(
                TREE.iter()
                    .enumerate()
                    .map(|(index, &(text, page, indent))| {
                        let current = page == self.page && !is_group(text);
                        div()
                            .id(("page", index))
                            .flex_none()
                            .h(px(24.0))
                            .pl(px(8.0 + 16.0 * f32::from(indent)))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .when(current, |row| row.bg(theme.list_active))
                            .when(!current, |row| row.hover(|row| row.bg(theme.list_hover)))
                            .child(tr(text))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.page = page;
                                this.page_scroll.set_offset(gpui::Point::default());
                                cx.notify();
                            }))
                    }),
            );
        let tree = div()
            .relative()
            .w(px(200.0))
            .flex_none()
            .min_h_0()
            .border_r_1()
            .border_color(theme.border)
            .child(rows)
            .child(
                gpui_component::scroll::Scrollbar::new(&self.tree_scroll)
                    .mode(gpui_component::scroll::ScrollbarMode::Always),
            );
        let body = match self.page {
            Page::Fonts => self.render_fonts(cx),
            Page::Terminal => self.render_terminal(cx),
            Page::FileOperations => self.render_file_operations(cx),
            Page::DragDrop => self.render_drag_drop(cx),
            Page::BriefView => self.render_brief_view(cx),
            Page::Thumbnails => self.render_thumbnails(cx),
            Page::FileTypes => self.render_file_types(cx),
            Page::Link(editor) => self.render_link(editor, cx),
            Page::Hotkeys => self.hotkeys.clone().into_any_element(),
            Page::FolderTabs => self.render_folder_tabs(cx),
            Page::FolderViews => self.render_folder_views(cx),
            Page::Layout => self.render_layout(cx),
            Page::QuickSearch => self.render_quick_search(cx),
            Page::Misc => self.render_misc(cx),
            Page::Configuration => self.render_configuration(cx),
            Page::Behaviors => self.render_behaviors(cx),
            Page::Tooltips => self.render_tooltips(cx),
            Page::Language => self.render_language(cx),
            Page::FilesViews => self.render_files_views(cx),
            Page::AutoRefresh => self.render_auto_refresh(cx),
            Page::IgnoreList => self.render_ignore_list(cx),
            Page::Git => self.render_git(cx),
            Page::Archivers => self.archivers.clone().into_any_element(),
            Page::FileAssociations => self.associations.clone().into_any_element(),
            Page::PanelColors => self.panel_colors.clone().into_any_element(),
            Page::Log => self.render_log(cx),
            page => self.render_tool(page, cx),
        };
        let status = self.status.clone();
        let buttons = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex_1()
                    .text_color(theme.muted_foreground)
                    .children(status),
            )
            .child(
                ButtonRow::new()
                    .accept(
                        icon_button(&theme, "ok", ButtonIcon::Check, tr("OK"), true).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                if this.apply(cx) {
                                    crate::style::apply(window, cx);
                                    window.remove_window();
                                }
                            }),
                        ),
                    )
                    .cancel(
                        icon_button(&theme, "cancel", ButtonIcon::Cross, tr("Cancel"), false)
                            .on_click(
                                cx.listener(|_, _: &ClickEvent, window, _| window.remove_window()),
                            ),
                    )
                    .apply(
                        icon_button(&theme, "apply", ButtonIcon::Apply, tr("Apply"), false)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                if this.apply(cx) {
                                    crate::style::apply(window, cx);
                                }
                            })),
                    ),
            );
        div()
            .id("options")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .when(crate::chrome::own_title_bar(window), |this| {
                this.child(TitleBar::new().child(div().child(tr("Options"))))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(tree)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id("page")
                                    .size_full()
                                    .p_4()
                                    .track_scroll(&self.page_scroll)
                                    .overflow_y_scroll()
                                    .child(body),
                            )
                            .child(
                                gpui_component::scroll::Scrollbar::new(&self.page_scroll)
                                    .mode(gpui_component::scroll::ScrollbarMode::Always),
                            ),
                    ),
            )
            .child(buttons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size(""), Ok(0.0));
        assert_eq!(parse_size(" 12 "), Ok(12.0));
        assert_eq!(parse_size("10,5"), Ok(10.5));
        assert_eq!(parse_size("5"), Err(()));
        assert_eq!(parse_size("201"), Err(()));
        assert_eq!(parse_size("big"), Err(()));
        assert_eq!(size_text(0.0), "");
        assert_eq!(size_text(12.0), "12");
        assert_eq!(size_text(10.5), "10.5");
    }
}
