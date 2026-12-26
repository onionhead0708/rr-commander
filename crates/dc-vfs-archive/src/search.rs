// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Find Files inside archives (upstream `TFindThread.FindInArchive`,
//! `doublecmd/src/ufindthread.pas`, which goes through WCX plugins).
//! Archives are recognised by name, as upstream does by the plugins'
//! extensions.

use std::{io, path::Path};

use dc_core::Control;
use dc_vfs_local::search::{ArchiveReader, DocumentReader, EntryVisitor};

use crate::{format::Format, read};

/// The archives this crate reads, for [`dc_vfs_local::search::Searcher`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ArchiveSearch;

impl ArchiveReader for ArchiveSearch {
    fn is_archive(&self, path: &Path) -> bool {
        path.file_name().and_then(Format::from_name).is_some()
    }

    fn for_each(
        &self,
        archive: &Path,
        with_data: bool,
        f: &mut EntryVisitor<'_>,
    ) -> io::Result<()> {
        let Some(format) = archive.file_name().and_then(Format::from_name) else {
            return Ok(());
        };
        read::for_each(archive, format, !with_data, &mut |item, data| {
            f(&item.path, &item.entry, data)
        })
    }
}

/// More text than this is not looked at in one document.
const MAX_TEXT: usize = 256 * 1024 * 1024;

/// The text in office files, for [`dc_vfs_local::search::Searcher`]
/// (ADR-000133; upstream's option "Office XML").
#[derive(Clone, Copy, Debug, Default)]
pub struct OfficeSearch;

impl DocumentReader for OfficeSearch {
    fn is_document(&self, path: &Path) -> bool {
        crate::office::is_office(path)
    }

    fn text(&self, path: &Path, control: &Control) -> io::Result<String> {
        crate::office::text(path, MAX_TEXT, &|| control.is_cancelled())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Write as _, sync::Arc};

    use dc_vfs_local::search::{SearchEvent, SearchQuery, Searcher, TextQuery};

    use super::*;

    #[test]
    fn office_files_are_found_by_what_is_written_in_them() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut zip = zip::ZipWriter::new(fs::File::create(root.join("a.docx")).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("word/document.xml", options).unwrap();
        // Split, as Word does.
        zip.write_all(b"<w:p><w:r><w:t>Site</w:t></w:r><w:r><w:t>01 &amp; more</w:t></w:r></w:p>")
            .unwrap();
        zip.finish().unwrap();
        fs::write(root.join("b.txt"), "site01 & more").unwrap();
        fs::write(root.join("broken.docx"), "Site01 & more").unwrap();
        let find = |change: &dyn Fn(&mut SearchQuery)| {
            let mut query = SearchQuery {
                start: root.to_owned(),
                archives: true,
                text: Some(TextQuery {
                    text: "SITE01 & MORE".into(),
                    ..TextQuery::default()
                }),
                ..SearchQuery::default()
            };
            change(&mut query);
            let searcher = Searcher::new(query)
                .unwrap()
                .with_archives(Arc::new(ArchiveSearch))
                .with_documents(Arc::new(OfficeSearch));
            let mut found = Vec::new();
            let stats = searcher
                .run(&Control::new(), &mut |event| {
                    if let SearchEvent::Found { path, inner, .. } = event {
                        let name = path.file_name().unwrap().to_string_lossy();
                        found.push(format!("{name}{}", inner.unwrap_or_default()));
                    }
                })
                .unwrap();
            (found, stats.errors, stats.replaced)
        };
        let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(find(&|_| {}), (names(&["a.docx", "b.txt"]), 1, 0));
        let text = |change: fn(&mut TextQuery)| {
            move |query: &mut SearchQuery| change(query.text.as_mut().unwrap())
        };
        // The encoding is one of text files.
        let (found, ..) = find(&text(|t| t.encodings = vec!["utf-16le".into()]));
        assert_eq!(found, names(&["a.docx"]));
        let (found, ..) = find(&text(|t| t.not_containing = true));
        assert!(found.is_empty());
        // Nothing is replaced in them.
        let before = fs::read(root.join("a.docx")).unwrap();
        let (found, _, replaced) = find(&|query| {
            query.archives = false;
            text(|t| t.replace = Some("x".into()))(query)
        });
        assert_eq!((found, replaced), (names(&["a.docx", "b.txt"]), 1));
        assert_eq!(fs::read(root.join("a.docx")).unwrap(), before);
        assert_eq!(fs::read(root.join("b.txt")).unwrap(), b"x");
    }

    #[test]
    fn zip_and_tar_entries_are_found_by_name_and_text() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut zip = zip::ZipWriter::new(fs::File::create(root.join("a.zip")).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.add_directory("docs/", options).unwrap();
        zip.start_file("docs/note.txt", options).unwrap();
        zip.write_all(b"needle here").unwrap();
        zip.start_file("other.txt", options).unwrap();
        zip.write_all(b"nothing").unwrap();
        zip.finish().unwrap();
        let mut tar = tar::Builder::new(fs::File::create(root.join("b.tar")).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_size(6);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "deep/x.txt", &b"needle"[..])
            .unwrap();
        tar.finish().unwrap();
        drop(tar);

        let run = |text: Option<TextQuery>| {
            let searcher = Searcher::new(SearchQuery {
                start: root.to_owned(),
                masks: "*.txt".into(),
                archives: true,
                text,
                ..SearchQuery::default()
            })
            .unwrap()
            .with_archives(Arc::new(ArchiveSearch));
            let mut found = Vec::new();
            searcher
                .run(&Control::new(), &mut |event| {
                    if let SearchEvent::Found {
                        path,
                        inner: Some(inner),
                        ..
                    } = event
                    {
                        let archive = path.file_name().unwrap().to_string_lossy().into_owned();
                        found.push(format!("{archive}:{inner}"));
                    }
                })
                .unwrap();
            found
        };
        assert_eq!(
            run(None),
            ["a.zip:docs/note.txt", "a.zip:other.txt", "b.tar:deep/x.txt"]
        );
        let needle = TextQuery {
            text: "NEEDLE".into(),
            ..TextQuery::default()
        };
        assert_eq!(
            run(Some(needle)),
            ["a.zip:docs/note.txt", "b.tar:deep/x.txt"]
        );
    }
}
