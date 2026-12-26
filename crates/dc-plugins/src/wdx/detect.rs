// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Detect strings: which files a content plugin is for (upstream
//! `TParserControl`, `doublecmd/src/udetectstr.pas`, and the plugin
//! documentation, "ContentGetDetectString"). Nothing here needs a plugin.

use std::{
    cell::OnceCell,
    cmp::Ordering,
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
};

use dc_core::mask::MaskList;

/// How much of a file `[n]` and `FIND` look at.
const HEAD: u64 = 8192;
/// How deep parentheses may be nested.
const MAX_DEPTH: usize = 64;

/// A detect string such as `EXT="WAV" & [0]="R" | FIND("ID3")`.
///
/// - `|` binds weakest, then `&`, then the comparisons; `!(…)` negates.
///   Keywords may be in any case.
/// - `EXT` is compared with a mask (`*`, `?`), ignoring case.
/// - `[n]` is the byte at `n`, counted from 0, and is compared with a number
///   or the first character of a string. Where the file has no such byte, or
///   cannot be read, no comparison is true, not even `!=`.
/// - `FIND` and `FINDI` search in the first 8192 bytes, `FINDI` ignoring the
///   case of ASCII letters.
/// - `MULTIMEDIA` is true and `FORCE` false.
///
/// Different from upstream: `[n]!=x`, `<` and `>` do what they say (upstream
/// tests for equality whatever the operator), keywords in quotes are text,
/// and a malformed string is an error.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DetectString {
    /// `None` fits every file.
    expr: Option<Expr>,
}

/// Why a detect string cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("detect string: {problem} at character {position}")]
pub struct DetectError {
    /// What is wrong.
    pub problem: &'static str,
    /// Where, counted from 1.
    pub position: usize,
}

/// What is known about a file without opening it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFacts {
    /// Where it is; only opened if the string asks for its contents.
    pub path: PathBuf,
    /// Without the dot; empty if there is none.
    pub extension: String,
    /// Its size in bytes.
    pub size: u64,
    /// Directories fit by their name like files, as upstream, but have the
    /// size 0 and no contents.
    pub is_dir: bool,
}

impl FileFacts {
    /// With the extension as upstream sees it: after the last dot, unless
    /// that is the first character
    /// (`TFile.SplitIntoNameAndExtension`, `doublecmd/src/ufile.pas`).
    pub fn new(path: &Path, size: u64, is_dir: bool) -> Self {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let extension = match name.rfind('.') {
            None | Some(0) => "",
            Some(dot) => &name[dot + 1..],
        };
        Self {
            path: path.to_owned(),
            extension: extension.to_owned(),
            size,
            is_dir,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Const(bool),
    Not(Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Extension { mask: Mask, negated: bool },
    Size(Op, i64),
    Byte { index: u64, op: Op, value: i64 },
    Find { text: Vec<u8>, ignore_case: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Equal,
    Unequal,
    Less,
    Greater,
}

impl Op {
    fn test(self, ordering: Ordering) -> bool {
        match self {
            Self::Equal => ordering.is_eq(),
            Self::Unequal => ordering.is_ne(),
            Self::Less => ordering.is_lt(),
            Self::Greater => ordering.is_gt(),
        }
    }
}

/// One mask for an extension. [`MaskList`] would read a list into some.
#[derive(Clone, Debug, PartialEq)]
enum Mask {
    /// No extension.
    Empty,
    One(MaskList),
    /// It has characters that extensions do not have.
    Never,
}

impl Mask {
    fn new(text: &str) -> Self {
        if text.is_empty() {
            Self::Empty
        } else if text.contains(['.', ';', ',', '|']) || text.trim() != text {
            Self::Never
        } else {
            Self::One(MaskList::new(text))
        }
    }

    fn matches(&self, extension: &str) -> bool {
        match self {
            Self::Empty => extension.is_empty(),
            Self::One(mask) => mask.matches(extension),
            Self::Never => false,
        }
    }
}

struct Parser<'a> {
    text: &'a str,
    pos: usize,
}

type Parsed<T> = Result<T, DetectError>;

impl<'a> Parser<'a> {
    fn fail<T>(&self, problem: &'static str) -> Parsed<T> {
        let before = self.text.get(..self.pos).unwrap_or(self.text);
        Err(DetectError {
            problem,
            position: before.chars().count() + 1,
        })
    }

    /// The next character after spaces, which is not taken.
    fn peek(&mut self) -> Option<char> {
        let rest = &self.text[self.pos..];
        let trimmed = rest.trim_start();
        self.pos += rest.len() - trimmed.len();
        trimmed.chars().next()
    }

    fn take(&mut self, wanted: char) -> bool {
        let found = self.peek() == Some(wanted);
        if found {
            self.pos += wanted.len_utf8();
        }
        found
    }

    fn expect(&mut self, wanted: char, problem: &'static str) -> Parsed<()> {
        if self.take(wanted) {
            Ok(())
        } else {
            self.fail(problem)
        }
    }

    /// The longest start of the rest made of such characters.
    fn run(&mut self, accept: impl Fn(char) -> bool) -> &'a str {
        self.peek();
        let rest = &self.text[self.pos..];
        let end = rest.find(|c| !accept(c)).unwrap_or(rest.len());
        self.pos += end;
        &rest[..end]
    }

    fn any(&mut self, depth: usize) -> Parsed<Expr> {
        let mut parts = vec![self.all(depth)?];
        while self.take('|') {
            parts.push(self.all(depth)?);
        }
        Ok(one_or(parts, Expr::Or))
    }

    fn all(&mut self, depth: usize) -> Parsed<Expr> {
        let mut parts = vec![self.term(depth)?];
        while self.take('&') {
            parts.push(self.term(depth)?);
        }
        Ok(one_or(parts, Expr::And))
    }

    fn term(&mut self, depth: usize) -> Parsed<Expr> {
        match self.peek() {
            Some('!') => {
                self.pos += 1;
                let start = self.pos;
                let inner = match self.peek() {
                    Some('(') => self.braces(depth)?,
                    _ => self.word()?,
                };
                // `!EXT="X"` could mean two things.
                if matches!(inner, Expr::Extension { .. } | Expr::Size(..)) {
                    self.pos = start;
                    return self.fail("parentheses missing after !");
                }
                Ok(Expr::Not(Box::new(inner)))
            }
            Some('(') => self.braces(depth),
            Some('[') => {
                self.pos += 1;
                let index = self.number()?;
                self.expect(']', "] missing")?;
                let op = self.op()?;
                let value = match self.peek() {
                    Some('"') => match self.quoted()?.bytes().next() {
                        Some(byte) => byte.into(),
                        None => return self.fail("a character missing"),
                    },
                    _ => self.number()?,
                };
                // Negative ones are not there.
                let index = u64::try_from(index).unwrap_or(u64::MAX);
                Ok(Expr::Byte { index, op, value })
            }
            _ => self.word(),
        }
    }

    fn braces(&mut self, depth: usize) -> Parsed<Expr> {
        if depth >= MAX_DEPTH {
            return self.fail("too many parentheses");
        }
        self.expect('(', "( missing")?;
        let inner = self.any(depth + 1)?;
        self.expect(')', ") missing")?;
        Ok(inner)
    }

    /// What starts with a keyword.
    fn word(&mut self) -> Parsed<Expr> {
        self.peek();
        let start = self.pos;
        let word = self.run(|c| c.is_ascii_alphanumeric());
        let ignore_case = match &*word.to_ascii_uppercase() {
            "MULTIMEDIA" => return Ok(Expr::Const(true)),
            "FORCE" => return Ok(Expr::Const(false)),
            "EXT" => {
                let negated = match self.op()? {
                    Op::Equal => false,
                    Op::Unequal => true,
                    _ => return self.fail("extensions can only be equal or not"),
                };
                let mask = Mask::new(self.quoted()?);
                return Ok(Expr::Extension { mask, negated });
            }
            "SIZE" => return Ok(Expr::Size(self.op()?, self.number()?)),
            "FIND" => false,
            "FINDI" => true,
            _ => {
                self.pos = start;
                return self.fail("a condition missing");
            }
        };
        self.expect('(', "( missing")?;
        let text = self.quoted()?.as_bytes().to_owned();
        self.expect(')', ") missing")?;
        Ok(Expr::Find { text, ignore_case })
    }

    fn op(&mut self) -> Parsed<Op> {
        let op = match self.peek() {
            Some('=') => Op::Equal,
            Some('<') => Op::Less,
            Some('>') => Op::Greater,
            Some('!') if self.text[self.pos..].starts_with("!=") => {
                self.pos += 1;
                Op::Unequal
            }
            _ => return self.fail("=, !=, < or > missing"),
        };
        self.pos += 1;
        Ok(op)
    }

    fn number(&mut self) -> Parsed<i64> {
        self.peek();
        let start = self.pos;
        match self.run(|c| c.is_ascii_digit() || c == '-').parse() {
            Ok(number) => Ok(number),
            Err(_) => {
                self.pos = start;
                self.fail("a number missing")
            }
        }
    }

    /// Text in quotes; there is no way to have a quote in it.
    fn quoted(&mut self) -> Parsed<&'a str> {
        self.expect('"', "\" missing")?;
        let rest = &self.text[self.pos..];
        match rest.split_once('"') {
            Some((text, _)) => {
                self.pos += text.len() + 1;
                Ok(text)
            }
            None => self.fail("no closing \""),
        }
    }
}

fn one_or(mut parts: Vec<Expr>, many: impl FnOnce(Vec<Expr>) -> Expr) -> Expr {
    match parts.pop() {
        Some(only) if parts.is_empty() => only,
        last => {
            parts.extend(last);
            many(parts)
        }
    }
}

/// The start of a file, read when it is first needed.
struct Head<'a> {
    facts: &'a FileFacts,
    data: OnceCell<Vec<u8>>,
}

impl Head<'_> {
    /// Empty if it cannot be read.
    fn get(&self) -> &[u8] {
        self.data.get_or_init(|| {
            if self.facts.is_dir {
                return Vec::new();
            }
            read_head(&self.facts.path).unwrap_or_default()
        })
    }
}

/// The first bytes of a regular file; nothing else is opened, as that could
/// wait forever or do something.
fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    if std::fs::metadata(path)?.is_file() {
        let mut options = File::options();
        options.read(true);
        // Should it have become a FIFO in the meantime.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            libc::O_NONBLOCK | libc::O_NOCTTY,
        );
        let file = options.open(path)?;
        if file.metadata()?.is_file() {
            file.take(HEAD).read_to_end(&mut data)?;
        }
    }
    Ok(data)
}

impl Expr {
    /// No deeper than [`MAX_DEPTH`] allows.
    fn matches(&self, head: &Head) -> bool {
        match self {
            Self::Const(value) => *value,
            Self::Not(inner) => !inner.matches(head),
            Self::And(parts) => parts.iter().all(|part| part.matches(head)),
            Self::Or(parts) => parts.iter().any(|part| part.matches(head)),
            Self::Extension { mask, negated } => mask.matches(&head.facts.extension) != *negated,
            Self::Size(op, size) => {
                let own = if head.facts.is_dir {
                    0
                } else {
                    head.facts.size
                };
                op.test(i128::from(own).cmp(&i128::from(*size)))
            }
            Self::Byte { index, op, value } => {
                // Not read for a byte that is never looked at.
                *index < HEAD
                    && head
                        .get()
                        .get(*index as usize)
                        .is_some_and(|byte| op.test(i64::from(*byte).cmp(value)))
            }
            Self::Find { text, ignore_case } => {
                !text.is_empty()
                    && head.get().windows(text.len()).any(|found| {
                        found == text || *ignore_case && found.eq_ignore_ascii_case(text)
                    })
            }
        }
    }

    fn reads_file(&self) -> bool {
        match self {
            Self::Not(inner) => inner.reads_file(),
            Self::And(parts) | Self::Or(parts) => parts.iter().any(Self::reads_file),
            Self::Byte { .. } | Self::Find { .. } => true,
            Self::Const(_) | Self::Extension { .. } | Self::Size(..) => false,
        }
    }
}

impl DetectString {
    /// Parses `text`; an empty one fits every file.
    pub fn parse(text: &str) -> Result<Self, DetectError> {
        let mut parser = Parser { text, pos: 0 };
        if parser.peek().is_none() {
            return Ok(Self::default());
        }
        let expr = parser.any(0)?;
        if parser.peek().is_some() {
            return parser.fail("&, | or the end missing");
        }
        Ok(Self { expr: Some(expr) })
    }

    /// Whether the plugin is for this file. May read the start of the file,
    /// once, if [`Self::reads_file`] says so.
    pub fn matches(&self, facts: &FileFacts) -> bool {
        let head = Head {
            facts,
            data: OnceCell::new(),
        };
        self.expr.as_ref().is_none_or(|expr| expr.matches(&head))
    }

    /// Whether [`Self::matches`] may have to read files, and so can block.
    pub fn reads_file(&self) -> bool {
        self.expr.as_ref().is_some_and(Expr::reads_file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `DETECT_STRING` of upstream's audioinfo plugin.
    const AUDIO: &str = r#"(EXT="MP3") | (EXT="MP2") | (EXT="MP1") | (EXT="OGG") | (EXT="WMA") | (EXT="WAV") | (EXT="VQF") | (EXT="AAC") | (EXT="APE") | (EXT="MPC") | (EXT="FLAC") | (EXT="CDA") | (EXT="TTA") | (EXT="AC3") | (EXT="DTS") | (EXT="WV") | (EXT="WVC") | (EXT="OFR") | (EXT="OFS") | (EXT="M4A") | (EXT="MP4") | (EXT="OPUS")"#;

    fn facts(name: &str, size: u64) -> FileFacts {
        FileFacts::new(Path::new(name), size, false)
    }

    /// For a file that does not exist.
    fn fits(text: &str, name: &str) -> bool {
        DetectString::parse(text)
            .unwrap_or_else(|e| panic!("{text}: {e}"))
            .matches(&facts(name, 100))
    }

    #[test]
    fn extensions() {
        assert!(fits(r#"EXT="MP3""#, "/x/Song.mp3"));
        assert!(fits(r#"ext = "mp3""#, "/x/Song.MP3"));
        assert!(!fits(r#"EXT="MP3""#, "mp3"));
        assert!(!fits(r#"EXT="MP3""#, ".mp3"));
        assert!(fits(r#"EXT!="MP3""#, "a.txt"));
        assert!(!fits(r#"EXT!="MP3""#, "a.mp3"));
        assert!(fits(r#"EXT="JP*""#, "a.jpeg") && !fits(r#"EXT="JP?""#, "a.jpeg"));
        assert!(fits(r#"EXT="GZ""#, "a.tar.gz"));
        assert!(fits(r#"EXT="Ü""#, "a.ü"));
        // No extension, and only that.
        assert!(fits(r#"EXT="""#, "Makefile") && !fits(r#"EXT="""#, "a.b"));
        assert!(fits(r#"EXT="*""#, "Makefile"));
        // No lists, and nothing that means everything.
        for mask in ["A;B", "A,B", "|B", "*.*", " ", " A"] {
            assert!(!fits(&format!("EXT=\"{mask}\""), "x.a"), "{mask}");
            assert!(!fits(&format!("EXT=\"{mask}\""), "x"), "{mask}");
        }
    }

    #[test]
    fn audioinfo() {
        assert_eq!(AUDIO.matches("EXT").count(), 22);
        let detect = DetectString::parse(AUDIO).unwrap();
        assert!(!detect.reads_file());
        for ext in ["mp3", "WVC", "flac", "dts", "Opus", "wv"] {
            assert!(detect.matches(&facts(&format!("a.{ext}"), 0)), "{ext}");
        }
        for ext in ["mp", "mp33", "txt", "ext", ""] {
            assert!(!detect.matches(&facts(&format!("a.{ext}"), 0)), "{ext}");
        }
    }

    #[test]
    fn precedence() {
        // & before |, whatever comes first; T and F stand for themselves.
        let check = |text: &str| {
            let text = text.replace('T', "MULTIMEDIA").replace('F', "FORCE");
            fits(&text, "x")
        };
        for (text, expected) in [
            ("T | T & F", true),
            ("F & T | T", true),
            ("(T | T) & F", false),
            ("F & (T | T)", false),
            ("!(F) & F", false),
            ("!(F & F)", true),
            ("!F & T", true),
            ("! ( T | F )", false),
            ("T & T & T & F", false),
            ("F | F | F | T", true),
        ] {
            assert_eq!(check(text), expected, "{text}");
        }
    }

    #[test]
    fn sizes() {
        for (text, expected) in [
            ("SIZE=100", true),
            ("SIZE!=100", false),
            ("SIZE<100", false),
            ("SIZE<101", true),
            ("size > 99", true),
            ("SIZE>9223372036854775807", false),
            ("SIZE>-1", true),
        ] {
            assert_eq!(fits(text, "x"), expected, "{text}");
        }
        let large = DetectString::parse("SIZE>9223372036854775807").unwrap();
        assert!(large.matches(&facts("x", u64::MAX)));
    }

    #[test]
    fn contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        let mut data = b"RIFF\x03\xffWAVEfmt".to_vec();
        data.resize(9000, b'.');
        data[8188..8196].copy_from_slice(b"lastnext");
        std::fs::write(&path, data).unwrap();
        let facts = FileFacts::new(&path, 9000, false);
        for (text, expected) in [
            (r#"EXT="WAV" & [0]="R" & [1]="I" & FIND("WAVEfmt")"#, true),
            (r#"[0]=82"#, true),
            (r#"[0]!="R""#, false),
            (r#"[0]!="X""#, true),
            (r#"[4]=3 & [5]=255"#, true),
            (r#"[4]<4 & [5]>254"#, true),
            (r#"[0]=338"#, false),
            (r#"FIND("wavefmt")"#, false),
            (r#"FINDI("wavefmt")"#, true),
            (r#"FIND("last")"#, true),
            // Not beyond the first 8192 bytes.
            (r#"FIND("next")"#, false),
            (r#"[8191]="t""#, true),
            (r#"[8192]="n""#, false),
            (r#"[8192]!="n""#, false),
            (r#"FIND("")"#, false),
            // Operators and keywords in quotes are text.
            (r#"FIND("MULTIMEDIA")"#, false),
            (r#"!(FIND("!=") | FIND(")&("))"#, true),
        ] {
            let detect = DetectString::parse(text).unwrap();
            assert!(detect.reads_file());
            assert_eq!(detect.matches(&facts), expected, "{text}");
        }
        // What cannot be read has no bytes at all.
        for text in ["[0]!=1", "[0]=0", r#"FIND("R")"#] {
            assert!(!fits(text, "/nonexistent/x"), "{text}");
        }
    }

    #[test]
    fn directories() {
        let dir = tempfile::tempdir().unwrap();
        let facts = FileFacts::new(&dir.path().join("x.mp3"), 4096, true);
        std::fs::create_dir(&facts.path).unwrap();
        for (text, expected) in [
            ("", true),
            (r#"EXT="MP3""#, true),
            ("SIZE=0", true),
            ("[0]!=0", false),
        ] {
            let detect = DetectString::parse(text).unwrap();
            assert_eq!(detect.matches(&facts), expected, "{text}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_regular_files_are_opened() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.unwrap().success());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        let detect = DetectString::parse("[0]=0 | [0]!=0").unwrap();
        // With nobody at the other end, opening it would wait forever.
        for path in [&fifo, &link, Path::new("/dev/zero")] {
            assert!(!detect.matches(&FileFacts::new(path, 0, false)));
        }
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let link = dir.path().join("link2");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(detect.matches(&FileFacts::new(&link, 1, false)));
    }

    #[test]
    fn empty_fits_everything() {
        assert!(fits("", "x") && fits("  \t", "x"));
        assert_eq!(DetectString::default(), DetectString::parse("").unwrap());
    }

    #[test]
    fn malformed() {
        for (text, position) in [
            ("EXT", 4),
            ("EXT=", 5),
            ("EXT=MP3", 5),
            (r#"EXT="MP3"#, 6),
            (r#"EXT<"A""#, 5),
            (r#"EXT="A" EXT="B""#, 9),
            (r#"EXT="A" |"#, 10),
            (r#"| EXT="A""#, 1),
            (r#"(EXT="A""#, 9),
            (r#"EXT="A")"#, 8),
            (r#"!EXT="A""#, 2),
            ("!", 2),
            ("!!(FORCE)", 2),
            ("SIZE=x", 6),
            ("SIZE=99999999999999999999", 6),
            ("SIZE 5", 6),
            ("[x]=1", 2),
            ("[1=1", 3),
            (r#"[1]="""#, 7),
            ("FIND(x)", 6),
            (r#"FIND "x""#, 6),
            (r#"EXT="ü" & WHAT"#, 11),
            ("()", 2),
            ("\0", 1),
            ("ä", 1),
        ] {
            let err = DetectString::parse(text).unwrap_err();
            assert_eq!(err.position, position, "{text}: {err}");
        }
    }

    #[test]
    fn deep_nesting() {
        let nested = |n: usize| format!("{}FORCE{}", "(".repeat(n), ")".repeat(n));
        assert!(DetectString::parse(&nested(MAX_DEPTH)).is_ok());
        assert!(DetectString::parse(&nested(MAX_DEPTH + 1)).is_err());
        assert!(DetectString::parse(&nested(1_000_000)).is_err());
        assert!(DetectString::parse(&"!(".repeat(1_000_000)).is_err());
        // Long is fine.
        let long = vec!["FORCE"; 100_000].join("|");
        assert!(!fits(&long, "x"));
    }
}
