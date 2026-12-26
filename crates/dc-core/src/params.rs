// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Percent variables in command lines (`%p`, `%D`, `%L`, …): upstream
//! `ReplaceVarParams` and `PrepareParameter`
//! (`doublecmd/src/ushellexecute.pas:74-990`), used by toolbar programs and
//! later by file associations and user commands.
//!
//! The parser is upstream's state machine. What needs the user or the disk
//! (`%[prompt]`, `%[message]`, `%<command>`, list files) goes through
//! [`Interact`], so this module does no I/O and needs no UI.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

/// A file the variables can name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamFile {
    /// Its full path.
    pub path: PathBuf,
    /// Whether it is a directory (list files then follow `%/`).
    pub is_dir: bool,
}

impl ParamFile {
    /// A file at `path`.
    pub fn new(path: impl Into<PathBuf>, is_dir: bool) -> Self {
        Self {
            path: path.into(),
            is_dir,
        }
    }

    fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Upstream `TFile.Path`: the directory with a trailing separator.
    fn dir(&self) -> String {
        let parent = self
            .path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        with_trailing(&parent)
    }

    fn full(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    /// Name without and with extension the way upstream splits them: the
    /// last dot, a leading dot is not an extension; the extension has no dot.
    fn split(&self) -> (String, String) {
        let name = self.name();
        match name.rfind('.') {
            Some(dot) if dot > 0 => (name[..dot].to_owned(), name[dot + 1..].to_owned()),
            _ => (name, String::new()),
        }
    }
}

/// One file panel as the variables see it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelParams {
    /// Its current directory (upstream `CurrentRealPath`).
    pub dir: PathBuf,
    /// Its address for remote file sources (`%A`), empty for local ones.
    pub address: String,
    /// The selected files, or the file under the cursor when none are
    /// selected (upstream `CloneSelectedOrActiveFiles`).
    pub files: Vec<ParamFile>,
    /// The file under the cursor; `..` is given as the directory itself.
    pub cursor: Option<ParamFile>,
}

/// What the variables refer to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParamContext {
    /// The left panel.
    pub left: PanelParams,
    /// The right panel.
    pub right: PanelParams,
    /// Whether the left panel is the active one.
    pub left_active: bool,
    /// A single file the command is run for (file associations), which then
    /// replaces the active panel's files.
    pub file: Option<ParamFile>,
}

impl ParamContext {
    fn active(&self) -> &PanelParams {
        if self.left_active {
            &self.left
        } else {
            &self.right
        }
    }

    fn inactive(&self) -> &PanelParams {
        if self.left_active {
            &self.right
        } else {
            &self.left
        }
    }
}

/// Encoding of a list file (`%L`, `%F`, `%R`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListEncoding {
    /// The system's (UTF-8 on Unix).
    System,
    /// `U`.
    Utf8,
    /// `W`: UTF-16 LE with a byte order mark.
    Utf16,
}

/// What [`expand`] needs from outside.
pub trait Interact {
    /// `%[message]`: show `message`.
    fn echo(&mut self, message: &str);
    /// `%[message;default]`: ask for a value; `None` cancels the command.
    fn ask(&mut self, message: &str, default: &str) -> Option<String>;
    /// `%<command>`: run `command` with its output in a temporary file and
    /// give that file's path.
    fn console(&mut self, command: &str) -> String;
    /// `%L`, `%F`, `%R`: write `contents` to a temporary list file and give
    /// its path (empty when that failed).
    fn list_file(&mut self, contents: &[u8]) -> String;
}

/// What a command line expanded to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Expanded {
    /// The text.
    pub text: String,
    /// `%?`: show the command line before running it.
    pub show_first: bool,
    /// `%t`, `%t0`, `%t1`: run in a terminal; `Some(true)` keeps it open.
    pub terminal: Option<bool>,
    /// A prompt was cancelled: do not run the command.
    pub aborted: bool,
}

/// Which upstream `PrepareParameter` options apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrepareOptions {
    /// `ppoReplaceTilde`: a leading `~` is the home directory.
    pub replace_tilde: bool,
    /// `ppoNormalizePathDelims`: `/` and `\` become the platform separator.
    pub normalize_separators: bool,
}

/// Upstream `PrepareParameter`: separators, `~`, environment variables
/// (`$VAR`, `${VAR}`, `%VAR%`), the percent variables, then trimmed.
pub fn prepare(
    text: &str,
    cx: &ParamContext,
    options: PrepareOptions,
    env: &dyn Fn(&str) -> Option<String>,
    home: Option<&Path>,
    interact: &mut dyn Interact,
) -> Expanded {
    let mut text = text.to_owned();
    if options.normalize_separators {
        text = text
            .chars()
            .map(|c| {
                if c == '/' || c == '\\' {
                    MAIN_SEPARATOR
                } else {
                    c
                }
            })
            .collect();
    }
    if options.replace_tilde
        && let Some(home) = home
        && (text == "~" || text.starts_with("~/"))
    {
        text = format!("{}{}", home.to_string_lossy(), &text[1..]);
    }
    let text = replace_env_vars(&text, env);
    let mut out = expand(&text, cx, interact);
    out.text = out.text.trim().to_owned();
    out
}

/// Upstream `ReplaceEnvVars` (`doublecmd/src/udcutils.pas`): `%NAME%` on
/// every system, `$NAME` and `${NAME}` on Unix; unknown names stay as they
/// are.
pub fn replace_env_vars(text: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    while i < chars.len() {
        let c = chars[i];
        if c == '%' {
            // %NAME% — only a plain name between two percent signs.
            if let Some(len) = chars[i + 1..].iter().position(|&c| c == '%')
                && len > 0
                && chars[i + 1..i + 1 + len].iter().all(|&c| is_name(c))
            {
                let name: String = chars[i + 1..i + 1 + len].iter().collect();
                if let Some(value) = env(&name) {
                    out.push_str(&value);
                    i += len + 2;
                    continue;
                }
            }
        } else if c == '$' && cfg!(unix) {
            if chars.get(i + 1) == Some(&'{')
                && let Some(len) = chars[i + 2..].iter().position(|&c| c == '}')
            {
                let name: String = chars[i + 2..i + 2 + len].iter().collect();
                if let Some(value) = env(&name) {
                    out.push_str(&value);
                    i += len + 3;
                    continue;
                }
            } else {
                let len = chars[i + 1..].iter().take_while(|&&c| is_name(c)).count();
                if len > 0 {
                    let name: String = chars[i + 1..i + 1 + len].iter().collect();
                    if let Some(value) = env(&name) {
                        out.push_str(&value);
                        i += len + 1;
                        continue;
                    }
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Funct {
    None,
    Name,
    Dir,
    LastDir,
    Path,
    SingleDir,
    LastSingleDir,
    Source,
    SourcePath,
    FullList,
    NameList,
    RelativeList,
    NameNoExt,
    Extension,
    RelativePath,
    PercentSign,
    ShowFlag,
    TrailingDelimiter,
    QuoteOrNot,
    Terminal,
    Echo,
    Prompt,
    Console,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pos {
    None,
    Percent,
    Function,
    Prefix,
    Postfix,
    GotPrefix,
    Side,
    Index,
    UserInputOrEcho,
    InputDefault,
    Console,
    Complete,
}

/// Which panel(s) a function reads.
#[derive(Clone, Copy)]
enum Panels {
    Active,
    Left,
    Right,
    Inactive,
    /// `b`: left, then right.
    LeftRight,
    /// `p`: active, then inactive.
    ActiveInactive,
}

struct State {
    pos: Pos,
    start: usize,
    funct: Funct,
    quote_list: bool,
    encoding: ListEncoding,
    panels: Panels,
    index: String,
    prefix: String,
    postfix: String,
    sub: String,
    message: String,
}

impl State {
    fn new() -> Self {
        Self {
            pos: Pos::None,
            start: 0,
            funct: Funct::None,
            quote_list: false,
            encoding: ListEncoding::System,
            panels: Panels::Active,
            index: String::new(),
            prefix: String::new(),
            postfix: String::new(),
            sub: String::new(),
            message: String::new(),
        }
    }
}

struct Expander<'a> {
    cx: &'a ParamContext,
    interact: &'a mut dyn Interact,
    trailing: bool,
    quote: bool,
    indicator: char,
    keep_going: bool,
    show_first: bool,
    terminal: Option<bool>,
}

/// Upstream `ReplaceVarParams`: replaces the percent variables of `text`.
pub fn expand(text: &str, cx: &ParamContext, interact: &mut dyn Interact) -> Expanded {
    let mut expander = Expander {
        cx,
        interact,
        trailing: false,
        quote: true,
        indicator: '%',
        keep_going: true,
        show_first: false,
        terminal: None,
    };
    let text = expander.run(text);
    Expanded {
        aborted: !expander.keep_going,
        text: if expander.keep_going {
            text
        } else {
            String::new()
        },
        show_first: expander.show_first,
        terminal: expander.terminal,
    }
}

fn with_trailing(path: &str) -> String {
    if path.ends_with(MAIN_SEPARATOR) || path.ends_with('/') {
        path.to_owned()
    } else {
        format!("{path}{MAIN_SEPARATOR}")
    }
}

/// Upstream `ExcludeBackPathDelimiter`: drops a trailing separator except
/// from the root.
fn without_trailing(path: &str) -> String {
    let trimmed = path.trim_end_matches([MAIN_SEPARATOR, '/']);
    if trimmed.is_empty() && !path.is_empty() {
        path[..1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Upstream `GetLastDir`: the last component of a directory path.
fn last_dir(path: &str) -> String {
    let trimmed = path.trim_end_matches([MAIN_SEPARATOR, '/']);
    match trimmed.rfind([MAIN_SEPARATOR, '/']) {
        Some(i) => trimmed[i + 1..].to_owned(),
        None if trimmed.is_empty() => path.to_owned(),
        None => trimmed.to_owned(),
    }
}

/// Upstream `ExtractRelativePath(dir, path)` for a path below or beside
/// `dir`.
fn relative(dir: &Path, path: &Path) -> String {
    if let Ok(rest) = path.strip_prefix(dir) {
        return rest.to_string_lossy().into_owned();
    }
    let base: Vec<_> = dir.components().collect();
    let target: Vec<_> = path.components().collect();
    let common = base.iter().zip(&target).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..base.len() {
        out.push("..");
    }
    for c in &target[common..] {
        out.push(c);
    }
    out.to_string_lossy().into_owned()
}

/// Upstream `QuoteStr`: on Unix every special character gets a backslash;
/// on Windows the whole string is put in double quotes when needed.
pub fn quote(text: &str) -> String {
    if cfg!(windows) {
        if text.contains([' ', '&', '(', ')', '^', ',', ';', '=']) {
            format!("\"{text}\"")
        } else {
            text.to_owned()
        }
    } else {
        const SPECIAL: &[char] = &[
            ' ', '"', '\'', '(', ')', ':', '&', '!', '$', '*', '?', '=', '`', '\\', '|', ';', '\n',
        ];
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            if SPECIAL.contains(&c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }
}

fn concat_space(out: &mut String, add: &str) {
    if !add.is_empty() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(add);
    }
}

impl Expander<'_> {
    /// The panel data of `panels`: files, cursor file, the second panel's
    /// files and cursor, directory and address.
    #[allow(clippy::type_complexity)]
    fn panels(
        &self,
        panels: Panels,
    ) -> (
        Vec<ParamFile>,
        Option<ParamFile>,
        Vec<ParamFile>,
        Option<ParamFile>,
        PathBuf,
        String,
    ) {
        let cx = self.cx;
        let (first, second) = match panels {
            Panels::Active => (cx.active(), None),
            Panels::Left => (&cx.left, None),
            Panels::Right => (&cx.right, None),
            Panels::Inactive => (cx.inactive(), None),
            Panels::LeftRight => (&cx.left, Some(&cx.right)),
            Panels::ActiveInactive => (cx.active(), Some(cx.inactive())),
        };
        let files = match (panels, &cx.file) {
            (Panels::Active, Some(file)) => vec![file.clone()],
            _ => first.files.clone(),
        };
        (
            files,
            first.cursor.clone(),
            second.map(|p| p.files.clone()).unwrap_or_default(),
            second.and_then(|p| p.cursor.clone()),
            first.dir.clone(),
            first.address.clone(),
        )
    }

    fn build_name(
        &self,
        state: &State,
        dir: &Path,
        address: &str,
        file: Option<&ParamFile>,
    ) -> String {
        let dir_text = dir.to_string_lossy().into_owned();
        let value = match (state.funct, file) {
            (Funct::SingleDir, _) => dir_text,
            (Funct::LastSingleDir, _) => last_dir(&dir_text),
            (Funct::Source, _) => address.to_owned(),
            (Funct::Name, Some(f)) => f.name(),
            (Funct::Dir, Some(f)) => f.dir(),
            (Funct::LastDir, Some(f)) => last_dir(&f.dir()),
            (Funct::Path, Some(f)) => f.full(),
            (Funct::NameNoExt, Some(f)) => f.split().0,
            (Funct::Extension, Some(f)) => f.split().1,
            (Funct::RelativePath, Some(f)) => relative(dir, &f.path),
            (Funct::SourcePath, Some(f)) => format!("{address}{}", f.full()),
            _ => return String::new(),
        };
        let mut value = format!("{}{value}{}", state.prefix, state.postfix);
        if matches!(
            state.funct,
            Funct::Dir | Funct::LastDir | Funct::SingleDir | Funct::LastSingleDir
        ) {
            value = if self.trailing {
                with_trailing(&value)
            } else {
                without_trailing(&value)
            };
        }
        if self.quote { quote(&value) } else { value }
    }

    fn build_list(
        &mut self,
        state: &State,
        files: &[ParamFile],
        other: &[ParamFile],
        dir: &Path,
    ) -> String {
        let line = |f: &ParamFile| {
            let mut name = match state.funct {
                Funct::FullList => f.full(),
                Funct::RelativeList => relative(dir, &f.path),
                _ => f.name(),
            };
            if f.is_dir {
                name = if self.trailing {
                    with_trailing(&name)
                } else {
                    without_trailing(&name)
                };
            }
            if state.quote_list {
                name = format!("\"{name}\"");
            }
            name
        };
        let eol = if cfg!(windows) { "\r\n" } else { "\n" };
        let mut text = String::new();
        for f in files {
            text.push_str(&line(f));
            text.push_str(eol);
        }
        if !other.is_empty() {
            text.push_str(eol);
            for f in other {
                text.push_str(&line(f));
                text.push_str(eol);
            }
        }
        let bytes = match state.encoding {
            ListEncoding::Utf16 => {
                let mut bytes = vec![0xFF, 0xFE];
                for unit in text.encode_utf16() {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                }
                bytes
            }
            ListEncoding::System | ListEncoding::Utf8 => text.into_bytes(),
        };
        self.interact.list_file(&bytes)
    }

    fn do_function(
        &mut self,
        state: &mut State,
        chars: &[char],
        parse_start: &mut usize,
        index: usize,
        out: &mut String,
    ) {
        add_parsed(chars, parse_start, state.start, index, out);
        let file_index: Option<i64> = if state.index.is_empty() {
            None
        } else {
            Some(state.index.parse::<i64>().map(|n| n - 1).unwrap_or(-2))
        };
        let (files, cursor, other, other_cursor, dir, address) = self.panels(state.panels);
        match file_index {
            Some(-1) => {
                if let Some(f) = &cursor {
                    out.push_str(&self.build_name(state, &dir, &address, Some(f)));
                }
                if let Some(f) = &other_cursor {
                    let name = self.build_name(state, &dir, &address, Some(f));
                    concat_space(out, &name);
                }
            }
            Some(i) if i >= 0 => {
                let i = i as usize;
                if let Some(f) = files.get(i) {
                    out.push_str(&self.build_name(state, &dir, &address, Some(f)));
                }
                if i >= files.len()
                    && let Some(f) = other.get(i - files.len())
                {
                    out.push_str(&self.build_name(state, &dir, &address, Some(f)));
                }
            }
            Some(_) => {}
            None => match state.funct {
                Funct::Name
                | Funct::Path
                | Funct::Dir
                | Funct::LastDir
                | Funct::NameNoExt
                | Funct::SourcePath
                | Funct::Extension
                | Funct::RelativePath => {
                    let mut all = String::new();
                    for f in files.iter().chain(&other) {
                        let name = self.build_name(state, &dir, &address, Some(f));
                        concat_space(&mut all, &name);
                    }
                    out.push_str(&all);
                }
                Funct::SingleDir | Funct::LastSingleDir | Funct::Source => {
                    out.push_str(&self.build_name(state, &dir, &address, None));
                }
                Funct::FullList | Funct::NameList | Funct::RelativeList => {
                    let path = self.build_list(state, &files, &other, &dir);
                    out.push_str(&path);
                }
                Funct::PercentSign => {
                    let c = state.sub.chars().next().unwrap_or('%');
                    if c == self.indicator {
                        out.push(c);
                    } else {
                        self.indicator = if self.indicator == '%' { '#' } else { '%' };
                    }
                }
                Funct::ShowFlag => self.show_first = true,
                Funct::TrailingDelimiter => self.trailing = state.sub == "1",
                Funct::QuoteOrNot => self.quote = state.sub != "0",
                Funct::Terminal => self.terminal = Some(state.sub != "0"),
                Funct::Echo => {
                    let message = self.run(&state.message);
                    self.interact.echo(&message);
                }
                Funct::Prompt => {
                    let default = self.run(&state.sub);
                    match self.interact.ask(&state.message, &default) {
                        Some(value) => out.push_str(&value),
                        None => self.keep_going = false,
                    }
                }
                Funct::Console => {
                    let path = self.interact.console(&state.sub);
                    out.push_str(&path);
                }
                Funct::None => {}
            },
        }
        *state = State::new();
    }

    /// Upstream `InnerRecursiveReplaceVarParams`: the flags (`%"`, `%/`,
    /// the indicator) carry over into the text of prompts.
    fn run(&mut self, text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut state = State::new();
        let mut index = 0;
        let mut parse_start = 0;
        while index < chars.len() && self.keep_going {
            let c = chars[index];
            match state.pos {
                Pos::None => {
                    if c == self.indicator {
                        state.pos = Pos::Percent;
                        state.start = index;
                    }
                }
                Pos::Percent => match c {
                    '?' => {
                        state.funct = Funct::ShowFlag;
                        state.pos = Pos::Complete;
                        index += 1;
                    }
                    '%' | '#' => {
                        state.funct = Funct::PercentSign;
                        state.sub = c.to_string();
                        state.pos = Pos::Complete;
                        index += 1;
                    }
                    'f' | 'd' | 'z' | 'p' | 'o' | 'e' | 'v' | 'D' | 'Z' | 'A' | 'a' | '/' | '"'
                    | 't' => {
                        state.funct = match c {
                            'f' => Funct::Name,
                            'd' => Funct::Dir,
                            'z' => Funct::LastDir,
                            'p' => Funct::Path,
                            'o' => Funct::NameNoExt,
                            'e' => Funct::Extension,
                            'v' => Funct::RelativePath,
                            'D' => Funct::SingleDir,
                            'Z' => Funct::LastSingleDir,
                            'A' => Funct::Source,
                            'a' => Funct::SourcePath,
                            '/' => Funct::TrailingDelimiter,
                            '"' => Funct::QuoteOrNot,
                            _ => Funct::Terminal,
                        };
                        state.pos = Pos::Function;
                    }
                    'L' | 'F' | 'R' => {
                        state.funct = match c {
                            'L' => Funct::FullList,
                            'F' => Funct::NameList,
                            _ => Funct::RelativeList,
                        };
                        state.pos = Pos::Function;
                    }
                    '[' => state.pos = Pos::UserInputOrEcho,
                    '<' => state.pos = Pos::Console,
                    _ => state = State::new(),
                },
                Pos::Function => match c {
                    'l' => self.side(&mut state, Panels::Left),
                    'b' => self.side(&mut state, Panels::LeftRight),
                    'r' => self.side(&mut state, Panels::Right),
                    's' => self.side(&mut state, Panels::Active),
                    'p' => self.side(&mut state, Panels::ActiveInactive),
                    't' => self.side(&mut state, Panels::Inactive),
                    'U' => state.encoding = ListEncoding::Utf8,
                    'W' => state.encoding = ListEncoding::Utf16,
                    'Q' => state.quote_list = true,
                    '0'..='9' => process_number(&mut state, c, &mut index),
                    '{' => open_bracket(&mut state),
                    _ => state.pos = Pos::Complete,
                },
                Pos::Side | Pos::Index => match c {
                    '0'..='9' => process_number(&mut state, c, &mut index),
                    '{' => open_bracket(&mut state),
                    _ => state.pos = Pos::Complete,
                },
                Pos::Prefix | Pos::Postfix => {
                    if c == '}' {
                        if state.pos == Pos::Postfix {
                            index += 1;
                            state.pos = Pos::Complete;
                        } else {
                            state.pos = Pos::GotPrefix;
                        }
                    } else if state.pos == Pos::Prefix {
                        state.prefix.push(c);
                    } else {
                        state.postfix.push(c);
                    }
                }
                Pos::GotPrefix => match c {
                    '{' => open_bracket(&mut state),
                    _ => state.pos = Pos::Complete,
                },
                Pos::UserInputOrEcho => match c {
                    ';' => state.pos = Pos::InputDefault,
                    ']' => {
                        state.funct = Funct::Echo;
                        state.pos = Pos::Complete;
                        index += 1;
                    }
                    _ => state.message.push(c),
                },
                Pos::InputDefault => match c {
                    ']' => {
                        state.funct = Funct::Prompt;
                        state.pos = Pos::Complete;
                        index += 1;
                    }
                    _ => state.sub.push(c),
                },
                Pos::Console => match c {
                    '>' => {
                        state.funct = Funct::Console;
                        state.pos = Pos::Complete;
                        index += 1;
                    }
                    _ => state.sub.push(c),
                },
                Pos::Complete => {}
            }
            if state.pos == Pos::Complete {
                // Run the function, then look at the current character
                // again with a fresh state.
                self.do_function(&mut state, &chars, &mut parse_start, index, &mut out);
            } else {
                index += 1;
            }
        }
        if self.keep_going {
            if matches!(
                state.pos,
                Pos::Function | Pos::Side | Pos::Index | Pos::GotPrefix
            ) {
                self.do_function(&mut state, &chars, &mut parse_start, index, &mut out);
            } else {
                add_parsed(&chars, &mut parse_start, index, index, &mut out);
            }
        }
        out
    }

    fn side(&self, state: &mut State, panels: Panels) {
        state.panels = panels;
        state.pos = Pos::Side;
    }
}

/// Upstream `AddParsedText`: copies the text since the last function up to
/// `limit`, and the next copy starts at `index`.
fn add_parsed(
    chars: &[char],
    parse_start: &mut usize,
    limit: usize,
    index: usize,
    out: &mut String,
) {
    if limit > *parse_start {
        out.extend(&chars[*parse_start..limit]);
    }
    *parse_start = index;
}

fn process_number(state: &mut State, c: char, index: &mut usize) {
    match state.funct {
        // Numbers are not allowed after %D and %Z.
        Funct::SingleDir | Funct::LastSingleDir => state.pos = Pos::Complete,
        Funct::TrailingDelimiter | Funct::QuoteOrNot | Funct::Terminal => {
            state.sub.push(c);
            state.pos = Pos::Complete;
            *index += 1;
        }
        _ => {
            state.index.push(c);
            state.pos = Pos::Index;
        }
    }
}

fn open_bracket(state: &mut State) {
    state.pos = if state.pos == Pos::GotPrefix {
        Pos::Postfix
    } else {
        Pos::Prefix
    };
}

/// Splits a parameter string into arguments the way of this system (see
/// [`quote`]). `None` when a quote is not closed.
pub fn split_args(text: &str) -> Option<Vec<String>> {
    match cfg!(windows) {
        true => split_args_windows(text),
        false => split_args_unix(text),
    }
}

/// Double quotes only. A backslash is one, also before a quote: `"C:\a b\"`
/// is a folder. Two quotes inside quotes are one.
fn split_args_windows(text: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut current: Option<String> = None;
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                current.get_or_insert_default().push('"');
            }
            '"' => {
                quoted = !quoted;
                current.get_or_insert_default();
            }
            ' ' | '\t' | '\r' | '\n' if !quoted => args.extend(current.take()),
            c => current.get_or_insert_default().push(c),
        }
    }
    args.extend(current);
    // Dropped as in the other one.
    args.retain(|arg: &String| !arg.is_empty());
    (!quoted).then_some(args)
}

/// One text of `args` for a Windows program, which takes it apart by the
/// rules of Microsoft's C library: backslashes count only before a quote.
pub fn join_args(args: &[String]) -> String {
    let mut out = String::new();
    for arg in args {
        if !out.is_empty() {
            out.push(' ');
        }
        if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '"']) {
            out.push_str(arg);
            continue;
        }
        out.push('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    // Those before it doubled, and one for the quote.
                    out.extend(std::iter::repeat_n('\\', backslashes + 1));
                    backslashes = 0;
                }
                _ => backslashes = 0,
            }
            out.push(c);
        }
        out.extend(std::iter::repeat_n('\\', backslashes));
        out.push('"');
    }
    out
}

/// Upstream `SplitCommandArgs` (Unix): splits a parameter string into
/// arguments with shell quoting (`'…'`, `"…"`, backslash escapes).
fn split_args_unix(text: &str) -> Option<Vec<String>> {
    const NO_QUOTES_SPECIAL: &[char] = &[
        ' ', '"', '\'', '(', ')', ':', '&', '!', '$', '*', '?', '=', '`', '\\', '|', ';', '\n',
    ];
    const DOUBLE_QUOTES_SPECIAL: &[char] = &['$', '\\', '`', '"', '\n'];
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut dq_escape = false;
    for c in text.chars() {
        match quote {
            Some('\\') => {
                if c != '\n' {
                    if !NO_QUOTES_SPECIAL.contains(&c) {
                        current.push('\\');
                    }
                    current.push(c);
                }
                quote = None;
            }
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            Some(_) => {
                if dq_escape {
                    if !DOUBLE_QUOTES_SPECIAL.contains(&c) {
                        current.push('\\');
                    }
                    current.push(c);
                    dq_escape = false;
                } else {
                    match c {
                        '\\' => dq_escape = true,
                        '"' => quote = None,
                        _ => current.push(c),
                    }
                }
            }
            None => match c {
                '\\' | '\'' | '"' => quote = Some(c),
                ' ' | '\t' => {
                    if !current.is_empty() {
                        args.push(std::mem::take(&mut current));
                    }
                }
                '\n' => args.push(std::mem::take(&mut current)),
                _ => current.push(c),
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if !current.is_empty() {
        args.push(current);
    }
    Some(args)
}

#[cfg(test)]
mod windows_tests {
    use super::*;

    #[test]
    fn arguments_on_windows() {
        let split = |text| split_args_windows(text).unwrap();
        assert_eq!(split(r"C:\a\b.txt  /x"), [r"C:\a\b.txt", "/x"]);
        assert_eq!(split(r#""C:\a b\" "" x"#), [r"C:\a b\", "x"]);
        assert_eq!(split(r#"/select,"C:\a b""#), [r"/select,C:\a b"]);
        assert_eq!(split(r#""a ""b"" c" it's"#), [r#"a "b" c"#, "it's"]);
        assert!(split("  ").is_empty());
        assert_eq!(split_args_windows(r#""a b"#), None);

        let join =
            |args: &[&str]| join_args(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        assert_eq!(join(&[r"C:\a", "x"]), r"C:\a x");
        assert_eq!(join(&[r"C:\a b\", ""]), r#""C:\a b\\" """#);
        assert_eq!(join(&[r#"a\"b"#]), r#""a\\\"b""#);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        echoed: Vec<String>,
        asked: Vec<(String, String)>,
        answer: Option<String>,
        lists: Vec<Vec<u8>>,
    }

    impl Interact for Recorder {
        fn echo(&mut self, message: &str) {
            self.echoed.push(message.to_owned());
        }
        fn ask(&mut self, message: &str, default: &str) -> Option<String> {
            self.asked.push((message.to_owned(), default.to_owned()));
            self.answer.clone()
        }
        fn console(&mut self, command: &str) -> String {
            format!("/tmp/out-of-{command}")
        }
        fn list_file(&mut self, contents: &[u8]) -> String {
            self.lists.push(contents.to_vec());
            format!("/tmp/list{}", self.lists.len())
        }
    }

    fn cx() -> ParamContext {
        ParamContext {
            left: PanelParams {
                dir: "/home/u/src".into(),
                address: String::new(),
                files: vec![
                    ParamFile::new("/home/u/src/a b.txt", false),
                    ParamFile::new("/home/u/src/lib", true),
                ],
                cursor: Some(ParamFile::new("/home/u/src/lib", true)),
            },
            right: PanelParams {
                dir: "/srv".into(),
                address: "sftp://host".into(),
                files: vec![ParamFile::new("/srv/x.tar.gz", false)],
                cursor: Some(ParamFile::new("/srv/x.tar.gz", false)),
            },
            left_active: true,
            file: None,
        }
    }

    fn run(text: &str) -> String {
        expand(text, &cx(), &mut Recorder::default()).text
    }

    #[test]
    fn file_functions_quote_by_default() {
        assert_eq!(run("%f"), r"a\ b.txt lib");
        assert_eq!(run("%p1"), r"/home/u/src/a\ b.txt");
        assert_eq!(run("%d1"), "/home/u/src");
        assert_eq!(run("%z1"), "src");
        assert_eq!(run("%o1 %e1"), r"a\ b txt");
        assert_eq!(run("%v"), r"a\ b.txt lib");
        assert_eq!(run("%fr %er"), "x.tar.gz gz");
        assert_eq!(run("%or"), "x.tar");
    }

    #[test]
    fn panels_and_cursor() {
        assert_eq!(run("%D"), "/home/u/src");
        assert_eq!(run("%Dt"), "/srv");
        assert_eq!(run("%Zl"), "src");
        assert_eq!(run("%\"0%Ar %ar"), "sftp://host sftp://host/srv/x.tar.gz");
        // 0 is the file under the cursor; `p` adds the other panel's.
        assert_eq!(run("%p0"), "/home/u/src/lib");
        assert_eq!(run("%pp0"), "/home/u/src/lib /srv/x.tar.gz");
        // `b`: left files, then right files; numbers run on into the right.
        assert_eq!(run("%fb"), r"a\ b.txt lib x.tar.gz");
        assert_eq!(run("%fb3"), "x.tar.gz");
        assert_eq!(run("%f9"), "");
        // Numbers are not allowed after %D: the digit stays as text.
        assert_eq!(run("%D1"), "/home/u/src1");
    }

    #[test]
    fn prefix_postfix_quotes_and_delimiter() {
        assert_eq!(run("%\"0%f{-f }"), "-f a b.txt -f lib");
        assert_eq!(run("%\"0%f{\"}{\"}"), "\"a b.txt\" \"lib\"");
        assert_eq!(
            run("%f1{-first }%f2{ -second }"),
            r"-first\ a\ b.txt\ -second\ lib"
        );
        assert_eq!(run("%/1%D"), "/home/u/src/");
        assert_eq!(run("%/1%\"0%d1 %/0%d1"), "/home/u/src/ /home/u/src");
        // Prefix/postfix go inside the delimiter handling (upstream order).
        assert_eq!(run("%\"0%D{[}{]}"), "[/home/u/src]");
    }

    #[test]
    fn percent_sign_and_indicator() {
        assert_eq!(run("100%% %x"), "100% %x");
        assert_eq!(run("%#a #f1 #% %f1"), r"a a\ b.txt  a\ b.txt");
        assert_eq!(run("50%"), "50%");
    }

    #[test]
    fn flags() {
        let out = expand("%?%t1 run %t0", &cx(), &mut Recorder::default());
        assert!(out.show_first);
        assert_eq!(out.terminal, Some(false));
        assert_eq!(out.text, " run ");
    }

    #[test]
    fn prompts_echo_and_console() {
        let mut r = Recorder {
            answer: Some("42".into()),
            ..Default::default()
        };
        let out = expand("x %[Size;%\"0%o1] %[Hello %Z] %<ls>", &cx(), &mut r);
        assert_eq!(out.text, "x 42  /tmp/out-of-ls");
        assert_eq!(r.asked, vec![("Size".to_owned(), "a b".to_owned())]);
        assert_eq!(r.echoed, vec!["Hello src".to_owned()]);
        let mut cancel = Recorder::default();
        let out = expand("x %[Size;1]", &cx(), &mut cancel);
        assert!(out.aborted);
        assert_eq!(out.text, "");
    }

    #[test]
    fn list_files() {
        let mut r = Recorder::default();
        let out = expand("%L %FQ %R %LWt", &cx(), &mut r);
        assert_eq!(out.text, "/tmp/list1 /tmp/list2 /tmp/list3 /tmp/list4");
        assert_eq!(r.lists[0], b"/home/u/src/a b.txt\n/home/u/src/lib\n");
        assert_eq!(r.lists[1], b"\"a b.txt\"\n\"lib\"\n");
        assert_eq!(r.lists[2], b"a b.txt\nlib\n");
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("/srv/x.tar.gz\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(r.lists[3], utf16);
    }

    #[test]
    fn single_file_replaces_active_files() {
        let mut context = cx();
        context.file = Some(ParamFile::new("/x/y.png", false));
        let out = expand("%p %pr", &context, &mut Recorder::default());
        assert_eq!(out.text, "/x/y.png /srv/x.tar.gz");
    }

    #[test]
    fn prepare_expands_env_and_tilde() {
        let env = |name: &str| (name == "EDITOR").then(|| "vim".to_owned());
        let out = prepare(
            "~/bin/$EDITOR ${EDITOR} %EDITOR% $NOPE %D  ",
            &cx(),
            PrepareOptions {
                replace_tilde: true,
                normalize_separators: false,
            },
            &env,
            Some(Path::new("/home/u")),
            &mut Recorder::default(),
        );
        assert_eq!(out.text, "/home/u/bin/vim vim vim $NOPE /home/u/src");
    }

    #[test]
    fn splitting() {
        assert_eq!(
            split_args(r#"-a "b c" 'd e' f\ g "h\"i" "\n""#).unwrap(),
            vec!["-a", "b c", "d e", "f g", "h\"i", r"\n"]
        );
        assert_eq!(split_args(r"a\ b.txt lib").unwrap(), vec!["a b.txt", "lib"]);
        assert!(split_args("\"open").is_none());
    }
}
