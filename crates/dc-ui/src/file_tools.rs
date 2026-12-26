// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Checksums, splitting and combining (ADR-000116; upstream
//! `cm_CheckSumCalc`, `cm_CheckSumVerify`, `cm_FileSpliter`,
//! `cm_FileLinker`, with `doublecmd/src/fchecksumcalc.pas`,
//! `fchecksumverify.pas`, `fsplitter.pas` and `flinker.pas`).

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use dc_config::Checksums;
use dc_core::operation::Operation;
use dc_vfs_local::{
    checksum::{
        Algorithm, ChecksumEvent, CreateChecksumsOperation, CreateOptions, FileStatus, Layout,
        LineStyle, VerifyChecksumsOperation, VerifyEvent, VerifySummary, default_checksum_file,
        trim_hash,
    },
    split::{
        CombineOperation, MANY_PARTS, PartSize, SplitOperation, SplitOptions, parse_part_size,
        propose_combine, split_plan,
    },
};
use gpui::{
    AppContext as _, BorrowAppContext as _, Context, Entity, IntoElement, Render, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, IndexPath,
    checkbox::Checkbox,
    input::{InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
};

use crate::{
    config::Config,
    dialog::Dialog,
    i18n::{tr, trf},
    location::{Location, file_task},
    ops::Planned,
    workspace::Workspace,
};

type Choice = Entity<SelectState<Vec<SharedString>>>;

/// So many problems are listed.
const MOST_LISTED: usize = 500;

// --- the forms ------------------------------------------------------------------

/// What is asked under the name of the checksum file.
struct ChecksumForm {
    choice: Checksums,
    path: Entity<InputState>,
    algorithm: Choice,
    _subscription: Subscription,
}

impl ChecksumForm {
    fn new(path: Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let choice = Config::get(cx).settings.checksums.clone();
        let now = algorithm(&choice);
        let items = Algorithm::ALL.iter().map(|a| a.label().into()).collect();
        let at = Algorithm::ALL.iter().position(|a| *a == now).unwrap_or(0);
        let state = cx.new(|cx| SelectState::new(items, Some(IndexPath::new(at)), window, cx));
        let subscription = cx.subscribe_in(
            &state,
            window,
            |this: &mut Self, state, _: &SelectEvent<Vec<SharedString>>, window, cx| {
                let at = state.read(cx).selected_index(cx).map_or(0, |i| i.row);
                let (old, new) = (algorithm(&this.choice), Algorithm::ALL[at]);
                this.choice.algorithm = new.name().to_owned();
                // The name follows, unless the user gave it another ending.
                let text = this.path.read(cx).value().to_string();
                if let Some(stem) = text.strip_suffix(&format!(".{}", old.extension())) {
                    let text = format!("{stem}.{}", new.extension());
                    this.path
                        .update(cx, |path, cx| path.set_value(text, window, cx));
                }
            },
        );
        Self {
            choice,
            path,
            algorithm: state,
            _subscription: subscription,
        }
    }
}

fn algorithm(choice: &Checksums) -> Algorithm {
    // What most download pages give; upstream starts with BLAKE3.
    Algorithm::from_name(&choice.algorithm).unwrap_or(Algorithm::Sha256)
}

impl Render for ChecksumForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let check = |id: &'static str,
                     text: &'static str,
                     on: bool,
                     set: fn(&mut Checksums),
                     cx: &mut Context<Self>| {
            Checkbox::new(id)
                .label(tr(text))
                .checked(on)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    set(&mut this.choice);
                    cx.notify();
                }))
        };
        let c = self.choice.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(120.0)).child(tr("Algorithm")))
                    .child(div().w(px(200.0)).child(Select::new(&self.algorithm))),
            )
            .child(check(
                "sum-files",
                "Create separate checksum file for each file",
                c.per_file,
                |c| (c.per_file, c.per_folder) = (!c.per_file, false),
                cx,
            ))
            .child(check(
                "sum-folders",
                "Create separate checksum file for each directory",
                c.per_folder,
                |c| (c.per_file, c.per_folder) = (false, !c.per_folder),
                cx,
            ))
            .child(check(
                "sum-windows",
                "Windows file format (CR LF and \\)",
                c.windows_format,
                |c| c.windows_format = !c.windows_format,
                cx,
            ))
    }
}

/// Sizes to choose from; upstream's are those of floppies, ZIP disks and
/// CDs.
const PART_SIZES: [&str; 7] = [
    "10MB",
    "100MB",
    "650MB - CD",
    "700MB - CD",
    "1GB",
    "4095MB - FAT32",
    "4482MB - DVD",
];

/// The largest of [`PART_SIZES`] that makes more than one part, or the
/// smallest.
fn proposed_size(len: u64) -> usize {
    PART_SIZES
        .iter()
        .rposition(|size| parse_part_size(size, 1).is_some_and(|size| size < len))
        .unwrap_or(0)
}

/// The size of the parts.
struct SplitForm {
    len: u64,
    size: Entity<InputState>,
    presets: Choice,
    summary: bool,
    _subscriptions: Vec<Subscription>,
}

impl SplitForm {
    fn new(len: u64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let at = proposed_size(len);
        let size = cx.new(|cx| InputState::new(window, cx).default_value(PART_SIZES[at]));
        let items = PART_SIZES.iter().map(|size| (*size).into()).collect();
        let presets = cx.new(|cx| SelectState::new(items, Some(IndexPath::new(at)), window, cx));
        let subscriptions = vec![
            cx.subscribe(&size, |_: &mut Self, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &presets,
                window,
                |this: &mut Self, state, _: &SelectEvent<Vec<SharedString>>, window, cx| {
                    let at = state.read(cx).selected_index(cx).map_or(0, |i| i.row);
                    this.size
                        .update(cx, |size, cx| size.set_value(PART_SIZES[at], window, cx));
                    cx.notify();
                },
            ),
        ];
        Self {
            len,
            size,
            presets,
            summary: true,
            _subscriptions: subscriptions,
        }
    }

    fn part_size(&self, cx: &gpui::App) -> Option<u64> {
        parse_part_size(&self.size.read(cx).value(), 1 << 20).filter(|size| *size > 0)
    }
}

impl Render for SplitForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let plan = self
            .part_size(cx)
            .and_then(|size| split_plan(self.len, PartSize::Bytes(size)));
        let parts: SharedString = match plan {
            Some(plan) => trf!("Parts: {}", plan.parts).into(),
            None => tr("Give the size of a part, e.g. 100MB").into(),
        };
        let muted = cx.theme().muted_foreground;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(120.0)).child(tr("Size of a part")))
                    .child(
                        div()
                            .w(px(140.0))
                            .child(gpui_component::input::Input::new(&self.size)),
                    )
                    .child(div().w(px(160.0)).child(Select::new(&self.presets)))
                    .child(div().text_color(muted).child(parts)),
            )
            .child(
                Checkbox::new("split-crc")
                    .label(tr("Require a CRC32 verification file"))
                    .checked(self.summary)
                    .on_click(cx.listener(|this, _: &bool, _, cx| {
                        this.summary = !this.summary;
                        cx.notify();
                    })),
            )
    }
}

/// The parts that are combined, to look at.
struct PartsForm(Vec<PathBuf>);

impl Render for PartsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let names = self.0.iter().map(|part| {
            let name = part.file_name().unwrap_or_default();
            div().child(name.to_string_lossy().into_owned())
        });
        div()
            .id("parts")
            .max_h(px(200.0))
            .overflow_y_scroll()
            .text_color(cx.theme().muted_foreground)
            .child(tr("In this order:"))
            .children(names)
    }
}

// --- the commands ----------------------------------------------------------------

/// One line of the result of a verification: the state, the file and more.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Problem {
    text: String,
    detail: String,
    path: Option<PathBuf>,
}

/// What a verification found, for the user: a line, and what is wrong.
fn result_of(events: Vec<VerifyEvent>) -> Option<(VerifySummary, Vec<Problem>)> {
    let mut summary = None;
    let mut problems = Vec::new();
    for event in events {
        let problem = match event {
            VerifyEvent::Done(done) => {
                summary = Some(done);
                continue;
            }
            VerifyEvent::File(file) => {
                let (text, why) = match file.status {
                    FileStatus::Ok => continue,
                    FileStatus::Wrong => (tr("Wrong"), String::new()),
                    FileStatus::Missing => (tr("Missing"), String::new()),
                    FileStatus::Unreadable(why) => (tr("Not readable"), format!("  ({why})")),
                };
                Problem {
                    text: text.to_owned(),
                    detail: format!("{}{why}", file.name),
                    path: Some(file.path),
                }
            }
            VerifyEvent::BadLine { file, line } => Problem {
                text: tr("Not understood").to_owned(),
                detail: format!("{}:{}  {}", file.display(), line.line, line.text),
                path: Some(file),
            },
            VerifyEvent::UnreadList { file, message } => Problem {
                text: tr("Not readable").to_owned(),
                detail: format!("{}  ({message})", file.display()),
                path: Some(file),
            },
        };
        problems.push(problem);
    }
    Some((summary?, problems))
}

impl Workspace {
    /// The selected files as paths, in a local folder; says why not.
    fn selected_paths(&mut self, cx: &mut Context<Self>) -> Option<(PathBuf, Vec<PathBuf>)> {
        let panel = self.active_panel().read(cx);
        let Location::Local(dir) = panel.location().clone() else {
            self.show_message(tr("This works with local files only").into(), cx);
            return None;
        };
        let paths: Vec<PathBuf> = panel
            .model()
            .targets()
            .iter()
            .map(|row| dir.join(&row.entry.name))
            .collect();
        if paths.is_empty() {
            self.show_message(tr("No files selected").into(), cx);
            return None;
        }
        Some((dir, paths))
    }

    /// The folder of the other panel, or this one's if that is not local.
    fn target_folder(&self, dir: &Path, cx: &gpui::App) -> PathBuf {
        let other = self.other_panel().read(cx).location().local_dir();
        other.unwrap_or(dir).to_owned()
    }

    /// Puts `form` under the line of the prompt just opened.
    pub(crate) fn add_form(&mut self, view: impl Into<gpui::AnyView>) {
        if let Some(Dialog::Prompt { form, .. }) = &mut self.dialog {
            *form = Some(view.into());
        }
    }

    pub(crate) fn prompt_input(&self) -> Option<Entity<InputState>> {
        match &self.dialog {
            Some(Dialog::Prompt { input, .. }) => Some(input.clone()),
            _ => None,
        }
    }

    /// `cm_CheckSumCalc`
    pub(crate) fn create_checksums(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dir, sources)) = self.selected_paths(cx) else {
            return;
        };
        let now = algorithm(&Config::get(cx).settings.checksums);
        let target = default_checksum_file(&dir, &sources, now);
        let slot: Arc<Mutex<Option<Entity<ChecksumForm>>>> = Arc::default();
        let form = slot.clone();
        self.open_prompt(
            tr("Save checksum file(s) to:"),
            &target.to_string_lossy(),
            true,
            move |this, text, queued, _, cx| {
                let form = form.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let Some(form) = form else { return };
                let choice = form.read(cx).choice.clone();
                let saved = cx.update_global::<Config, _>(|config, _| {
                    config.settings.checksums = choice.clone();
                    config.save()
                });
                if let Err(err) = saved {
                    tracing::warn!("settings: {err}");
                }
                let text = text.trim();
                if text.is_empty() {
                    return;
                }
                let options = CreateOptions {
                    algorithm: algorithm(&choice),
                    layout: match (choice.per_file, choice.per_folder) {
                        (true, _) => Layout::PerFile,
                        (_, true) => Layout::PerFolder,
                        _ => Layout::OneFile(dir.join(text)),
                    },
                    line_style: match choice.windows_format {
                        true => LineStyle::Windows,
                        false => LineStyle::Unix,
                    },
                };
                let events: Arc<Mutex<Vec<String>>> = Arc::default();
                let sink = events.clone();
                let sink = Box::new(move |event| {
                    if let ChecksumEvent::Skipped { path, message } = event {
                        let line = format!("{}: {message}", path.display());
                        sink.lock().unwrap_or_else(|e| e.into_inner()).push(line);
                    }
                });
                let operation =
                    CreateChecksumsOperation::new(dir.clone(), sources.clone(), options, sink);
                let planned = Planned {
                    name: "Create checksums".to_owned(),
                    operation: Box::new(operation),
                };
                this.start_then(planned, queued, cx, move |this, _, cx| {
                    let skipped =
                        std::mem::take(&mut *events.lock().unwrap_or_else(|e| e.into_inner()));
                    if let Some(first) = skipped.first() {
                        this.show_message(
                            trf!("{} files have no checksum: {}", skipped.len(), first),
                            cx,
                        );
                    }
                });
            },
            window,
            cx,
        );
        if let Some(input) = self.prompt_input() {
            let form = cx.new(|cx| ChecksumForm::new(input, window, cx));
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(form.clone());
            self.add_form(form);
        }
    }

    /// `cm_CheckSumVerify`: checksum files, or one file against a hash.
    pub(crate) fn verify_checksums(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, paths)) = self.selected_paths(cx) else {
            return;
        };
        if paths
            .iter()
            .all(|p| Algorithm::of_checksum_file(p).is_some())
        {
            let ask = Config::get(cx)
                .settings
                .file_operations
                .confirmations
                .verify_checksum;
            if !ask {
                return self.verify_with(window, cx, move |sink| {
                    VerifyChecksumsOperation::new(paths, sink)
                });
            }
            return self.open_confirm(
                tr("Do you want to verify selected checksums?"),
                move |this, window, cx| {
                    let paths = paths.clone();
                    this.verify_with(window, cx, move |sink| {
                        VerifyChecksumsOperation::new(paths, sink)
                    })
                },
                window,
                cx,
            );
        }
        let [file] = &paths[..] else {
            return self.show_message(tr("Please select only checksum files!").into(), cx);
        };
        let file = file.clone();
        // One that was copied from a web page is there at once.
        let copied = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .map(|text| trim_hash(&text))
            .filter(|hash| Algorithm::guess_from_hash(hash).is_some())
            .unwrap_or_default();
        self.open_prompt(
            tr("Enter the checksum to compare the file with:"),
            &copied,
            false,
            move |this, text, _, window, cx| {
                let hash = trim_hash(&text);
                let Some(kind) = Algorithm::guess_from_hash(&hash) else {
                    return this.show_message(tr("This is not a checksum").into(), cx);
                };
                let file = file.clone();
                this.verify_with(window, cx, move |sink| {
                    VerifyChecksumsOperation::against_hash(file, kind, hash, sink)
                });
            },
            window,
            cx,
        );
    }

    fn verify_with(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        make: impl FnOnce(Box<dyn FnMut(VerifyEvent) + Send>) -> VerifyChecksumsOperation,
    ) {
        let events: Arc<Mutex<Vec<VerifyEvent>>> = Arc::default();
        let sink = events.clone();
        let operation = make(Box::new(move |event| {
            // Of the good files only the number is wanted.
            if !matches!(&event, VerifyEvent::File(file) if file.status == FileStatus::Ok) {
                sink.lock().unwrap_or_else(|e| e.into_inner()).push(event);
            }
        }));
        let planned = Planned {
            name: "Verify checksums".to_owned(),
            operation: Box::new(operation),
        };
        let handle = window.window_handle();
        self.start_then(planned, false, cx, move |_, this, cx| {
            let events = std::mem::take(&mut *events.lock().unwrap_or_else(|e| e.into_inner()));
            // Cancelled: no summary.
            let Some((summary, problems)) = result_of(events) else {
                return;
            };
            let this = this.clone();
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.show_verified(summary, problems, window, cx)
                    });
                });
            });
        });
    }

    fn show_verified(
        &mut self,
        summary: VerifySummary,
        mut problems: Vec<Problem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if problems.is_empty() {
            return self.show_message(
                match summary.total() {
                    0 => tr("There is nothing to verify in it").into(),
                    1 => tr("The checksum is right").into(),
                    all => trf!("All {} files are as they should be", all),
                },
                cx,
            );
        }
        let title = trf!(
            "Good: {}, wrong: {}, missing: {}, not readable: {}",
            summary.ok,
            summary.wrong,
            summary.missing,
            summary.unreadable
        );
        problems.truncate(MOST_LISTED);
        let rows = problems
            .iter()
            .map(|p| (p.text.clone(), p.detail.clone()))
            .collect();
        self.open_choose(
            title,
            rows,
            0,
            // Enter goes there.
            move |this, index, window, cx| {
                if let Some(path) = problems[index].path.clone() {
                    this.go_to_file(&path, window, cx);
                }
            },
            window,
            cx,
        );
    }

    /// `cm_FileSpliter`
    pub(crate) fn split_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dir, paths)) = self.selected_paths(cx) else {
            return;
        };
        let panel = self.active_panel().read(cx);
        let len = match panel.model().targets()[..] {
            [row] if !row.entry.is_dir_like() => row.entry.size,
            _ => return self.show_message(tr("Select one file to split").into(), cx),
        };
        let source = paths[0].clone();
        let form = cx.new(|cx| SplitForm::new(len, window, cx));
        let target = self.target_folder(&dir, cx);
        let view = form.clone();
        self.open_prompt(
            tr("Split the file to directory:"),
            &target.to_string_lossy(),
            true,
            move |this, text, queued, window, cx| {
                let (size, summary) = {
                    let form = form.read(cx);
                    (form.part_size(cx), form.summary)
                };
                let Some(size) = size else {
                    return this.show_message(tr("Give the size of a part, e.g. 100MB").into(), cx);
                };
                let size = PartSize::Bytes(size);
                let target = dir.join(text.trim());
                let source = source.clone();
                let start = move |this: &mut Workspace, cx: &mut Context<Workspace>| {
                    let options = SplitOptions { size, summary };
                    let name = source.file_name().unwrap_or_default().to_string_lossy();
                    let planned = Planned {
                        name: format!("Split {name}"),
                        operation: Box::new(SplitOperation::new(
                            source.clone(),
                            target.clone(),
                            options,
                        )),
                    };
                    this.start_operation(planned, queued, None, None, cx);
                };
                match split_plan(len, size) {
                    Some(plan) if plan.parts > MANY_PARTS => this.open_confirm(
                        trf!("That makes {} parts. Continue?", plan.parts),
                        move |this, _, cx| start(this, cx),
                        window,
                        cx,
                    ),
                    _ => start(this, cx),
                }
            },
            window,
            cx,
        );
        self.add_form(view);
    }

    /// `cm_FileLinker`: one part finds the others, several are combined in
    /// their order.
    pub(crate) fn combine_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dir, paths)) = self.selected_paths(cx) else {
            return;
        };
        let target = self.target_folder(&dir, cx);
        let proposal = file_task(move || propose_combine(&paths, &target));
        cx.spawn_in(window, async move |this, cx| {
            let proposal = proposal.await;
            this.update_in(cx, |this, window, cx| {
                let proposal = match proposal {
                    Ok(proposal) => proposal,
                    Err(err) => return this.show_message(err.to_string(), cx),
                };
                if let Some(missing) = &proposal.missing {
                    return this.show_message(trf!("A part is missing: {}", missing.display()), cx);
                }
                let (parts, summary) = (proposal.parts.clone(), proposal.summary);
                let title = trf!(
                    "Combine the parts ({}, {}) to the file:",
                    parts.len(),
                    crate::format::size(proposal.total)
                );
                this.open_prompt(
                    title,
                    &proposal.target.to_string_lossy(),
                    true,
                    move |this, text, queued, _, cx| {
                        let target = dir.join(text.trim());
                        let Some(name) = target.file_name() else {
                            return;
                        };
                        let operation: Box<dyn Operation> = Box::new(CombineOperation::files(
                            parts.clone(),
                            target.clone(),
                            summary.clone(),
                        ));
                        let planned = Planned {
                            name: format!("Combine to {}", name.to_string_lossy()),
                            operation,
                        };
                        this.start_operation(planned, queued, None, None, cx);
                    },
                    window,
                    cx,
                );
                let form = cx.new(|_| PartsForm(proposal.parts));
                this.add_form(form);
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_name_only_problems() {
        assert!(result_of(Vec::new()).is_none());
        let done = VerifySummary {
            ok: 3,
            ..VerifySummary::default()
        };
        let unread = VerifyEvent::UnreadList {
            file: "/a.md5".into(),
            message: "gone".into(),
        };
        let (summary, problems) = result_of(vec![unread, VerifyEvent::Done(done)]).unwrap();
        assert_eq!(summary.ok, 3);
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].detail, "/a.md5  (gone)");
    }

    #[test]
    fn a_size_that_splits_is_proposed() {
        assert_eq!(PART_SIZES[proposed_size(5)], "10MB");
        assert_eq!(PART_SIZES[proposed_size(25 << 20)], "10MB");
        assert_eq!(PART_SIZES[proposed_size(120 << 20)], "100MB");
        assert_eq!(PART_SIZES[proposed_size(1 << 40)], "4482MB - DVD");
    }

    #[test]
    fn sizes_to_choose_from_are_sizes() {
        for size in PART_SIZES {
            assert!(
                parse_part_size(size, 1).is_some_and(|n| n >= 10 << 20),
                "{size}"
            );
        }
    }
}
