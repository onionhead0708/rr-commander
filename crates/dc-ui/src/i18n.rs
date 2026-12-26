// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! The program's language (ADR-000113; upstream `lngLoadLng`,
//! `doublecmd/src/ulng.pas`). Texts in the sources are English; [`tr`]
//! gives the translation, or the English text where there is none.
//!
//! The files in `assets/language` are made from upstream's by
//! `scripts/update-languages.py`: run it after adding texts.
//!
//! The language is chosen once, at the start, before anything is drawn.

use std::{collections::HashMap, fmt::Display, sync::OnceLock};

macro_rules! languages {
    ($($code:literal),* $(,)?) => {
        /// Code and file of every translation.
        const LANGUAGES: &[(&str, &str)] = &[
            $(($code, include_str!(concat!("../assets/language/", $code, ".po")))),*
        ];
    };
}

languages![
    "be", "bg", "ca", "cs", "da", "de", "el", "es", "fr", "he", "hr", "hu", "it", "ja", "ko", "nb",
    "nl", "nn", "pl", "pt", "pt_BR", "ro", "ru", "sk", "sl", "sr", "sr@latin", "sv", "tr", "uk",
    "zh_CN", "zh_TW",
];

/// The code of the language in the sources.
pub const ENGLISH: &str = "en";

type Texts = HashMap<String, &'static str>;

/// The translations; none for English and in tests.
static TEXTS: OnceLock<Texts> = OnceLock::new();

/// Between context and text, as in gettext's own files.
const CONTEXT: char = '\u{4}';

/// The translation of `text`.
pub fn tr(text: &'static str) -> &'static str {
    TEXTS
        .get()
        .and_then(|texts| texts.get(text).copied())
        .unwrap_or(text)
}

/// The translation of a command's `caption` or `hint` (`what`): the same
/// English word may be another one for a command than on a button.
pub fn tr_command(command: &str, what: &str, text: &'static str) -> &'static str {
    TEXTS
        .get()
        .and_then(|texts| {
            texts
                .get(&format!("{command}.{what}{CONTEXT}{text}"))
                .copied()
        })
        .unwrap_or_else(|| tr(text))
}

/// Whether there is a translation of `text`.
pub fn has(text: &str) -> bool {
    TEXTS.get().is_some_and(|texts| texts.contains_key(text))
}

/// The title of a column: the default sets have English ones, which the
/// user may have changed.
pub fn tr_title(title: &str) -> String {
    let found = TEXTS.get().and_then(|texts| texts.get(title).copied());
    found.unwrap_or(title).to_owned()
}

/// The translation of `template` with `values` in place of its `{…}`, in
/// order.
pub fn fill(template: &'static str, values: &[&dyn Display]) -> String {
    let mut out = String::new();
    let (mut rest, mut values) = (tr(template), values.iter());
    while let Some((before, after)) = rest.split_once('{')
        && let Some((_, after)) = after.split_once('}')
    {
        out.push_str(before);
        if let Some(value) = values.next() {
            out.push_str(&value.to_string());
        }
        rest = after;
    }
    out + rest
}

/// `format!` for a text to translate: `trf!("Delete {}?", name)`. Names
/// inside the braces only tell translators what comes there.
macro_rules! trf {
    ($template:literal, $($value:expr),+ $(,)?) => {
        $crate::i18n::fill($template, &[$(&$value),+])
    };
}
pub(crate) use trf;

/// Chooses the language for this run: `setting` is a code of
/// [`languages`], or empty for the system's language.
pub fn init(setting: &str) {
    let code = match setting {
        "" => sys_locale::get_locale().map_or(ENGLISH, |locale| for_locale(&locale)),
        code => code,
    };
    let Some((code, file)) = LANGUAGES.iter().find(|(known, _)| *known == code) else {
        return;
    };
    let _ = TEXTS.set(parse(file));
    // Menus of text fields and the like, where the widgets know it.
    gpui_component::set_locale(&code.replace('_', "-"));
}

/// The language for a locale like `de-AT`, `zh-Hant-TW` or `sr_RS@latin`.
fn for_locale(locale: &str) -> &'static str {
    let locale = locale.replace('_', "-").to_lowercase();
    let mut parts = locale.split(['-', '.', '@']);
    let language = match parts.next().unwrap_or_default() {
        "no" => "nb",
        language => language,
    };
    let has = |wanted: &str| parts.clone().any(|part| part == wanted);
    let code = match language {
        "zh" if has("tw") || has("hk") || has("mo") || has("hant") => "zh_TW",
        "zh" => "zh_CN",
        "pt" if has("br") => "pt_BR",
        "sr" if has("latn") || has("latin") => "sr@latin",
        language => language,
    };
    LANGUAGES
        .iter()
        .find(|(known, _)| *known == code)
        .map_or(ENGLISH, |(known, _)| known)
}

/// Code and own name of every language, English first, then by name.
pub fn languages() -> Vec<(&'static str, &'static str)> {
    let mut all: Vec<_> = LANGUAGES
        .iter()
        .map(|(code, file)| (*code, native_name(file).unwrap_or(code)))
        .collect();
    all.sort_by_key(|(_, name)| name.to_lowercase());
    all.insert(0, (ENGLISH, "English"));
    all
}

fn native_name(file: &'static str) -> Option<&'static str> {
    let line = file.split_once("X-Native-Language: ")?.1;
    Some(line.split_once("\\n")?.0)
}

/// Reads one of our files: one line per text, no plural forms.
fn parse(file: &'static str) -> Texts {
    let mut texts = Texts::new();
    let (mut context, mut english) = (None, None);
    let field = |line: &'static str, name: &str| {
        line.strip_prefix(name)?
            .trim_start()
            .strip_prefix('"')?
            .strip_suffix('"')
    };
    for line in file.lines() {
        if let Some(text) = field(line, "msgctxt") {
            context = Some(text);
        } else if let Some(text) = field(line, "msgid") {
            english = Some(unescape(text));
        } else if let Some(text) = field(line, "msgstr")
            && let Some(english) = english.take()
        {
            let key = match context.take() {
                Some(context) => format!("{context}{CONTEXT}{english}"),
                None => english,
            };
            if !key.is_empty() && !text.is_empty() {
                // Once per run: they live as long as the program.
                let text = match text.contains('\\') {
                    true => Box::leak(unescape(text).into_boxed_str()),
                    false => text,
                };
                texts.insert(key, text);
            }
        }
    }
    texts
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (c, c == '\\') {
            (_, true) => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            },
            (c, false) => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // `TEXTS` is one for all tests of this program, so it stays empty.

    #[test]
    fn english_without_a_language() {
        assert_eq!(tr("Cancel"), "Cancel");
        assert_eq!(tr_command("cm_Copy", "caption", "Copy"), "Copy");
        assert_eq!(trf!("{what} of {}", 1, "x"), "1 of x");
        assert_eq!(trf!("a {b", 1), "a {b");
    }

    #[test]
    fn locales() {
        for (locale, code) in [
            ("de-DE", "de"),
            ("de_AT.UTF-8", "de"),
            ("pt-BR", "pt_BR"),
            ("pt-PT", "pt"),
            ("zh-Hant-HK", "zh_TW"),
            ("zh-CN", "zh_CN"),
            ("sr_RS@latin", "sr@latin"),
            ("sr-RS", "sr"),
            ("no-NO", "nb"),
            ("en-GB", ENGLISH),
            ("C", ENGLISH),
            ("eo", ENGLISH),
        ] {
            assert_eq!(for_locale(locale), code, "{locale}");
        }
    }

    #[test]
    fn every_file_is_whole() {
        let holes = |text: &str| text.matches('{').count();
        for (code, file) in LANGUAGES {
            assert!(native_name(file).is_some(), "{code}");
            let texts = parse(file);
            assert_eq!(
                texts.len(),
                file.matches("\nmsgid \"").count() - 1,
                "{code}"
            );
            assert!(texts.len() > 250, "{code}: {}", texts.len());
            for (english, text) in &texts {
                assert!(holes(english) >= holes(text), "{code}: {english}");
                assert!(
                    !text.contains("%s") && !text.contains("%d"),
                    "{code}: {text}"
                );
            }
        }
    }

    #[test]
    fn some_german() {
        let file = LANGUAGES.iter().find(|(code, _)| *code == "de").unwrap().1;
        let texts = parse(file);
        assert_eq!(texts["Cancel"], "Abbrechen");
        assert_eq!(texts["&Files"], "&Dateien");
        assert_eq!(texts["cm_Refresh.caption\u{4}&Refresh"], "A&ktualisieren");
    }

    #[test]
    fn names_of_languages() {
        let all = languages();
        assert_eq!(all[0], (ENGLISH, "English"));
        assert!(all.contains(&("de", "Deutsch")) && all.contains(&("fr", "Français")));
        assert_eq!(all.len(), LANGUAGES.len() + 1);
    }
}
