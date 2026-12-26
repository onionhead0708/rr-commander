// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Lua scripts run as commands (ADR-000112).

mod common;

use std::{
    fs,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use common::helper;
use dc_core::Control;
use dc_plugins::{
    PluginError, PluginPrompts,
    prompts::{Button, InputPrompt, MessagePrompt},
    script::{ChooseList, FieldOf, Script, ScriptValue, ScriptWindow},
};

/// A main window that writes down what it is asked.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    clipboard: Mutex<Option<String>>,
    panel: Mutex<i64>,
}

impl Fake {
    fn note(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl PluginPrompts for Fake {
    fn input(&self, prompt: InputPrompt, _: &Control) -> Option<String> {
        self.note(format!("{prompt:?}"));
        (prompt.prompt != "no").then(|| prompt.value + "!")
    }
    fn message(&self, prompt: MessagePrompt, _: &Control) -> Button {
        self.note(format!("{}: {}", prompt.plugin, prompt.text));
        Button::Yes
    }
}

impl ScriptWindow for Fake {
    fn clipboard(&self, _: &Control) -> Option<String> {
        self.clipboard.lock().unwrap().clone()
    }
    fn set_clipboard(&self, text: Option<String>, _: &Control) {
        *self.clipboard.lock().unwrap() = text;
    }
    fn choose(&self, list: ChooseList, _: &Control) -> Option<usize> {
        self.note(format!("{} {:?}", list.items.join(","), list.selected));
        list.selected
    }
    fn panel(&self, activate: Option<i64>, _: &Control) -> i64 {
        let mut panel = self.panel.lock().unwrap();
        let before = *panel;
        *panel = activate.unwrap_or(before);
        before
    }
    fn command(&self, name: &str, params: Vec<String>, control: &Control) -> bool {
        self.note(format!("{name} {params:?}"));
        // Someone who takes long to answer.
        while name == "cm_Wait" && !control.is_cancelled() {
            std::thread::sleep(Duration::from_millis(5));
        }
        name != "cm_Nope"
    }
    fn expand(&self, text: &str, _: &Control) -> String {
        text.replace("%p", "/a/b")
    }
    fn plugin_field(&self, field: FieldOf, _: &Control) -> ScriptValue {
        match field.field {
            0 => ScriptValue::Int(7),
            1 => ScriptValue::Float(1.5),
            2 => ScriptValue::Bool(true),
            3 => ScriptValue::Text(format!("{} {}", field.plugin, field.unit)),
            _ => ScriptValue::Nil,
        }
    }
    fn go_to(&self, path: PathBuf, active: bool, _: &Control) {
        self.note(format!("{} {active}", path.display()));
    }
}

fn run_with(
    body: &str,
    args: &[&str],
    window: &Fake,
    control: &Control,
) -> (Result<(), PluginError>, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.lua");
    let out = dir.path().join("out");
    let text = format!("local OUT = [[{}]]\n{body}", out.display());
    fs::write(&path, text).unwrap();
    let args = args.iter().map(|a| a.to_string()).collect();
    let result = Script::new(path)
        .with_helper(helper())
        .run(args, window, control);
    (result, fs::read_to_string(out).unwrap_or_default())
}

/// What `body` returns, joined with `|`, and what it asked.
fn eval(body: &str, args: &[&str], window: &Fake) -> String {
    let body = format!(
        "local function f(...)\n{body}\nend\n\
         local r = {{n = select('#', f(...)), f(...)}}\n\
         local t = {{}}\n\
         for i = 1, r.n do t[i] = tostring(r[i]) end\n\
         local o = io.open(OUT, 'wb'); o:write(table.concat(t, '|')); o:close()\n"
    )
    // Once only: calls are counted.
    .replace(
        "{n = select('#', f(...)), f(...)}",
        "(function(...) return {n = select('#', ...), ...} end)(f(...))",
    );
    let (result, out) = run_with(&body, args, window, &Control::new());
    result.unwrap();
    out
}

#[test]
fn arguments_arrive() {
    let window = Fake::default();
    assert_eq!(eval("return ...", &["a b", "ü"], &window), "a b|ü");
    assert_eq!(eval("return select('#', ...)", &[], &window), "0");
}

#[test]
fn the_clipboard() {
    let window = Fake::default();
    let body = "Clipbrd.SetAsText('größe\\n2'); return Clipbrd.GetAsText()";
    assert_eq!(eval(body, &[], &window), "größe\n2");
    let body = "Clipbrd.Clear(); return Clipbrd.GetAsText()";
    assert_eq!(eval(body, &[], &window), "");
    assert_eq!(*window.clipboard.lock().unwrap(), None);
}

#[test]
fn dialogs() {
    let window = Fake::default();
    // MB_YESNO; IDYES is 6.
    let body = "return Dialogs.MessageBox('Go on?', 'Title', 4)";
    assert_eq!(eval(body, &[], &window), "6");
    assert_eq!(window.calls(), ["script.lua: Go on?"]);
    let body = "return Dialogs.InputQuery('T', 'Name', false, 'x')";
    assert_eq!(eval(body, &[], &window), "true|x!");
    let body = "return (Dialogs.InputQuery('T', 'no', false, 'x'))";
    assert_eq!(eval(body, &[], &window), "false");
    let list = |rest: &str| format!("return Dialogs.InputListBox('T', 'P', {{'a','b'}}{rest})");
    assert_eq!(eval(&list(", 'b'"), &[], &window), "b|2");
    assert!(eval(&list(""), &[], &window).starts_with("nil"));
    assert_eq!(
        window.calls()[3..],
        ["a,b Some(1)".to_owned(), "a,b None".to_owned()]
    );
}

#[test]
fn the_main_window() {
    let window = Fake::default();
    let body = "return DC.CurrentPanel(1), DC.CurrentPanel()";
    assert_eq!(eval(body, &[], &window), "0|1");
    let body = "return DC.ExecuteCommand('cm_Copy', 'a=b', 2), DC.ExecuteCommand('cm_Nope')";
    assert_eq!(eval(body, &[], &window), "true|false");
    let body = "DC.GoToFile('/x/y'); DC.GoToFile('/x/z', false); return DC.ExpandVar('<%p>')";
    assert_eq!(eval(body, &[], &window), "</a/b>");
    assert_eq!(
        window.calls(),
        [
            "cm_Copy [\"a=b\", \"2\"]",
            "cm_Nope []",
            "/x/y true",
            "/x/z false"
        ]
    );
    let body = "local g = DC.GetPluginField\n\
                return g('/f','p',0,0), g('/f','p',1,0), g('/f','p',2,0), g('/f','p',3,4), g('/f','p',9,0)";
    assert_eq!(eval(body, &[], &window), "7|1.5|true|p 4|nil");
}

#[test]
fn errors_name_the_line() {
    let window = Fake::default();
    let run = |body: &str| run_with(body, &[], &window, &Control::new()).0;
    let err = run("\nerror('oh')").unwrap_err().to_string();
    assert!(err.ends_with("script.lua:3: oh"), "{err}");
    let err = run("x = = 1").unwrap_err().to_string();
    assert!(err.contains("script.lua:2:"), "{err}");
    let err = run("Stash.GetAsText()").unwrap_err().to_string();
    assert!(err.contains("Stash.GetAsText"), "{err}");
    let err = run("Clipbrd.SetAsHtml('x')").unwrap_err().to_string();
    assert!(err.contains("Clipbrd.SetAsHtml is not available"), "{err}");
    run("os.exit(0)").unwrap();
    assert!(run("os.exit(3)").is_err());
    let nope = if cfg!(windows) {
        r"C:\nope\x.lua"
    } else {
        "/nope/x.lua"
    };
    let missing = Script::new(nope.into()).with_helper(helper());
    let err = missing
        .run(vec![], &window, &Control::new())
        .unwrap_err()
        .to_string();
    assert!(err.starts_with(&format!("{nope}: ")), "{err}");
}

#[test]
fn a_cancel_ends_scripts() {
    for body in [
        "while true do end",
        "while true do pcall(DC.CurrentPanel) end",
        "SysUtils.Sleep(60000)",
        "DC.ExecuteCommand('cm_Wait')",
    ] {
        let (window, control) = (Fake::default(), Control::new());
        let start = Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(400));
                control.cancel();
            });
            run_with(body, &[], &window, &control).0
        });
        assert!(
            matches!(result, Err(PluginError::Cancelled)),
            "{body}: {result:?}"
        );
        assert!(start.elapsed() < Duration::from_secs(8), "{body}");
    }
}
