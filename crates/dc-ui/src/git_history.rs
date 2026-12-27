// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The history window (`cm_GitHistory`, ADR-000171): the commits that changed
//! a file, to compare with, to look at and to bring back.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use dc_core::{OpContext, OpError, OpOutcome, Operation};
use dc_dnd::{Cancel, FilePromise as _, Staging};
use dc_git::Revision;
use dc_vfs_trash::TrashOperation;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    AnyWindowHandle, App, AppContext as _, ClickEvent, ClipboardItem, Context, FocusHandle,
    KeyDownEvent, Render, ScrollStrategy, SharedString, UniformListScrollHandle, WeakEntity,
    Window, div, prelude::*, px, size, uniform_list,
};
use gpui_component::{ActiveTheme as _, Root, TitleBar, scroll::Scrollbar};

use crate::{
    buttons::{ButtonIcon, ButtonRow, icon_button},
    config::Config,
    copies::Original,
    dialog::button,
    format,
    git::{NO_GIT, error_text, git, no_repository, same_contents},
    git_actions::trash,
    git_tree::{GitPromise, GitVersion, open_repository, scratch_in, to_look_at},
    i18n::{tr, trf},
    location::Location,
    ops::Planned,
    workspace::Workspace,
};

const ROW: f32 = 22.0;
const DATE_W: f32 = 130.0;
const AUTHOR_W: f32 = 150.0;

impl Workspace {
    /// `cm_GitHistory`: the commits that changed the file under the cursor;
    /// in an earlier version, those up to it.
    pub(crate) fn git_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let row = panel.model().cursor_or_gone();
        let file = row.filter(|row| !row.entry.is_dir_like());
        let file = file.map(|row| row.entry.name.clone());
        let place = if let Location::Git { version, path } = panel.location() {
            let folder = path.strip_prefix("/").unwrap_or(path).to_owned();
            Some((version.root.clone(), Some(version.id.clone()), folder))
        } else if let Some(repository) = panel.repository() {
            if repository.read(cx).is_untrusted() {
                return self.show_git_problem(self.active, window, cx);
            }
            let folder = panel.git_prefix().unwrap_or(Path::new("")).to_owned();
            Some((repository.read(cx).root().to_owned(), None, folder))
        } else {
            None
        };
        let Some((root, from, folder)) = place else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        let Some(name) = file else {
            return self.show_message(tr("Put the cursor on a file to see its history").into(), cx);
        };
        let file = folder.join(name);
        let workspace = cx.entity().downgrade();
        let main = window.window_handle();
        let bounds = gpui::Bounds::centered(None, size(px(900.0), px(560.0)), cx);
        let opened = cx.open_window(
            crate::chrome::window_options(bounds, size(px(700.0), px(320.0))),
            |window, cx| {
                window.set_window_title(tr("File history — RR Commander"));
                let view = cx.new(|cx| HistoryWindow::new(workspace, main, root, from, file, cx));
                let focus = view.read(cx).focus.clone();
                window.focus(&focus, cx);
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        if let Err(err) = opened {
            tracing::error!("cannot open the history window: {err:#}");
        }
    }
}

struct HistoryWindow {
    workspace: WeakEntity<Workspace>,
    main_window: AnyWindowHandle,
    focus: FocusHandle,
    root: PathBuf,
    /// The user's file, from the root.
    file: PathBuf,
    rows: Vec<Revision>,
    cursor: usize,
    loading: bool,
    /// Asks whether to bring back this row.
    asking: Option<usize>,
    status: SharedString,
    scroll: UniformListScrollHandle,
}

/// What two files are compared.
#[derive(Clone, Copy, PartialEq, Eq)]
enum With {
    Mine,
    Before,
}

/// A commit by its number.
fn version(root: &Path, id: &str) -> GitVersion {
    GitVersion::new(root, "", id)
}

/// The two files, the older one first; `None` if they are the same. One that
/// is not there is empty. Blocks.
fn sides(
    root: &Path,
    file: &Path,
    revision: &Revision,
    with: With,
    staging: &Staging,
) -> Result<Option<[PathBuf; 2]>, String> {
    let empty = |name: &Path| {
        let dir = staging.session_dir(uuid::Uuid::new_v4());
        let path = dir.join(name.file_name().unwrap_or_default());
        let made = crate::copies::make_private_dir(&dir).and_then(|()| fs::write(&path, ""));
        made.map(|()| path).map_err(|err| err.to_string())
    };
    let then = |id: Option<&String>, path: Option<&PathBuf>| match (id, path) {
        (Some(id), Some(path)) => {
            to_look_at(&version(root, id), &Path::new("/").join(path), staging)
        }
        _ => empty(file),
    };
    let this = then(Some(&revision.id), revision.path.as_ref())?;
    let pair = match with {
        With::Before => [
            then(revision.parent.as_ref(), revision.before.as_ref())?,
            this,
        ],
        With::Mine => {
            let mine = root.join(file);
            match mine.symlink_metadata().is_ok() {
                true => [this, mine],
                false => [this, empty(file)?],
            }
        }
    };
    let same = same_contents(&pair[0], &pair[1]).map_err(|err| err.to_string())?;
    Ok((!same).then_some(pair))
}

impl HistoryWindow {
    fn new(
        workspace: WeakEntity<Workspace>,
        main_window: AnyWindowHandle,
        root: PathBuf,
        from: Option<String>,
        file: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let program = Config::get(cx).settings.git.program.clone();
        let (sender, receiver) = mpsc::unbounded();
        let (at, wanted) = (root.clone(), file.clone());
        let work = crate::location::file_task(move || {
            let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
            let repo = open_repository(&at)?;
            // Nobody listens any more once the window is closed.
            git.history(&repo, from.as_deref(), &wanted, &mut |revision| {
                sender.unbounded_send(revision).is_ok()
            })
            .map_err(error_text)
        });
        cx.spawn(async move |this, cx| {
            let mut found = receiver.ready_chunks(500);
            while let Some(revisions) = found.next().await {
                let shown = this.update(cx, |this, cx| {
                    this.rows.extend(revisions);
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
            let done = work.await;
            this.update(cx, |this, cx| {
                this.loading = false;
                if let Err(err) = done {
                    this.status = err.into();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        Self {
            workspace,
            main_window,
            focus: cx.focus_handle(),
            root,
            file,
            rows: Vec::new(),
            cursor: 0,
            loading: true,
            asking: None,
            status: SharedString::default(),
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn say(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = text.into();
        cx.notify();
    }

    fn with_workspace(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let workspace = self.workspace.clone();
        self.main_window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |this, cx| f(this, window, cx)).ok();
            })
            .ok();
    }

    /// The file in the commit under the cursor.
    fn current(&mut self, cx: &mut Context<Self>) -> Option<Location> {
        let revision = self.rows.get(self.cursor)?;
        let Some(path) = &revision.path else {
            self.say(tr("This commit deleted the file"), cx);
            return None;
        };
        Some(Location::Git {
            version: version(&self.root, &revision.id),
            path: Path::new("/").join(path),
        })
    }

    fn compare(&mut self, with: With, cx: &mut Context<Self>) {
        let Some(revision) = self.rows.get(self.cursor).cloned() else {
            return;
        };
        let (root, file) = (self.root.clone(), self.file.clone());
        let work = crate::location::file_task(move || {
            sides(&root, &file, &revision, with, &Staging::default_location())
        });
        self.say("", cx);
        cx.spawn(async move |this, cx| {
            let sides = work.await;
            this.update(cx, |this, cx| match sides {
                Ok(Some(paths)) => this.with_workspace(cx, move |workspace, _, cx| {
                    workspace.run_differ(&paths, false, cx)
                }),
                Ok(None) => this.say(tr("No differences"), cx),
                Err(err) => this.say(err, cx),
            })
            .ok();
        })
        .detach();
    }

    fn view(&mut self, cx: &mut Context<Self>) {
        let Some((dir, name)) = self.current(cx).and_then(|file| file.parent()) else {
            return;
        };
        let file = Original {
            dir,
            name,
            size: 0,
            modified: None,
        };
        self.with_workspace(cx, |workspace, window, cx| {
            workspace.view_or_edit_copy(file, false, window, cx)
        });
    }

    fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.current(cx) else {
            return;
        };
        self.with_workspace(cx, move |workspace, window, cx| {
            workspace.go_to_location(&file, window, cx);
            window.activate_window();
        });
        window.remove_window();
    }

    fn ask(&mut self, cx: &mut Context<Self>) {
        if self.current(cx).is_some() {
            self.asking = Some(self.cursor);
            self.say("", cx);
        }
    }

    fn bring_back(&mut self, cx: &mut Context<Self>) {
        let Some(revision) = self.asking.take().and_then(|row| self.rows.get(row)) else {
            return;
        };
        let Some(path) = &revision.path else {
            return;
        };
        let operation = BringBack {
            version: version(&self.root, &revision.id),
            path: Path::new("/").join(path),
            to: self.root.join(&self.file),
            trash: Box::new(trash),
        };
        let planned = Planned {
            name: tr("Bring back an earlier version").to_owned(),
            operation: Box::new(operation),
        };
        let me = cx.entity().downgrade();
        self.with_workspace(cx, move |workspace, _, cx| {
            // The window may be closed by then.
            let done = move |cx: &mut App| {
                me.update(cx, |_, cx| cx.notify()).ok();
            };
            workspace.start_operation_then(planned, Box::new(done), cx);
        });
        cx.notify();
    }

    fn move_cursor(&mut self, to: usize, cx: &mut Context<Self>) {
        self.cursor = to.min(self.rows.len().saturating_sub(1));
        self.asking = None;
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        self.say("", cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let now = self.cursor;
        match event.keystroke.key.as_str() {
            "escape" if self.asking.take().is_some() => cx.notify(),
            "escape" => window.remove_window(),
            "enter" if self.asking.is_some() => self.bring_back(cx),
            "enter" if modifiers.secondary() => self.compare(With::Before, cx),
            "enter" => self.compare(With::Mine, cx),
            "f3" => self.view(cx),
            "up" => self.move_cursor(now.saturating_sub(1), cx),
            "down" => self.move_cursor(now + 1, cx),
            "pageup" => self.move_cursor(now.saturating_sub(15), cx),
            "pagedown" => self.move_cursor(now + 15, cx),
            "home" => self.move_cursor(0, cx),
            "end" => self.move_cursor(usize::MAX, cx),
            "c" if modifiers.secondary() => {
                if let Some(revision) = self.rows.get(now) {
                    cx.write_to_clipboard(ClipboardItem::new_string(revision.id.clone()));
                    self.say(tr("The commit's number was copied"), cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let revision = &self.rows[index];
        let part = |text: String| {
            div()
                .flex_none()
                .overflow_hidden()
                .text_ellipsis()
                .child(text)
        };
        // Only where it changes: else it would be on every older row.
        let note = match (&revision.before, &revision.path) {
            (_, None) => Some(tr("deleted").to_owned()),
            (Some(old), Some(new)) if old != new => {
                Some(trf!("renamed from {}", dc_core::slashes(old)))
            }
            (None, _) => Some(tr("new").to_owned()),
            _ => None,
        };
        div()
            .id(("revision", index))
            .h(px(ROW))
            .w_full()
            .px_2()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .whitespace_nowrap()
            .when(index == self.cursor, |row| row.bg(theme.list_active))
            .child(part(format::time(revision.time)).w(px(DATE_W)))
            .child(part(revision.author.clone()).w(px(AUTHOR_W)))
            .child(part(revision.subject.clone()).flex_1().min_w_0())
            .children(note.map(|note| {
                part(note)
                    .max_w(px(260.0))
                    .text_color(theme.muted_foreground)
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                this.move_cursor(index, cx);
                if event.click_count() == 2 {
                    this.compare(With::Mine, cx);
                }
            }))
            .into_any_element()
    }
}

impl Render for HistoryWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let line = || div().flex().flex_row().items_center().gap_2().flex_none();
        let list = uniform_list(
            "revisions",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|index| this.render_row(index, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let empty = match self.rows.is_empty() {
            true if self.loading => Some(tr("Reading…")),
            true if self.status.is_empty() => Some(tr("No commit has this file yet.")),
            _ => None,
        };
        let status = match self.status.is_empty() {
            false => self.status.clone(),
            true if self.loading => trf!("{} commits so far…", self.rows.len()).into(),
            true => trf!("{} commits", self.rows.len()).into(),
        };
        let key = |text: &'static str| match cfg!(target_os = "macos") {
            true => text.replace("Ctrl+Enter", "⌘↩"),
            false => text.to_owned(),
        };
        let question = self.asking.and_then(|row| self.rows.get(row)).map(|r| {
            let text = trf!(
                "Bring back the version of {}? Your file goes to the trash.",
                format::time(r.time)
            );
            line()
                .p_2()
                .border_1()
                .border_color(theme.list_active_border)
                .rounded_sm()
                .child(div().flex_1().child(text))
                .child(
                    ButtonRow::new()
                        .accept(
                            icon_button(&theme, "yes", ButtonIcon::PutBack, tr("Bring back"), true)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.bring_back(cx)),
                                ),
                        )
                        .cancel(
                            icon_button(&theme, "no", ButtonIcon::Cross, tr("Cancel"), false)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.asking = None;
                                    cx.notify();
                                })),
                        ),
                )
        });
        let buttons = line()
            .flex_wrap()
            .child(
                button(
                    &theme,
                    "mine".into(),
                    tr("Compare with my file (Enter)").into(),
                    self.asking.is_none(),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.compare(With::Mine, cx))),
            )
            .child(
                button(
                    &theme,
                    "before".into(),
                    key(tr("What this commit changed (Ctrl+Enter)")).into(),
                    false,
                )
                .on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.compare(With::Before, cx)),
                ),
            )
            .child(
                button(&theme, "view".into(), tr("View (F3)").into(), false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.view(cx))),
            )
            .child(
                button(&theme, "back".into(), tr("Bring back...").into(), false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.ask(cx))),
            )
            .child(
                button(&theme, "folder".into(), tr("Open its folder").into(), false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.open_folder(window, cx)),
                ),
            );
        div()
            .id("history-window")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.0))
            .when(crate::chrome::own_title_bar(window), |this| {
                this.child(
                    TitleBar::new().child(div().flex_1().text_center().child(tr("File history"))),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .gap_2()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_none()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(self.root.join(&self.file).display().to_string()),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.colors.list)
                            .child(list)
                            .child(Scrollbar::vertical(&self.scroll))
                            .children(empty.map(|text| {
                                div()
                                    .absolute()
                                    .top_2()
                                    .left_2()
                                    .text_color(theme.muted_foreground)
                                    .child(text)
                            })),
                    )
                    .children(question)
                    .child(buttons)
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme.muted_foreground)
                            .child(status),
                    ),
            )
    }
}

/// Puts a file of a commit in the place of the user's, which goes to the
/// trash.
struct BringBack {
    version: GitVersion,
    path: PathBuf,
    to: PathBuf,
    trash: Box<dyn Fn(Vec<PathBuf>) -> TrashOperation + Send>,
}

impl Operation for BringBack {
    fn run(&mut self, ctx: &mut OpContext) -> Result<OpOutcome, OpError> {
        let to = &self.to;
        let failed = |source: io::Error| OpError::Io {
            path: to.clone(),
            source,
        };
        let there = || to.symlink_metadata();
        if there().is_ok_and(|about| about.is_dir()) {
            return Err(OpError::Invalid(trf!(
                "{}: there is a folder of this name now",
                to.display()
            )));
        }
        let (Some(folder), Some(name)) = (to.parent(), to.file_name()) else {
            return Err(failed(io::ErrorKind::InvalidInput.into()));
        };
        fs::create_dir_all(folder).map_err(failed)?;
        // First all that can fail; then the user's file moves.
        let scratch = scratch_in(folder).map_err(failed)?;
        let new = scratch.path().join("new");
        let promise = GitPromise {
            version: self.version.clone(),
            path: self.path.clone(),
            name: name.to_string_lossy().into_owned(),
            is_dir: false,
        };
        promise.write_to(&new, &Cancel::new()).map_err(failed)?;
        if new.symlink_metadata().is_ok_and(|about| about.is_file()) {
            // It changes now; programs like `make` look at that.
            let file = fs::File::options().write(true).open(&new);
            file.and_then(|file| file.set_modified(SystemTime::now()))
                .map_err(failed)?;
        }
        ctx.check()?;
        if there().is_ok() {
            (self.trash)(vec![to.clone()]).run(ctx)?;
            if there().is_ok() {
                // The user kept it.
                return Ok(OpOutcome { complete: false });
            }
        }
        fs::rename(&new, to).map_err(failed)?;
        Ok(OpOutcome { complete: true })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_core::{
        ask::{Answer, Choice, Question},
        control::Control,
    };
    use dc_vfs_trash::TrashOptions;

    struct FakeTrash(PathBuf);

    impl dc_vfs_trash::Trasher for FakeTrash {
        fn trash(&self, path: &Path) -> Result<(), String> {
            let to = self.0.join(path.file_name().unwrap());
            fs::rename(path, to).map_err(|err| err.to_string())
        }
    }

    #[test]
    fn comparing_and_bringing_back() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("project");
        let bin = temp.path().join("trash");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(&bin).unwrap();
        let run = |args: &[&str]| {
            let mut git = std::process::Command::new("git");
            git.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
            git.args(["-c", "commit.gpgsign=false"]).args(args);
            let out = git.current_dir(&folder).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        run(&["init", "-q"]);
        run(&["config", "core.autocrlf", "false"]);
        fs::write(folder.join("old name"), "one").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "1"]);
        run(&["mv", "old name", "a"]);
        run(&["commit", "-qm", "2"]);
        fs::write(folder.join("a"), "three").unwrap();
        run(&["commit", "-qam", "3"]);
        fs::write(folder.join("a"), "mine").unwrap();

        let repo = dc_git::find(&folder).unwrap().repo;
        let mut found = Vec::new();
        let git = git("").unwrap();
        git.history(&repo, None, Path::new("a"), &mut |revision| {
            found.push(revision);
            true
        })
        .unwrap();
        assert_eq!(found.len(), 3);
        let staging = Staging::at(temp.path().join("staging"));
        let texts = |row: usize, with| {
            let sides = sides(&repo.root, Path::new("a"), &found[row], with, &staging);
            let pair = sides.unwrap()?;
            Some(pair.map(|path| fs::read_to_string(path).unwrap()))
        };
        let pair = |a: &str, b: &str| Some([a.to_owned(), b.to_owned()]);
        assert_eq!(texts(0, With::Mine), pair("three", "mine"));
        assert_eq!(texts(0, With::Before), pair("one", "three"));
        // Only renamed.
        assert_eq!(texts(1, With::Before), None);
        assert_eq!(texts(2, With::Before), pair("", "one"));

        let bring_back = |row: usize, to: &str| {
            let bin = bin.clone();
            let mut operation = BringBack {
                version: version(&repo.root, &found[row].id),
                path: Path::new("/").join(found[row].path.as_ref().unwrap()),
                to: repo.root.join(to),
                trash: Box::new(move |paths| {
                    let bin = Box::new(FakeTrash(bin.clone()));
                    TrashOperation::with_trasher(paths, TrashOptions::default(), bin)
                }),
            };
            let asker = Box::new(|_: &Question| Answer::from(Choice::Skip));
            let mut ctx = OpContext::new(Control::new(), asker, None);
            operation.run(&mut ctx).map(|outcome| outcome.complete)
        };
        let read = |path: &str| fs::read_to_string(temp.path().join(path)).ok();
        assert!(bring_back(2, "a").unwrap());
        assert_eq!(read("project/a").unwrap(), "one");
        assert_eq!(read("trash/a").unwrap(), "mine");
        assert!(bring_back(0, "gone/a").unwrap());
        assert_eq!(read("project/gone/a").unwrap(), "three");
        // A folder in its place stays.
        assert!(bring_back(0, "gone").is_err());
        // What the trash refuses stays as well.
        fs::remove_dir_all(&bin).unwrap();
        fs::write(folder.join("a"), "mine").unwrap();
        assert!(!bring_back(0, "a").unwrap());
        assert_eq!(read("project/a").unwrap(), "mine");
        let names = fs::read_dir(&folder).unwrap();
        assert_eq!(names.count(), 3, "something was left behind");
    }
}
