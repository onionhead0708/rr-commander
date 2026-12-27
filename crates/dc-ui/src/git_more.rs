// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Showing and marking changed files, `.gitignore`, web addresses, cloning
//! (ADR-000167).

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use dc_git::{GitError, Kind, clone_name, ignore, repository_name};
use gpui::{ClipboardItem, Context, Window};

use crate::{
    config::Config,
    git::{NO_GIT, error_text, git, is_trusted, no_repository},
    git_remote::{GitOperation, explain},
    i18n::{tr, trf},
    location::Location,
    ops::Planned,
    workspace::Workspace,
};

/// Something to add to `.gitignore`.
struct Choice {
    lines: Vec<Vec<u8>>,
    what: String,
}

impl Choice {
    /// The lines as the question shows them.
    fn shown(&self) -> String {
        let first = self.lines.first().map(Vec::as_slice).unwrap_or_default();
        let first = String::from_utf8_lossy(first).into_owned();
        match self.lines.len() {
            0 | 1 => first,
            more => format!("{first} … (+{})", more - 1),
        }
    }
}

/// What can be ignored for `files` (from the root, and whether they are
/// folders).
fn choices(files: &[(PathBuf, bool)]) -> Vec<Choice> {
    let mut choices = Vec::new();
    // One with a line break in its name cannot be told to git: then none.
    let lines: Option<Vec<_>> = files
        .iter()
        .map(|(path, folder)| ignore::line_for(path, *folder))
        .collect();
    if let Some(lines) = lines {
        let what = match files {
            [(_, true)] => tr("this folder").to_owned(),
            [_] => tr("this file").to_owned(),
            files => trf!("these {count} files and folders", files.len()),
        };
        choices.push(Choice { lines, what });
    }
    if files.iter().all(|(_, folder)| !folder) {
        let endings: HashSet<_> = files
            .iter()
            .map(|(path, _)| ignore::line_for_ending(path))
            .collect();
        if endings.len() == 1
            && let Some(Some(line)) = endings.into_iter().next()
        {
            choices.push(Choice {
                lines: vec![line],
                what: tr("all files with this extension").to_owned(),
            });
        }
    }
    let above: HashSet<_> = files.iter().map(|(path, _)| path.parent()).collect();
    if above.len() == 1
        && let Some(Some(folder)) = above.into_iter().next()
        && let Some(line) = ignore::line_for(folder, true)
    {
        choices.push(Choice {
            lines: vec![line],
            what: tr("the whole folder they are in").to_owned(),
        });
    }
    choices
}

impl Workspace {
    /// `cm_GitShowChanged`: all changed files of the repository in the panel,
    /// as Find Files shows its results; shown already, back to the folder.
    pub(crate) fn git_show_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_panel().read(cx).shows_changed() {
            self.update_active(cx, |panel, cx| {
                panel.leave_changed(cx);
            });
            return self.focus_active(window, cx);
        }
        let Some(repository) = self.active_panel().read(cx).repository().cloned() else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        let repo = repository.read(cx).repo().clone();
        let settings = &Config::get(cx).settings.git;
        let (program, trusted) = (settings.program.clone(), is_trusted(settings, &repo.root));
        let root = Location::Local(repo.root.clone());
        let work = crate::location::file_task(move || {
            let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
            let changes = git
                .changes(&repo, trusted, &[PathBuf::new()])
                .map_err(error_text)?;
            let paths = changes
                .into_iter()
                .filter(|change| change.kind != Kind::Ignored)
                .map(|change| change.path);
            // A file can be taken out of git and be there still.
            let mut known = HashSet::new();
            let (there, gone): (Vec<_>, Vec<_>) = paths
                .filter(|path| known.insert(path.clone()))
                .partition(|path| repo.root.join(path).symlink_metadata().is_ok());
            Ok::<_, String>((there, gone.len()))
        });
        let side = self.active;
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await;
            this.update_in(cx, |this, window, cx| {
                let (there, gone) = match found {
                    Ok(found) => found,
                    Err(err) => return this.show_message(err, cx),
                };
                // The user has gone elsewhere since.
                let panel = this.side_panel(side).clone();
                if this.active != side || panel.read(cx).repository() != Some(&repository) {
                    return;
                }
                let message = match (there.len(), gone) {
                    (0, 0) => tr("No files have changed").to_owned(),
                    (count, 0) => trf!("Changed files: {count}", count),
                    (count, gone) => trf!(
                        "Changed files: {count}. Deleted, only in the commit window: {gone}",
                        count,
                        gone
                    ),
                };
                if !there.is_empty() {
                    this.update_active(cx, |panel, cx| panel.show_changed(root, there, cx));
                    this.focus_active(window, cx);
                }
                this.show_message(message, cx);
            })
            .ok();
        })
        .detach();
    }

    /// `cm_GitMarkChanged`: selects the changed files shown in the panel.
    pub(crate) fn git_mark_changed(&mut self, cx: &mut Context<Self>) {
        let panel = self.active_panel().clone();
        let marked = panel.update(cx, |panel, cx| panel.mark_changed(cx));
        let message = match marked {
            None => no_repository(cx).to_owned(),
            Some(0) => tr("No changed files here. Folders are not marked").to_owned(),
            Some(count) => trf!("Marked changed files: {count}", count),
        };
        self.show_message(message, cx);
    }

    /// `cm_GitIgnore`: adds the selection to `.gitignore`.
    pub(crate) fn git_ignore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let Some(repository) = panel.repository().cloned() else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        let wanted = panel.git_targets();
        if wanted.is_empty() {
            return self.show_message(tr("No files selected").into(), cx);
        }
        let repo = repository.read(cx).repo().clone();
        let program = Config::get(cx).settings.git.program.clone();
        let work = {
            let (repo, program, wanted) = (repo.clone(), program.clone(), wanted.clone());
            crate::location::file_task(move || {
                let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
                if git.follows_any(&repo, &wanted).map_err(error_text)? {
                    let text = tr("Ignoring has no effect on files that git already follows");
                    return Err(text.to_owned());
                }
                if git.ignores_all(&repo, &wanted).map_err(error_text)? {
                    return Err(tr("Already ignored").to_owned());
                }
                let files: Vec<_> = wanted
                    .into_iter()
                    .map(|path| {
                        // Not a link to one: git takes that for a file.
                        let about = repo.root.join(&path).symlink_metadata();
                        (path, about.is_ok_and(|about| about.is_dir()))
                    })
                    .collect();
                let mut choices = choices(&files);
                // The last one is their folder; others in it may be followed.
                if let Some(folder) = files[0].0.parent().filter(|p| !p.as_os_str().is_empty())
                    && files.iter().all(|(path, _)| path.parent() == Some(folder))
                    && git
                        .follows_any(&repo, &[folder.to_owned()])
                        .map_err(error_text)?
                {
                    choices.pop();
                }
                Ok(choices)
            })
        };
        cx.spawn_in(window, async move |this, cx| {
            let choices = work.await;
            this.update_in(cx, |this, window, cx| {
                let choices = match choices {
                    Ok(choices) if choices.is_empty() => {
                        let text = tr("This name cannot be written in .gitignore");
                        return this.show_message(text.into(), cx);
                    }
                    Ok(choices) => choices,
                    Err(err) => return this.show_message(err, cx),
                };
                let mut rows: Vec<_> = choices
                    .iter()
                    .map(|choice| (choice.shown(), choice.what.clone()))
                    .collect();
                rows.push((tr("Cancel").to_owned(), String::new()));
                this.git_choose(
                    tr("Add to .gitignore:").to_owned(),
                    rows,
                    move |_, index, window, cx| {
                        let Some(choice) = choices.get(index) else {
                            return;
                        };
                        let (repo, program) = (repo.clone(), program.clone());
                        let (lines, wanted) = (choice.lines.clone(), wanted.clone());
                        let repository = repository.clone();
                        let work = crate::location::file_task(move || {
                            repo.ignore(&lines).map_err(|err| err.to_string())?;
                            let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
                            git.ignores_all(&repo, &wanted).map_err(error_text)
                        });
                        cx.spawn_in(window, async move |this, cx| {
                            let done = work.await;
                            this.update(cx, |this, cx| {
                                let message = match done {
                                    Ok(true) => tr("Added to .gitignore").to_owned(),
                                    Ok(false) => {
                                        tr("Added to .gitignore, but another rule there or in a \
                                         folder below keeps the files")
                                        .to_owned()
                                    }
                                    Err(err) => format!(".gitignore: {err}"),
                                };
                                this.show_message(message, cx);
                                repository.update(cx, |repository, cx| repository.look_now(cx));
                            })
                            .ok();
                        })
                        .detach();
                    },
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// `cm_GitCopyWebAddress`: of the file under the cursor, or of the folder.
    pub(crate) fn git_copy_web_address(&mut self, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let Some((repository, path)) = panel.repository().cloned().zip(panel.git_place()) else {
            return self.show_message(no_repository(cx).into(), cx);
        };
        let repo = repository.read(cx).repo().clone();
        let program = Config::get(cx).settings.git.program.clone();
        let work = crate::location::file_task(move || {
            let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
            git.web_address(&repo, &path).map_err(explain)
        });
        cx.spawn(async move |this, cx| {
            let address = work.await;
            this.update(cx, |this, cx| match address {
                Ok(address) => {
                    this.show_message(trf!("Copied: {address}", &address), cx);
                    cx.write_to_clipboard(ClipboardItem::new_string(address));
                }
                Err(err) => this.show_message(err, cx),
            })
            .ok();
        })
        .detach();
    }

    /// `cm_GitClone`: into the folder of the active panel.
    pub(crate) fn git_clone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.active_panel().read(cx);
        let Some(dir) = panel.location().local_dir().map(Path::to_owned) else {
            let text = tr("A repository can only be cloned into a local folder");
            return self.show_message(text.into(), cx);
        };
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        let copied = copied.filter(|text| repository_name(text).is_some());
        let title = trf!("Clone a repository into {}", dir.display().to_string());
        self.open_prompt_pair(
            title,
            (tr("Folder (empty: called like the repository)").into(), ""),
            (
                tr("Address of the repository").into(),
                copied.as_deref().unwrap_or_default().trim(),
            ),
            Vec::new(),
            move |this, folder, address, _, window, cx| {
                let address = address.trim();
                if address.is_empty() {
                    return;
                }
                let name = match folder.trim() {
                    "" => clone_name(address),
                    name => Some(name.to_owned()),
                };
                match name.filter(|name| is_name(name)) {
                    Some(name) => this.start_clone(dir.clone(), address, name, window, cx),
                    None => {
                        let text = tr("Type a name for the folder, without / in it");
                        this.show_message(text.into(), cx)
                    }
                }
            },
            window,
            cx,
        );
    }

    fn start_clone(
        &mut self,
        dir: PathBuf,
        address: &str,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let program = Config::get(cx).settings.git.program.clone();
        let title = trf!("Clone {name}", &name);
        let args = ["clone", "--", address, &name].map(str::to_owned).to_vec();
        let (operation, end) = {
            let (dir, address, name) = (dir.clone(), address.to_owned(), name.clone());
            GitOperation::new(title.clone(), program, move |git, talk| {
                git.clone_to(&dir, &address, &name, talk)
            })
        };
        let planned = Planned {
            name: title.clone(),
            operation: Box::new(operation),
        };
        let side = self.active;
        let window = window.window_handle();
        self.start_then(planned, false, cx, move |_, _, cx| {
            let Some(end) = end.lock().ok().and_then(|mut end| end.take()) else {
                return;
            };
            // Not in here: the window is at work with us.
            cx.spawn(async move |this, cx| {
                window
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| match end {
                            Ok(()) => {
                                this.side_panel(side).clone().update(cx, |panel, cx| {
                                    if panel.location().local_dir() == Some(dir.as_path()) {
                                        panel.focus_name(name.as_str().into(), cx);
                                    }
                                });
                                this.show_message(trf!("Cloned: {name}", &name), cx);
                            }
                            Err(GitError::Failed(text)) if this.dialog.is_none() => {
                                this.offer_terminal(title, &text, args, dir, window, cx)
                            }
                            Err(err) => this.show_message(format!("{title}: {}", explain(err)), cx),
                        })
                    })
                    .ok();
            })
            .detach();
        });
    }
}

/// Whether a folder can be called `name`, and is made right here.
fn is_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\'])
        && !(cfg!(windows) && name.contains([':', '*', '?', '"', '<', '>', '|']))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(files: &[(&str, bool)]) -> Vec<String> {
        let files: Vec<_> = files.iter().map(|(p, f)| (PathBuf::from(p), *f)).collect();
        choices(&files).iter().map(Choice::shown).collect()
    }

    #[test]
    fn what_can_be_ignored() {
        assert_eq!(shown(&[("a.log", false)]), ["/a.log", "*.log"]);
        assert_eq!(shown(&[("d/x", false)]), ["/d/x", "/d/"]);
        assert_eq!(shown(&[("d/out", true)]), ["/d/out/", "/d/"]);
        assert_eq!(
            shown(&[("d/a.o", false), ("d/b.o", false)]),
            ["/d/a.o … (+1)", "*.o", "/d/"]
        );
        assert_eq!(shown(&[("a.o", false), ("d/b.c", false)]), ["/a.o … (+1)"]);
    }

    #[test]
    fn names_of_folders() {
        assert!(is_name("a b"));
        for name in ["", ".", "..", "a/b", r"a\b"] {
            assert!(!is_name(name), "{name}");
        }
    }
}
