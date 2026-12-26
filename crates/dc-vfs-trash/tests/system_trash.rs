// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The real freedesktop trash, kept inside a temp dir by pointing
//! `XDG_DATA_HOME` there. One test per binary, so setting the variable
//! races with nothing.

//!
//! On Windows it is the real Recycle Bin: only files of the test's own folder
//! go in, and they are taken out again.

#![cfg(any(
    windows,
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]

use std::{fs, sync::Mutex};

use dc_core::{
    ask::{Answer, Choice, Question, QuestionKind},
    control::Control,
    operation::{OpContext, Operation},
};
use dc_vfs_trash::{
    TrashOperation, TrashOptions,
    trashed::{self, PurgeOperation, RestoreOperation},
};

fn ctx(answers: Vec<Choice>) -> (OpContext, std::sync::Arc<Mutex<Vec<QuestionKind>>>) {
    let log = std::sync::Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    let answers = Mutex::new(answers.into_iter());
    let asker = Box::new(move |q: &Question| {
        seen.lock().unwrap().push(q.kind.clone());
        Answer::from(answers.lock().unwrap().next().expect("unexpected question"))
    });
    (OpContext::new(Control::new(), asker, None), log)
}

#[test]
fn trash_list_restore_and_purge() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let work = tmp.path().join("work");
    // The Recycle Bin tells the long name of a folder like `RUNNER~1`.
    let folder = tmp.path().file_name().unwrap().to_owned();
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(work.join("folder")).unwrap();
    fs::write(work.join("folder/inner"), b"in").unwrap();
    fs::write(work.join("dc-trash-test-file"), b"hello").unwrap();
    // SAFETY: the only test in this binary; no other thread reads the
    // environment yet.
    unsafe { std::env::set_var("XDG_DATA_HOME", &data) };

    let (mut c, asked) = ctx(vec![]);
    let outcome = TrashOperation::new(
        vec![work.join("dc-trash-test-file"), work.join("folder")],
        TrashOptions::default(),
    )
    .run(&mut c)
    .unwrap();
    assert!(outcome.complete, "{:?}", asked.lock().unwrap());
    assert!(!work.join("dc-trash-test-file").exists());
    #[cfg(unix)]
    assert!(data.join("Trash/files/dc-trash-test-file").exists());

    let ours = |items: Vec<trashed::TrashedItem>| -> Vec<trashed::TrashedItem> {
        items
            .into_iter()
            .filter(|t| t.original_path().iter().any(|part| part == folder))
            .collect()
    };
    let items = ours(trashed::list().unwrap());
    assert_eq!(items.len(), 2);
    let file = items
        .iter()
        .find(|t| t.entry.name == "dc-trash-test-file")
        .unwrap();
    assert_eq!(file.entry.size, 5);
    assert!(file.deleted().is_some());
    let folder = items.iter().find(|t| t.entry.name == "folder").unwrap();
    assert!(folder.entry.is_dir_like());

    // Restoring onto a taken name asks; Skip leaves it in the trash.
    fs::write(work.join("dc-trash-test-file"), b"new").unwrap();
    let (mut c, asked) = ctx(vec![Choice::Skip]);
    let outcome = RestoreOperation::new(vec![file.item.clone()])
        .run(&mut c)
        .unwrap();
    assert!(!outcome.complete);
    assert!(matches!(
        asked.lock().unwrap()[..],
        [QuestionKind::Error {
            action: "restore",
            ..
        }]
    ));
    assert_eq!(fs::read(work.join("dc-trash-test-file")).unwrap(), b"new");

    // The folder comes back with its contents.
    let (mut c, _) = ctx(vec![]);
    assert!(
        RestoreOperation::new(vec![folder.item.clone()])
            .run(&mut c)
            .unwrap()
            .complete
    );
    assert_eq!(fs::read(work.join("folder/inner")).unwrap(), b"in");

    // Purge what is left.
    let (mut c, _) = ctx(vec![]);
    let left: Vec<_> = ours(trashed::list().unwrap())
        .into_iter()
        .map(|t| t.item)
        .collect();
    assert_eq!(left.len(), 1);
    assert!(PurgeOperation::new(left).run(&mut c).unwrap().complete);
    assert!(ours(trashed::list().unwrap()).is_empty());
    assert!(!data.join("Trash/files/dc-trash-test-file").exists());
}
