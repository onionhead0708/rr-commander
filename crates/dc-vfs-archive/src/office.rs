// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The text in office files, for searching and for the preview (ADR-000133;
//! upstream `doublecmd/src/uofficexml.pas`). They are zips of XML; Excel's
//! are read with `calamine`, which knows its shared strings, dates and the
//! binary formats too.

use std::{
    fs::File,
    io::{self, BufReader, Read},
    path::Path,
};

use calamine::{Data, DataRef, Reader as _};
use quick_xml::{Reader, events::Event};

/// Word and PowerPoint: Office Open XML.
const OPEN_XML: &[&str] = &[
    "docx", "docm", "dotx", "dotm", "pptx", "pptm", "ppsx", "ppsm", "potx",
];
/// OpenDocument.
const OPEN_DOCUMENT: &[&str] = &["odt", "ott", "ods", "ots", "odp", "otp"];
/// Excel.
const EXCEL: &[&str] = &["xlsx", "xlsm", "xltx", "xltm", "xlsb", "xls"];

/// A part larger than this unpacked is not a document, but an attack.
const MAX_PART: u64 = 512 * 1024 * 1024;

/// Whether the name says it is a file [`text`] reads.
pub fn is_office(path: &Path) -> bool {
    kind(path).is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    OpenXml,
    OpenDocument,
    Excel,
}

fn kind(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    let is = |list: &[&str]| list.contains(&ext.as_str());
    // Word's and Excel's lock files.
    if path.file_name()?.as_encoded_bytes().starts_with(b"~$") {
        return None;
    }
    if is(OPEN_XML) {
        Some(Kind::OpenXml)
    } else if is(OPEN_DOCUMENT) {
        Some(Kind::OpenDocument)
    } else if is(EXCEL) {
        Some(Kind::Excel)
    } else {
        None
    }
}

/// The text gathered so far.
struct Out<'a> {
    text: String,
    /// No more than about this many bytes.
    limit: usize,
    stop: &'a dyn Fn() -> bool,
}

impl Out<'_> {
    fn full(&self) -> bool {
        self.text.len() >= self.limit || (self.stop)()
    }

    /// Ends a line; empty table cells at its end go.
    fn end_line(&mut self) {
        let end = self.text.trim_end_matches('\t').len();
        self.text.truncate(end);
        self.text.push('\n');
    }
}

fn bad(err: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err.to_string())
}

/// The text of the office file at `path`: a line per paragraph or table row,
/// cells with a tab between them. Ends early after about `limit` bytes, and
/// when `stop` says so. Blocking.
pub fn text(path: &Path, limit: usize, stop: &dyn Fn() -> bool) -> io::Result<String> {
    let mut out = Out {
        text: String::new(),
        limit,
        stop,
    };
    match kind(path) {
        Some(Kind::Excel) => excel(path, &mut out)?,
        Some(Kind::OpenXml) => open_xml(path, &mut out)?,
        Some(Kind::OpenDocument) => {
            let mut zip = open(path)?;
            part(&mut zip, "content.xml", &mut out)?;
            // Headers and footers.
            part(&mut zip, "styles.xml", &mut out)?;
        }
        None => return Err(io::ErrorKind::Unsupported.into()),
    }
    Ok(out.text)
}

type Zip = zip::ZipArchive<BufReader<File>>;

fn open(path: &Path) -> io::Result<Zip> {
    let zip = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(bad)?;
    Ok(zip)
}

/// Word: the document, then what is around it. PowerPoint: the slides in
/// order, each with its notes.
fn open_xml(path: &Path, out: &mut Out) -> io::Result<()> {
    let mut zip = open(path)?;
    let mut parts: Vec<((u8, u32, u8), String)> = zip
        .file_names()
        .filter_map(|name| {
            let name = name.ok()?;
            Some((place(&name)?, name.into_owned()))
        })
        .collect();
    parts.sort();
    for (_, name) in parts {
        part(&mut zip, &name, out)?;
    }
    Ok(())
}

/// Where the text of a part comes, `None` for parts without text.
fn place(name: &str) -> Option<(u8, u32, u8)> {
    let number = |prefix: &str| {
        let rest = name.strip_prefix(prefix)?.strip_suffix(".xml")?;
        rest.parse::<u32>().ok()
    };
    if name == "word/document.xml" {
        return Some((0, 0, 0));
    }
    if let Some(n) = number("ppt/slides/slide") {
        return Some((0, n, 0));
    }
    if let Some(n) = number("ppt/notesSlides/notesSlide") {
        return Some((0, n, 1));
    }
    let around = [
        "word/header",
        "word/footer",
        "word/footnotes",
        "word/endnotes",
        "word/comments",
    ];
    let at = around.iter().position(|prefix| {
        name.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(".xml"))
            .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit()))
    })?;
    Some((1, at as u32, 0))
}

/// Adds the text of one part, if it is there.
fn part(zip: &mut Zip, name: &str, out: &mut Out) -> io::Result<()> {
    let file = match zip.by_name(name) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Ok(()),
        Err(err) => return Err(bad(err)),
    };
    xml_text(BufReader::new(file.take(MAX_PART)), out)
}

fn xml_text(xml: impl io::BufRead, out: &mut Out) -> io::Result<()> {
    let mut reader = Reader::from_reader(xml);
    let mut buffer = Vec::new();
    // Elements whose text counts, that are open; and table cells.
    let (mut shown, mut cells) = (0usize, 0usize);
    let mut events = 0usize;
    loop {
        events += 1;
        if events.is_multiple_of(1024) && out.full() {
            return Ok(());
        }
        buffer.clear();
        let event = reader.read_event_into(&mut buffer).map_err(bad)?;
        match event {
            Event::Eof => return Ok(()),
            Event::Start(tag) => match tag.name().as_ref() {
                // Word, PowerPoint; OpenDocument.
                "w:t" | "a:t" | "text:p" | "text:h" => shown += 1,
                "w:tc" | "a:tc" | "table:table-cell" => cells += 1,
                "text:s" => out.text.push(' '),
                _ => {}
            },
            Event::Empty(tag) => match tag.name().as_ref() {
                "w:tab" | "text:tab" => out.text.push('\t'),
                "w:br" | "w:cr" | "a:br" | "text:line-break" => out.text.push('\n'),
                "w:noBreakHyphen" => out.text.push('-'),
                "text:s" => {
                    let count = tag
                        .try_get_attribute("text:c")
                        .ok()
                        .flatten()
                        .and_then(|a| a.value.parse().ok());
                    let count: usize = count.unwrap_or(1);
                    out.text.extend(std::iter::repeat_n(' ', count.min(1000)));
                }
                "table:table-cell" => out.text.push('\t'),
                _ => {}
            },
            Event::End(tag) => match tag.name().as_ref() {
                "w:t" | "a:t" => shown = shown.saturating_sub(1),
                name @ ("w:p" | "a:p" | "text:p" | "text:h") => {
                    if name.starts_with("text:") {
                        shown = shown.saturating_sub(1);
                    }
                    // Paragraphs in a cell stay in its row.
                    match cells {
                        0 => out.end_line(),
                        _ => out.text.push(' '),
                    }
                }
                "w:tc" | "a:tc" | "table:table-cell" => {
                    cells = cells.saturating_sub(1);
                    let end = out.text.trim_end_matches(' ').len();
                    out.text.truncate(end);
                    out.text.push('\t');
                }
                "w:tr" | "a:tr" | "table:table-row" if cells == 0 => out.end_line(),
                _ => {}
            },
            Event::Text(text) if shown > 0 => {
                out.text.push_str(&text.xml10_content());
            }
            Event::CData(text) if shown > 0 => {
                out.text.push_str(&text.xml10_content());
            }
            // `&amp;` and the like.
            Event::GeneralRef(name) if shown > 0 => {
                if let Some(c) = name.resolve_char_ref().map_err(bad)? {
                    out.text.push(c);
                } else {
                    let name: &str = &name;
                    if let Some(c) = quick_xml::escape::resolve_predefined_entity(name) {
                        out.text.push_str(c);
                    }
                }
            }
            _ => {}
        }
    }
}

fn excel(path: &Path, out: &mut Out) -> io::Result<()> {
    // The strings and styles are read whole.
    if let Ok(mut zip) = open(path) {
        for index in 0..zip.len() {
            if zip.by_index_raw(index).is_ok_and(|p| p.size() > MAX_PART) {
                return Err(bad("too large"));
            }
        }
    }
    let mut book = calamine::open_workbook_auto(path).map_err(bad)?;
    for name in book.sheet_names() {
        if out.full() {
            break;
        }
        out.text.push_str(&name);
        out.text.push('\n');
        let mut row = None;
        let mut column = 0;
        let mut count = 0usize;
        // One cell after the other: one alone in the last row of a sheet
        // would make a table of all rows before it huge.
        let mut add = |at: (u32, u32), value: &DataRef, out: &mut Out| {
            if *value == DataRef::Empty {
                return true;
            }
            if row != Some(at.0) {
                if row.replace(at.0).is_some() {
                    out.end_line();
                }
                column = 0;
            }
            // Columns apart, but not thousands of them.
            for _ in 0..at.1.saturating_sub(column).min(64) {
                out.text.push('\t');
            }
            column = at.1;
            cell_text(value, &mut out.text);
            count += 1;
            !(count.is_multiple_of(1024) && out.full())
        };
        match &mut book {
            // Sheets that are charts have no cells.
            calamine::Sheets::Xlsx(book) => {
                if let Ok(mut cells) = book.worksheet_cells_reader(&name) {
                    while let Some(cell) = cells.next_cell().map_err(bad)? {
                        if !add(cell.get_position(), cell.get_value(), out) {
                            break;
                        }
                    }
                }
            }
            calamine::Sheets::Xlsb(book) => {
                if let Ok(mut cells) = book.worksheet_cells_reader(&name) {
                    while let Some(cell) = cells.next_cell().map_err(bad)? {
                        if !add(cell.get_position(), cell.get_value(), out) {
                            break;
                        }
                    }
                }
            }
            // At most 65536 rows of 256.
            other => {
                if let Ok(range) = other.worksheet_range(&name) {
                    let (top, left) = range.start().unwrap_or_default();
                    for (r, c, value) in range.used_cells() {
                        let at = (top + r as u32, left + c as u32);
                        if !add(at, &borrowed(value), out) {
                            break;
                        }
                    }
                }
            }
        }
        out.end_line();
    }
    Ok(())
}

fn borrowed(value: &Data) -> DataRef<'_> {
    match value {
        Data::Int(n) => DataRef::Int(*n),
        Data::Float(n) => DataRef::Float(*n),
        Data::String(s) => DataRef::SharedString(s),
        Data::Bool(b) => DataRef::Bool(*b),
        Data::DateTime(at) => DataRef::DateTime(*at),
        Data::DateTimeIso(s) => DataRef::DateTimeIso(s.clone()),
        Data::DurationIso(s) => DataRef::DurationIso(s.clone()),
        Data::Error(err) => DataRef::Error(err.clone()),
        Data::Empty => DataRef::Empty,
    }
}

fn cell_text(value: &DataRef, text: &mut String) {
    use std::fmt::Write as _;
    // Writing to a string does not fail.
    let _ = match value {
        // As Excel shows it: 15 digits, not 0.30000000000000004.
        DataRef::Float(n) => {
            let shown: f64 = format!("{n:.14e}").parse().unwrap_or(*n);
            write!(text, "{shown}")
        }
        DataRef::Int(n) => write!(text, "{n}"),
        // A line break in a cell stays in its row.
        DataRef::String(s) => write!(text, "{}", s.replace(['\r', '\n'], " ")),
        DataRef::SharedString(s) => write!(text, "{}", s.replace(['\r', '\n'], " ")),
        DataRef::Bool(true) => write!(text, "TRUE"),
        DataRef::Bool(false) => write!(text, "FALSE"),
        DataRef::DateTime(at) if at.is_datetime() => {
            let (year, month, day, h, m, s, _) = at.to_ymd_hms_milli();
            let whole = at.as_f64();
            let time = |text: &mut String| write!(text, "{h:02}:{m:02}:{s:02}");
            if whole < 1.0 {
                time(text)
            } else {
                let _ = write!(text, "{year:04}-{month:02}-{day:02}");
                match whole.fract() == 0.0 {
                    true => Ok(()),
                    false => {
                        text.push(' ');
                        time(text)
                    }
                }
            }
        }
        DataRef::DateTime(at) => write!(text, "{at}"),
        DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => write!(text, "{s}"),
        DataRef::Error(err) => write!(text, "{err}"),
        DataRef::Empty => Ok(()),
    };
}

#[cfg(test)]
mod tests {
    use std::{io::Write as _, path::PathBuf};

    use super::*;

    fn zip_of(dir: &Path, name: &str, parts: &[(&str, &str)]) -> PathBuf {
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, xml) in parts {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(xml.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    fn read(path: &Path) -> String {
        text(path, 1 << 20, &|| false).unwrap()
    }

    #[test]
    fn names() {
        assert!(is_office(Path::new("/x/Plan.XLSX")));
        assert!(is_office(Path::new("a.odt")) && is_office(Path::new("a.pptx")));
        assert!(!is_office(Path::new("~$Plan.xlsx")));
        assert!(!is_office(Path::new("a.zip")) && !is_office(Path::new("xlsx")));
    }

    #[test]
    fn word() {
        let tmp = tempfile::tempdir().unwrap();
        let document = r#"<w:document><w:body>
            <w:p><w:r><w:t>Tom &amp; Jer</w:t></w:r><w:r><w:t xml:space="preserve">ry &#233; </w:t></w:r></w:p>
            <w:p><w:r><w:instrText>PAGE</w:instrText><w:t>a</w:t><w:tab/><w:t>b</w:t><w:br/><w:t>c</w:t></w:r></w:p>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>one</w:t></w:r></w:p></w:tc>
            <w:tc><w:p><w:r><w:t>two</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            </w:body></w:document>"#;
        let header = "<w:hdr><w:p><w:r><w:t>Top</w:t></w:r></w:p></w:hdr>";
        let path = zip_of(
            tmp.path(),
            "a.docx",
            &[
                ("word/header1.xml", header),
                ("word/document.xml", document),
                ("word/styles.xml", "<w:p><w:t>no</w:t></w:p>"),
            ],
        );
        assert_eq!(read(&path), "Tom & Jerry é \na\tb\nc\none\ttwo\nTop\n");
    }

    #[test]
    fn slides_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let slide = |text: &str| format!("<p:sld><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:sld>");
        let path = zip_of(
            tmp.path(),
            "a.pptx",
            &[
                ("ppt/slides/slide10.xml", &slide("ten")),
                ("ppt/slides/slide2.xml", &slide("two")),
                ("ppt/notesSlides/notesSlide2.xml", &slide("note")),
            ],
        );
        assert_eq!(read(&path), "two\nnote\nten\n");
    }

    #[test]
    fn open_document() {
        let tmp = tempfile::tempdir().unwrap();
        let content = r#"<office:text><text:h>Title</text:h>
            <text:p>a<text:s text:c="2"/>b <text:span>bold</text:span></text:p></office:text>
            <table:table><table:table-row><table:table-cell><text:p>x</text:p></table:table-cell>
            <table:table-cell/><table:table-cell><text:p>z</text:p></table:table-cell>
            <table:table-cell table:number-columns-repeated="999"/></table:table-row></table:table>"#;
        let path = zip_of(tmp.path(), "a.ods", &[("content.xml", content)]);
        assert_eq!(read(&path), "Title\na  b bold\nx\t\tz\n");
    }

    #[test]
    fn spreadsheet() {
        let tmp = tempfile::tempdir().unwrap();
        let path = zip_of(
            tmp.path(),
            "a.xlsx",
            &[
                (
                    "[Content_Types].xml",
                    r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
                ),
                (
                    "_rels/.rels",
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
                ),
                (
                    "xl/workbook.xml",
                    r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sites" sheetId="1" r:id="r1"/></sheets></workbook>"#,
                ),
                (
                    "xl/styles.xml",
                    r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="14"/></cellXfs></styleSheet>"#,
                ),
                (
                    "xl/sharedStrings.xml",
                    r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>Site01</t></si></sst>"#,
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1"><v>0.30000000000000004</v></c></row><row r="1048576"><c r="A1048576" s="1"><v>46379</v></c></row></sheetData></worksheet>"#,
                ),
            ],
        );
        assert_eq!(read(&path), "Sites\nSite01\t\t0.3\n2026-12-23\n");
    }

    #[test]
    fn broken_and_long_files() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.docx");
        std::fs::write(&path, "no zip").unwrap();
        assert!(text(&path, 100, &|| false).is_err());
        assert!(text(&tmp.path().join("no.xlsx"), 100, &|| false).is_err());
        let many = "<w:p><w:t>line</w:t></w:p>".repeat(10_000);
        let xml = format!("<w:document>{many}</w:document>");
        let path = zip_of(tmp.path(), "b.docx", &[("word/document.xml", &xml)]);
        assert!(text(&path, 1000, &|| false).unwrap().len() < 5000);
        assert!(text(&path, 1 << 20, &|| true).unwrap().len() < 5000);
        assert_eq!(text(&path, 1 << 20, &|| false).unwrap().len(), 50_000);
    }
}
