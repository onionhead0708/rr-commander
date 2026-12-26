// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! git's stash (ADR-000169). Always called that, as "Stash" is our own
//! collection of files.

use dc_git::{Git, GitError, Repo, Stashed, Switch, Talk};
use gpui::{Context, Entity, Window};

use crate::{
    config::Config,
    file_box::FileBox,
    git::{NO_GIT, NO_REPOSITORY, Repository, error_text, git},
    git_remote::Remote,
    i18n::{tr, trf},
    workspace::Workspace,
};

/// So many files are named above the question what to do with them.
const NAMED: usize = 8;

/// Puts the changes aside and switches. If that fails they are back at once.
pub(crate) fn switch_without_changes(
    git: &Git,
    repo: &Repo,
    trusted: bool,
    to: &Switch,
    talk: &mut Talk<'_>,
) -> Result<(), GitError> {
    let message = trf!("Before switching to {}", to.name());
    git.stash(repo, trusted, &message, true, talk)?;
    let entry = git.last_stashed(repo)?.ok_or(GitError::NotStashed)?;
    git.switch(repo, trusted, to, talk).map_err(|err| {
        match git.unstash(repo, trusted, &entry, true, talk) {
            Ok(_) => err,
            Err(again) => GitError::Local(trf!(
                "{}. Your changes are in git's stash: {}",
                err.to_string(),
                again.to_string()
            )),
        }
    })
}

impl Workspace {
    /// `cm_GitStashSave`: asks for a message, and puts the changes aside.
    pub(crate) fn git_stash_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.active_panel().read(cx).repository().cloned() else {
            return self.show_message(tr(NO_REPOSITORY).into(), cx);
        };
        let clean = |repository: &Repository| repository.status().is_some_and(|s| s.is_clean());
        if clean(repository.read(cx)) {
            return self.show_message(tr("There are no changes to put aside").into(), cx);
        }
        self.open_prompt_with_checks(
            tr("Put all changes in git's stash. A message, if you like:"),
            "",
            false,
            vec![(tr("With new files that git does not know yet").into(), true)],
            move |this, message, _, checks, window, cx| {
                let what = Remote::Stash {
                    message: message.trim().to_owned(),
                    new: checks.first().copied().unwrap_or(true),
                };
                this.git_remote_of(repository.clone(), what, window, cx);
            },
            window,
            cx,
        );
    }

    /// `cm_GitStashList`: what is in the stash, to bring it back.
    pub(crate) fn git_stash_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.active_panel().read(cx).repository().cloned() else {
            return self.show_message(tr(NO_REPOSITORY).into(), cx);
        };
        let repo = repository.read(cx).repo().clone();
        let program = Config::get(cx).settings.git.program.clone();
        let work = crate::location::file_task(move || {
            let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
            git.stashes(&repo).map_err(error_text)
        });
        cx.spawn_in(window, async move |this, cx| {
            let entries = work.await;
            this.update_in(cx, |this, window, cx| {
                let entries = match entries {
                    Ok(entries) => entries,
                    Err(err) => return this.show_message(err, cx),
                };
                if entries.is_empty() {
                    return this.show_message(tr("git's stash is empty").into(), cx);
                }
                let rows = entries
                    .iter()
                    .map(|entry| (crate::format::time(Some(entry.time)), entry.text.clone()))
                    .collect();
                this.git_choose(
                    tr("git's stash: what to bring back or delete?").to_owned(),
                    rows,
                    move |this, row, window, cx| {
                        if let Some(entry) = entries.get(row) {
                            this.git_stashed(repository.clone(), entry.clone(), window, cx);
                        }
                    },
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// Asks what to do with an entry.
    fn git_stashed(
        &mut self,
        repository: Entity<Repository>,
        entry: Stashed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repo = repository.read(cx).repo().clone();
        let program = Config::get(cx).settings.git.program.clone();
        let work = {
            let entry = entry.clone();
            crate::location::file_task(move || {
                let git = git(&program).ok_or_else(|| tr(NO_GIT).to_owned())?;
                git.stashed_files(&repo, &entry).map_err(error_text)
            })
        };
        cx.spawn_in(window, async move |this, cx| {
            let files = work.await;
            this.update_in(cx, |this, window, cx| {
                let files = match files {
                    Ok(files) => files,
                    Err(err) => return this.show_message(err, cx),
                };
                let mut title = trf!("{} ({} files)", &entry.text, files.len());
                for file in files.iter().take(NAMED) {
                    title += &format!("\n    {}", file.display());
                }
                if files.len() > NAMED {
                    title += "\n    …";
                }
                let rows = [
                    (tr("Bring back"), tr("and take it out of the stash")),
                    (tr("Bring back a copy"), tr("it stays in the stash too")),
                    (tr("Delete..."), tr("without bringing it back")),
                    (tr("Cancel"), ""),
                ];
                let rows = rows.map(|(a, b)| (a.to_owned(), b.to_owned())).to_vec();
                this.git_choose(
                    title,
                    rows,
                    move |this, row, window, cx| {
                        let (repository, entry) = (repository.clone(), entry.clone());
                        let remove = match row {
                            0 => true,
                            1 => false,
                            2 => {
                                let what = Remote::DropStashed(entry.clone());
                                return this.open_confirm_files(
                                    trf!("Delete \"{}\" from git's stash?", &entry.text),
                                    FileBox::new(files.iter().map(|file| ("", file.as_path()))),
                                    tr("These changes cannot be brought back then."),
                                    move |this, window, cx| {
                                        let what = what.clone();
                                        this.git_remote_of(repository.clone(), what, window, cx)
                                    },
                                    window,
                                    cx,
                                );
                            }
                            _ => return,
                        };
                        let what = Remote::Unstash { entry, remove };
                        this.git_remote_of(repository, what, window, cx);
                    },
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// Changes are in the way of switching to a branch.
    pub(crate) fn git_switch_blocked(
        &mut self,
        repository: Entity<Repository>,
        to: Switch,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut title = trf!(
            "Switch to {}: not done. Your files are as before.",
            to.name()
        );
        let lines: Vec<&str> = text.lines().collect();
        for line in lines.iter().take(NAMED) {
            title += &format!("\n{}", line.replace('\t', "    "));
        }
        if lines.len() > NAMED {
            title += "\n…";
        }
        let rows = [
            (
                tr("Put the changes aside and switch"),
                tr("into git's stash, with new files"),
            ),
            (tr("Show the changed files"), ""),
            (tr("Cancel"), ""),
        ];
        let rows = rows.map(|(a, b)| (a.to_owned(), b.to_owned())).to_vec();
        self.git_choose(
            title,
            rows,
            move |this, row, window, cx| match row {
                0 => {
                    let what = Remote::StashAndSwitch(to.clone());
                    this.git_remote_of(repository.clone(), what, window, cx)
                }
                1 => this.git_show_changed(window, cx),
                _ => {}
            },
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_are_back_if_the_switch_fails() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let run = |args: &[&str]| {
            let config = ["-c", "user.name=t", "-c", "user.email=t@t"];
            let mut command = std::process::Command::new("git");
            command.current_dir(root).args(config).args(args);
            assert!(command.output().unwrap().status.success(), "{args:?}");
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a"), "1").unwrap();
        run(&["add", "a"]);
        run(&["commit", "-qm", "1"]);
        run(&["branch", "topic"]);
        std::fs::write(root.join("a"), "2").unwrap();
        std::fs::write(root.join("new"), "n").unwrap();
        let repo = dc_git::find(root).unwrap().repo;
        let git = Git::locate("").unwrap();
        let switch = |to: &str| {
            let mut talk = Talk {
                stopped: &|| false,
                said: &mut |_, _| {},
            };
            switch_without_changes(&git, &repo, false, &Switch::To(to.into()), &mut talk)
        };
        let read = |file| std::fs::read_to_string(root.join(file)).ok();
        assert!(switch("nowhere").is_err());
        assert_eq!(read("a").as_deref(), Some("2"));
        assert_eq!(read("new").as_deref(), Some("n"));
        assert!(git.stashes(&repo).unwrap().is_empty());
        switch("topic").unwrap();
        assert_eq!(read("a").as_deref(), Some("1"));
        assert_eq!(read("new"), None);
        assert_eq!(git.stashes(&repo).unwrap().len(), 1);
    }
}
