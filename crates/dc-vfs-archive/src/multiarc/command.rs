// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Command lines from the templates of an addon (upstream
//! `FormatArchiverCommand` and `ExtractErrorLevel`,
//! `doublecmd/src/filesources/multiarchive/umultiarchiveutil.pas`).
//!
//! | variable | what |
//! |---|---|
//! | `%P`, `%p` | the archiver program (always quoted) |
//! | `%A`, `%a` | the archive |
//! | `%L`, `%l` | a list file with the names, one per line |
//! | `%F` | one name: the command runs once per file |
//! | `%R` | the directory in the archive to pack into |
//! | `%W` | the password |
//! | `%V` | the volume size |
//! | `%S` | parameters the user typed |
//! | `%E<n>` | the highest exit code that still means success |
//! | `%O<A/U>` | (`List`) the encoding of the output |
//!
//! After a variable: `Q` quotes it if it has a blank, `q` always; `W` takes
//! the name only, `P` the path only; `F` (lists) only files; `A`, `U` the
//! encoding (both UTF-8 here). `{…}` around a variable is left out
//! when the variable is empty.
//!
//! Upstream builds one string and lets the process unit split it into
//! arguments (FPC `CommandToList`: blanks separate, `"…"` and `'…'` hold
//! blanks, one pair of quotes around a whole argument goes). The same rules
//! apply here, but only to the template's own text: what a variable stands
//! for is always part of one argument, whatever blanks, quotes or bytes
//! (not UTF-8) it holds.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::Path,
};

/// A name for a list file or `%F`, as the archiver spells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListName {
    /// The bytes.
    pub name: Vec<u8>,
    /// Whether it is a directory (`%LF` leaves those out).
    pub is_dir: bool,
}

/// What the variables stand for.
#[derive(Clone, Copy, Debug, Default)]
pub struct CommandVars<'a> {
    /// `%P`: the program.
    pub archiver: Option<&'a Path>,
    /// `%A`: the archive.
    pub archive: Option<&'a Path>,
    /// `%L`: the names; `None` leaves `%L` empty.
    pub files: Option<&'a [ListName]>,
    /// Where `%L` writes its list.
    pub list_file: Option<&'a Path>,
    /// `%F`.
    pub file_name: Option<&'a [u8]>,
    /// `%R`.
    pub target_dir: Option<&'a [u8]>,
    /// `%W`.
    pub password: Option<&'a str>,
    /// `%V`.
    pub volume_size: Option<&'a str>,
    /// `%S`.
    pub custom_params: Option<&'a str>,
}

#[cfg(unix)]
pub(crate) fn os_bytes(text: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    text.as_bytes().to_vec()
}

#[cfg(not(unix))]
pub(crate) fn os_bytes(text: &OsStr) -> Vec<u8> {
    text.to_string_lossy().into_owned().into_bytes()
}

#[cfg(unix)]
pub(crate) fn bytes_os(bytes: Vec<u8>) -> OsString {
    use std::os::unix::ffi::OsStringExt as _;
    OsString::from_vec(bytes)
}

#[cfg(not(unix))]
pub(crate) fn bytes_os(bytes: Vec<u8>) -> OsString {
    String::from_utf8_lossy(&bytes).into_owned().into()
}

/// Upstream `ExtractErrorLevel`: removes `%E<n>` and returns `n` (0 without
/// one).
pub fn extract_error_level(command: &str) -> (String, i32) {
    let Some(at) = command.find("%E") else {
        return (command.to_owned(), 0);
    };
    let digits = command[at + 2..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    let level = command[at + 2..at + 2 + digits].parse().unwrap_or(0);
    let mut out = command[..at].to_owned();
    out.push_str(&command[at + 2 + digits..]);
    (out, level)
}

/// Removes `%O` and the letter after it from a `List` command
/// (upstream `PrepareCommand`); output is read as bytes here anyway.
pub fn strip_output_encoding(command: &str) -> String {
    match command.find("%O") {
        Some(at) if at + 2 < command.len() => {
            let mut out = command[..at].to_owned();
            let next = command[at + 2..].chars().next().map_or(0, char::len_utf8);
            out.push_str(&command[at + 2 + next..]);
            out
        }
        _ => command.to_owned(),
    }
}

/// Whether the template has `%F`: the command runs once per name.
pub fn per_file(command: &str) -> bool {
    command.contains("%F")
}

/// Whether the template wants a list of names.
pub fn wants_list(command: &str) -> bool {
    command.contains("%L") || command.contains("%l") || per_file(command)
}

/// A piece of the command: template text, whose blanks and quotes count,
/// or what a variable stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seg {
    Text(Vec<u8>),
    Value(Vec<u8>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Funct {
    None,
    Archiver,
    Archive,
    FileList,
    FileName,
    TargetDir,
    VolumeSize,
    Password,
    CustomParams,
}

#[derive(Clone, Copy, Debug, Default)]
struct Modifiers {
    only_files: bool,
    quote_with_spaces: bool,
    quote_any: bool,
    name_only: bool,
    path_only: bool,
    /// `A`: the list file is in the system's code page.
    ansi: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pos {
    None,
    Percent,
    Function,
    Complete,
}

/// Pascal `ExtractFileName`.
fn file_name_part(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|b| *b == b'/') {
        Some(at) => &name[at + 1..],
        None => name,
    }
}

/// Pascal `ExtractFilePath`: with the trailing `/`.
fn file_path_part(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|b| *b == b'/') {
        Some(at) => &name[..=at],
        None => &[],
    }
}

/// Upstream `BuildName`.
fn build_name(name: &[u8], m: Modifiers) -> Vec<Seg> {
    let mut name = name;
    if m.name_only {
        name = file_name_part(name);
    }
    if m.path_only {
        name = file_path_part(name);
    }
    let mut out = vec![Seg::Value(name.to_vec())];
    let quote = (m.quote_with_spaces && name.contains(&b' ')) || m.quote_any;
    if quote {
        out.insert(0, Seg::Text(b"\"".to_vec()));
        out.push(Seg::Text(b"\"".to_vec()));
    }
    if m.quote_with_spaces && m.quote_any && name.contains(&b' ') {
        // Both: upstream quotes twice.
        out.insert(0, Seg::Text(b"\"".to_vec()));
        out.push(Seg::Text(b"\"".to_vec()));
    }
    out
}

/// The same for a line of a list file: quotes are part of the line.
fn list_line(name: &[u8], m: Modifiers) -> Vec<u8> {
    build_name(name, m)
        .into_iter()
        .flat_map(|seg| match seg {
            Seg::Text(b) | Seg::Value(b) => b,
        })
        .collect()
}

fn is_empty(segs: &[Seg]) -> bool {
    segs.iter().all(|seg| match seg {
        Seg::Text(b) | Seg::Value(b) => b.is_empty(),
    })
}

/// The command line `template` stands for, as arguments; the first is the
/// program. Writes the list file if the template has `%L`.
pub fn format_command(template: &str, vars: &CommandVars<'_>) -> io::Result<Vec<OsString>> {
    let segs = format_segments(template, vars)?;
    Ok(split_segments(&segs).into_iter().map(bytes_os).collect())
}

/// The state of [`format_segments`] (upstream `TState`); positions are
/// 1-based, as upstream.
struct Formatter<'c, 'v> {
    cmd: &'c [u8],
    vars: &'c CommandVars<'v>,
    index: usize,
    parse_start: usize,
    out: Vec<Seg>,
    pos: Pos,
    funct: Funct,
    funct_start: usize,
    bracket_start: usize,
    mods: Modifiers,
    close_bracket: bool,
    error: Option<io::Error>,
}

impl Formatter<'_, '_> {
    fn text(&self, from: usize, to_exclusive: usize) -> Seg {
        Seg::Text(self.cmd[from - 1..to_exclusive - 1].to_vec())
    }

    /// Upstream `AddParsedText`: the template up to `limit`.
    fn add_parsed(&mut self, limit: usize) {
        if limit > self.parse_start {
            let text = self.text(self.parse_start, limit);
            self.out.push(text);
        }
        self.parse_start = self.index;
    }

    /// Upstream `BuildOutput`.
    fn build(&mut self) -> Vec<Seg> {
        let vars = self.vars;
        let mods = self.mods;
        let path = |p: Option<&Path>| p.map(|p| os_bytes(p.as_os_str())).unwrap_or_default();
        match self.funct {
            Funct::Archiver => vec![
                Seg::Text(b"\"".to_vec()),
                Seg::Value(path(vars.archiver)),
                Seg::Text(b"\"".to_vec()),
            ],
            Funct::Archive => build_name(&path(vars.archive), mods),
            Funct::FileList => {
                let (Some(files), Some(list)) = (vars.files, vars.list_file) else {
                    return Vec::new();
                };
                let mut body = Vec::new();
                for file in files {
                    if file.is_dir && mods.only_files {
                        continue;
                    }
                    body.extend(list_line(&file.name, mods));
                    body.push(b'\n');
                }
                #[cfg(windows)]
                if mods.ansi {
                    let text = String::from_utf8_lossy(&body);
                    body = dc_core::windows::CodePage::Ansi.bytes(&text);
                }
                match fs::write(list, body) {
                    Ok(()) => vec![Seg::Value(os_bytes(list.as_os_str()))],
                    Err(err) => {
                        self.error = Some(err);
                        Vec::new()
                    }
                }
            }
            Funct::FileName => build_name(vars.file_name.unwrap_or_default(), mods),
            Funct::TargetDir => build_name(vars.target_dir.unwrap_or_default(), mods),
            Funct::VolumeSize => vec![Seg::Value(vars.volume_size.unwrap_or_default().into())],
            Funct::Password => vec![Seg::Value(vars.password.unwrap_or_default().into())],
            Funct::CustomParams => {
                vec![Seg::Value(vars.custom_params.unwrap_or_default().into())]
            }
            Funct::None => Vec::new(),
        }
    }

    /// Upstream `DoFunction`: the variable, and the text of its `{…}` if it
    /// is not empty.
    fn do_function(&mut self) {
        let output = self.build();
        if is_empty(&output) && self.bracket_start != 0 {
            self.add_parsed(self.bracket_start);
        } else {
            if self.bracket_start != 0 {
                self.add_parsed(self.bracket_start);
                // The text between `{` and the variable.
                if self.funct_start > self.bracket_start + 1 {
                    let text = self.text(self.bracket_start + 1, self.funct_start);
                    self.out.push(text);
                }
            } else {
                self.add_parsed(self.funct_start);
            }
            self.out.extend(output);
        }
        // ResetState
        self.pos = Pos::None;
        self.funct = Funct::None;
        self.funct_start = 0;
        self.mods = Modifiers::default();
        if self.close_bracket {
            self.close_bracket = false;
            self.bracket_start = 0;
        }
    }

    fn step(&mut self, c: u8) {
        match self.pos {
            Pos::None => match c {
                b'%' => {
                    self.pos = Pos::Percent;
                    self.funct_start = self.index;
                }
                b'{' => self.bracket_start = self.index,
                _ => {}
            },
            Pos::Percent => {
                self.funct = match c {
                    b'P' | b'p' => Funct::Archiver,
                    b'A' | b'a' => Funct::Archive,
                    b'L' | b'l' => Funct::FileList,
                    b'F' => Funct::FileName,
                    b'R' => Funct::TargetDir,
                    b'V' => Funct::VolumeSize,
                    b'W' => Funct::Password,
                    b'S' => Funct::CustomParams,
                    _ => Funct::None,
                };
                self.pos = Pos::Function;
            }
            Pos::Function => match c {
                b'F' => self.mods.only_files = true,
                b'Q' => self.mods.quote_with_spaces = true,
                b'q' => self.mods.quote_any = true,
                b'W' => self.mods.name_only = true,
                b'P' => self.mods.path_only = true,
                // Encodings: names are bytes here, on Windows in UTF-8.
                b'A' => self.mods.ansi = true,
                b'U' => {}
                b'}' => self.close_bracket = true,
                _ => self.pos = Pos::Complete,
            },
            Pos::Complete => unreachable!("handled by the caller"),
        }
    }
}

/// Upstream `FormatArchiverCommand`: the state machine, ported with its
/// rules for `{…}`.
fn format_segments(template: &str, vars: &CommandVars<'_>) -> io::Result<Vec<Seg>> {
    let mut f = Formatter {
        cmd: template.as_bytes(),
        vars,
        index: 1,
        parse_start: 1,
        out: Vec::new(),
        pos: Pos::None,
        funct: Funct::None,
        funct_start: 0,
        bracket_start: 0,
        mods: Modifiers::default(),
        close_bracket: false,
        error: None,
    };
    while f.index <= f.cmd.len() {
        f.step(f.cmd[f.index - 1]);
        if f.pos != Pos::Complete {
            f.index += 1;
        } else {
            // The current character is looked at again.
            f.do_function();
        }
    }
    if f.pos == Pos::Function {
        f.do_function();
    } else {
        f.add_parsed(f.index);
    }
    match f.error {
        Some(err) => Err(err),
        None => Ok(f.out),
    }
}

/// FPC `CommandToList`: blanks (space, tab, CR, LF) separate arguments
/// unless inside `"…"` or `'…'`; an argument that starts and ends with the
/// same quote loses those two. Quotes inside an argument stay.
pub fn split_command_line(line: &str) -> Vec<String> {
    split_segments(&[Seg::Text(line.as_bytes().to_vec())])
        .into_iter()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect()
}

/// [`split_command_line`] where only template text has blanks and quotes.
fn split_segments(segs: &[Seg]) -> Vec<Vec<u8>> {
    // Every byte with whether it is template text.
    let bytes: Vec<(u8, bool)> = segs
        .iter()
        .flat_map(|seg| match seg {
            Seg::Text(b) => b.iter().map(|b| (*b, true)).collect::<Vec<_>>(),
            Seg::Value(b) => b.iter().map(|b| (*b, false)).collect(),
        })
        .collect();
    let blank = |(b, text): (u8, bool)| text && matches!(b, b' ' | b'\t' | b'\n' | b'\r');
    let quote = |(b, text): (u8, bool)| text && matches!(b, b'"' | b'\'');
    let mut words = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && blank(bytes[i]) {
            i += 1;
        }
        if i == bytes.len() {
            break;
        }
        let start = i;
        let mut in_literal = false;
        let mut last = 0u8;
        while i < bytes.len() && (!blank(bytes[i]) || in_literal) {
            if quote(bytes[i]) {
                if in_literal {
                    in_literal = bytes[i].0 != last;
                } else {
                    in_literal = true;
                    last = bytes[i].0;
                }
            }
            i += 1;
        }
        let mut word = &bytes[start..i];
        if let (Some(first), Some(end)) = (word.first(), word.last())
            && quote(*first)
            && quote(*end)
            && first.0 == end.0
        {
            word = if word.len() == 1 {
                &[]
            } else {
                &word[1..word.len() - 1]
            };
        }
        words.push(word.iter().map(|(b, _)| *b).collect());
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    fn vars<'a>(archiver: &'a Path, archive: &'a Path) -> CommandVars<'a> {
        CommandVars {
            archiver: Some(archiver),
            archive: Some(archive),
            ..CommandVars::default()
        }
    }

    #[test]
    fn splitting_as_fpc() {
        assert_eq!(split_command_line("  a  b\tc\n"), ["a", "b", "c"]);
        assert_eq!(split_command_line("\"a b\" 'c d'"), ["a b", "c d"]);
        assert_eq!(split_command_line("-p\"x y\" z"), ["-p\"x y\"", "z"]);
        assert_eq!(split_command_line("\"a\"b\"c\""), ["a\"b\"c"]);
        assert_eq!(split_command_line("'it\"s' \"\""), ["it\"s", ""]);
        assert_eq!(split_command_line("\"unclosed rest"), ["\"unclosed rest"]);
        assert!(split_command_line("   ").is_empty());
    }

    #[test]
    fn error_level_and_encoding() {
        assert_eq!(extract_error_level("%P x %E2 %AQ"), ("%P x  %AQ".into(), 2));
        assert_eq!(extract_error_level("%P x %E"), ("%P x ".into(), 0));
        assert_eq!(extract_error_level("%P x"), ("%P x".into(), 0));
        assert_eq!(strip_output_encoding("%P l %OA %AQ"), "%P l  %AQ");
        assert_eq!(strip_output_encoding("%P l %AQ"), "%P l %AQ");
    }

    #[test]
    fn variables_and_optional_parts() {
        let archiver = PathBuf::from("/usr/bin/7z");
        let archive = PathBuf::from("/tmp/my archive.7z");
        let v = vars(&archiver, &archive);
        let args =
            |template: &str, v: &CommandVars<'_>| strings(format_command(template, v).unwrap());
        assert_eq!(
            args("%P -r0 l {-p%W} %AQ", &v),
            ["/usr/bin/7z", "-r0", "l", "/tmp/my archive.7z"]
        );
        let with = CommandVars {
            password: Some("se cret"),
            volume_size: Some("10m"),
            custom_params: Some("-mx9"),
            ..v
        };
        assert_eq!(
            args("%P a {-p%W} {-v%V} {%S} %aQ", &with),
            [
                "/usr/bin/7z",
                "a",
                "-pse cret",
                "-v10m",
                "-mx9",
                "/tmp/my archive.7z"
            ]
        );
        // Without Q a blank in the name does not split it either.
        assert_eq!(
            args("%P x %A", &v),
            ["/usr/bin/7z", "x", "/tmp/my archive.7z"]
        );
        // `q` and the parts of names.
        let name = CommandVars {
            file_name: Some(b"dir/sub/file name.txt"),
            target_dir: Some(b"in/arc"),
            ..v
        };
        assert_eq!(
            args("%P %Fq %FW %FPQ {-ap%RQ} {-x%W}", &name),
            [
                "/usr/bin/7z",
                "dir/sub/file name.txt",
                "file name.txt",
                "dir/sub/",
                "-apin/arc"
            ]
        );
        // A variable glued to text in quotes stays as upstream gives it.
        assert_eq!(args("%P \"-o%RQ\"", &name), ["/usr/bin/7z", "-oin/arc"]);
        // `%%` and unknown letters vanish; a lone `%` at the end stays.
        assert_eq!(args("%P a%%b %X c %", &v), ["/usr/bin/7z", "ab", "c", "%"]);
        assert_eq!(args("{%S}", &v), Vec::<String>::new());
        assert_eq!(args("x{%S}y", &v), ["xy"]);
    }

    #[test]
    fn names_that_are_not_utf8_stay() {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let archiver = PathBuf::from("/bin/arc");
            let archive = PathBuf::from(OsStr::from_bytes(b"/tmp/\xff \"q\".x"));
            let v = vars(&archiver, &archive);
            let args = format_command("%P %AQ", &v).unwrap();
            assert_eq!(args[1].as_bytes(), b"/tmp/\xff \"q\".x");
        }
    }

    #[test]
    fn list_files() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("list");
        let archiver = PathBuf::from("/bin/arc");
        let archive = PathBuf::from("/a.7z");
        let files = [
            ListName {
                name: b"dir".to_vec(),
                is_dir: true,
            },
            ListName {
                name: b"dir/a b.txt".to_vec(),
                is_dir: false,
            },
            ListName {
                name: b"c\xff".to_vec(),
                is_dir: false,
            },
        ];
        let v = CommandVars {
            files: Some(&files),
            list_file: Some(&list),
            ..vars(&archiver, &archive)
        };
        let args = format_command("%P x %AQ @%LQU", &v).unwrap();
        assert_eq!(args[3], OsString::from(format!("@{}", list.display())));
        assert_eq!(fs::read(&list).unwrap(), b"dir\n\"dir/a b.txt\"\nc\xff\n");
        format_command("%P x !%LF", &v).unwrap();
        assert_eq!(fs::read(&list).unwrap(), b"dir/a b.txt\nc\xff\n");
        // No names: the optional part goes, the list is not written.
        fs::remove_file(&list).unwrap();
        let none = CommandVars { files: None, ..v };
        let args = strings(format_command("%P t {@%L}", &none).unwrap());
        assert_eq!(args, ["/bin/arc", "t"]);
        assert!(!list.exists());
        // A list that cannot be written is an error.
        let bad = CommandVars {
            list_file: Some(Path::new("/nonexistent/dir/list")),
            ..v
        };
        assert!(format_command("%P x @%L", &bad).is_err());
    }

    #[test]
    fn every_shipped_command_builds() {
        let list = super::super::ini::MultiArcList::defaults();
        let dir = tempfile::tempdir().unwrap();
        let list_file = dir.path().join("l");
        let files = [ListName {
            name: b"x".to_vec(),
            is_dir: false,
        }];
        let archiver = PathBuf::from("/bin/arc");
        let archive = PathBuf::from("/a b.arc");
        let v = CommandVars {
            files: Some(&files),
            list_file: Some(&list_file),
            file_name: Some(b"x"),
            ..vars(&archiver, &archive)
        };
        for addon in &list.addons {
            for template in [
                &addon.list,
                &addon.extract,
                &addon.test,
                &addon.delete,
                &addon.add,
            ] {
                if template.is_empty() {
                    continue;
                }
                let (template, _) = extract_error_level(&strip_output_encoding(template));
                let args = strings(format_command(&template, &v).unwrap());
                assert_eq!(args[0], "/bin/arc", "{template}");
                assert!(
                    args.contains(&"/a b.arc".to_owned()),
                    "{template}: {args:?}"
                );
                assert!(
                    !args.iter().any(|a| a.contains('%') || a.contains('{')),
                    "{args:?}"
                );
            }
        }
    }
}
