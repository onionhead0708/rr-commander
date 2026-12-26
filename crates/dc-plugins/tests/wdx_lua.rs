// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Content plugins written in Lua (ADR-000074).

mod common;

use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant, SystemTime},
};

use common::helper;
use dc_core::Control;
use dc_plugins::{
    PluginError,
    wdx::{FieldKind, Value, WdxPlugin, WdxSession},
};
use tempfile::TempDir;

struct Lua {
    dir: TempDir,
    session: WdxSession,
}

impl Lua {
    fn new(script: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("script.lua");
        fs::write(&path, script).unwrap();
        let plugin = WdxPlugin::new(path, dir.path().to_owned())
            .with_helper(helper())
            .with_grace(Duration::from_secs(5));
        Self {
            session: WdxSession::new(plugin),
            dir,
        }
    }

    /// With one field of type `kind`, whose value is what `body` returns for
    /// `file`, `unit`.
    fn field(kind: i32, body: &str) -> Self {
        Self::new(&format!(
            "function ContentGetSupportedField(i)\n\
               if i == 0 then return 'F', '', {kind} end\n\
               return '', '', 0\n\
             end\n\
             function ContentGetValue(file, field, unit, flags)\n{body}\nend\n"
        ))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn value(&self, name: &str) -> Result<Value, PluginError> {
        self.session.value(&self.path(name), 0, 0, &Control::new())
    }

    fn load_error(&self) -> String {
        let err = self.session.info(&Control::new()).unwrap_err();
        assert!(!self.session.is_running());
        err.to_string()
    }
}

fn text(text: &str) -> Value {
    Value::Text(text.into())
}

/// `body` as a script that returns a text, on an empty file.
fn eval(body: &str) -> String {
    let lua = Lua::field(8, body);
    fs::write(lua.path("file.txt"), "").unwrap();
    lua.value("file.txt").unwrap().to_text()
}

#[test]
fn what_a_script_offers() {
    let lua = Lua::new(
        "#!/usr/bin/lua\n\
         local calls = ''\n\
         function ContentSetDefaultParams(ini, hi, lo)\n\
           calls = string.match(ini, '[^/\\\\]*$') .. hi .. '.' .. lo\n\
         end\n\
         function ContentGetSupportedField(i)\n\
           if i == 0 then return 'Größe', 'bytes|kB', 1 end\n\
           if i == 1 then return calls, '', 8 end\n\
           return '', '', 0\n\
         end\n\
         function ContentGetDefaultSortOrder(i) if i == 0 then return -1 end return 1 end\n\
         function ContentGetSupportedFieldFlags(i) return i * 2 end\n\
         function ContentGetDetectString() return ' EXT=\"TXT\" ' end\n\
         function ContentGetValue(file, field, unit) return 10 + unit end\n\
         function ContentPluginUnloading()\n\
           local f = io.open(SysUtils.ExtractFilePath(debug_file) .. 'ended', 'w')\n\
           f:write('yes'); f:close()\n\
         end\n\
         debug_file = package.path:match('^[^;]*')\n",
    );
    let control = Control::new();
    let info = lua.session.info(&control).unwrap();
    assert_eq!(info.detect, "EXT=\"TXT\"");
    let [size, calls] = &info.fields[..] else {
        panic!("{info:?}")
    };
    assert_eq!((&*size.name, size.kind), ("Größe", FieldKind::Int));
    assert_eq!(size.units, ["bytes", "kB"]);
    assert!(size.descending && !calls.descending);
    assert_eq!((size.flags, calls.flags), (0, 2));
    assert_eq!(calls.name, "wdx.ini1.50");
    let values = lua
        .session
        .values(&lua.path("x"), &[(0, 0), (0, 1), (1, 0)], &control)
        .unwrap();
    assert_eq!(values, [Value::Int(10), Value::Int(11), text("10")]);
    lua.session.shutdown();
    assert_eq!(fs::read_to_string(lua.path("ended")).unwrap(), "yes");
}

#[test]
fn types_of_values() {
    let value = |kind, what: &str| Lua::field(kind, what).value("x").unwrap();
    assert_eq!(value(1, "return -7"), Value::Int(-7));
    assert_eq!(value(1, "return '12'"), Value::Int(12));
    assert_eq!(value(2, "return 4294967296 * 1024"), Value::Int(1 << 42));
    assert_eq!(value(1, "return 'x'"), Value::Empty);
    assert_eq!(value(1, "return 0/0"), Value::Empty);
    let float = Value::Float {
        value: 1.25,
        text: None,
    };
    assert_eq!(value(3, "return 1.25"), float);
    assert_eq!(value(6, "return false"), Value::Bool(false));
    assert_eq!(value(6, "return 0"), Value::Bool(true));
    assert_eq!(value(7, "return 'Mono'"), text("Mono"));
    assert_eq!(value(8, "return 'ä' .. 5"), text("ä5"));
    assert_eq!(value(8, "return nil"), Value::Empty);
    assert_eq!(value(8, "return"), Value::Empty);
    assert_eq!(value(8, "return {}"), Value::Empty);
    assert_eq!(value(8, "return 'a\\255b'"), text("a\u{fffd}b"));
    assert_eq!(value(4, "return 5"), Value::Empty);
    // FILETIME of 1970-01-02.
    let day = SystemTime::UNIX_EPOCH + Duration::from_secs(86_400);
    let moment = value(10, "return 116444736000000000 + 864000000000");
    assert_eq!(moment, Value::DateTime(day));
    // A long value is cut off between two characters.
    let Value::Text(long) = value(8, "return 'a' .. string.rep('ä', 100000)") else {
        panic!()
    };
    assert!(long.len() <= 32 * 1024 && long.len() > 32_000 && long.ends_with('ä'));
}

/// Names that are no Unicode reach the script as they are.
#[cfg(unix)] // Windows has no such names.
#[test]
fn any_file_name() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
    let lua = Lua::field(
        8,
        "local f = io.open(file); if not f then return 'none' end\n\
         local line = f:read('*l'); f:close(); return line",
    );
    let path = lua.dir.path().join(OsStr::from_bytes(b"a\xff\n\xc3\xa4"));
    fs::write(&path, "first\nsecond").unwrap();
    let value = lua.session.value(&path, 0, 0, &Control::new()).unwrap();
    assert_eq!(value, text("first"));
}

#[test]
fn an_error_costs_one_value() {
    let lua = Lua::field(
        8,
        "if file:find('bad') then error('no good') end\n\
         if file:find('nil') then return nothing.here end\n\
         return 'fine'",
    );
    for name in ["bad", "nil", "bad", "bad", "nil"] {
        assert_eq!(lua.value(name).unwrap(), Value::Empty);
    }
    assert_eq!(lua.value("good").unwrap(), text("fine"));
    assert!(lua.session.is_running());
}

#[test]
fn not_usable() {
    let syntax = Lua::new("function (").load_error();
    assert!(
        syntax.contains("script.lua:1:") && !syntax.contains("traceback"),
        "{syntax}"
    );
    let empty = Lua::new("x = 1").load_error();
    assert!(empty.contains("not a content plugin"), "{empty}");
    let fails = Lua::new("\n\nerror('cannot start')").load_error();
    assert!(fails.contains("script.lua:3: cannot start"), "{fails}");
    let endless = "function ContentGetSupportedField(i) return 'a', '', 8 end\n\
                   function ContentGetValue() end";
    let endless = Lua::new(endless).load_error();
    assert!(endless.contains("does not end"), "{endless}");
    let missing = Lua::new("");
    fs::remove_file(missing.path("script.lua")).unwrap();
    assert!(missing.load_error().contains("script.lua"));
}

/// Other Lua files are found next to the script; modules in C are not
/// loaded.
#[test]
fn require() {
    let lua = Lua::field(
        8,
        "local ok, err = pcall(require, 'nowhere')\n\
         return require('part').name .. tostring(ok) .. type(debug)",
    );
    fs::write(lua.path("part.lua"), "return { name = 'part' }").unwrap();
    assert_eq!(lua.value("x").unwrap(), text("partfalsenil"));
}

/// Everything a script can wait in ends with a cancel, and the helper stays.
#[test]
fn cancelling() {
    let loops = [
        "while true do end",
        // One that catches the error, and one that loops elsewhere.
        "while true do pcall(function() while true do end end) end",
        "return coroutine.wrap(function() while true do end end)()",
        "SysUtils.Sleep(60000); return 'late'",
        "pcall(SysUtils.Sleep, 60000); return 'late'",
        if cfg!(windows) {
            "SysUtils.RunCommand('cmd', '/D', '/C', 'for /L %i in (0,0,1) do @rem'); return 'late'"
        } else {
            "SysUtils.RunCommand('sleep', '60'); return 'late'"
        },
    ];
    for body in loops {
        let lua = Lua::field(
            8,
            &format!("if file:find('good') then return 'x' end\n{body}"),
        );
        assert_eq!(lua.value("good").unwrap(), text("x"));
        let control = Control::new();
        let start = Instant::now();
        let result = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(150));
                control.cancel();
            });
            lua.session.value(&lua.path("bad"), 0, 0, &control)
        });
        assert!(matches!(result, Err(PluginError::Cancelled)), "{body}");
        assert!(start.elapsed() < Duration::from_secs(3), "{body}");
        assert!(lua.session.is_running(), "{body}");
        assert_eq!(lua.value("good").unwrap(), text("x"), "{body}");
    }
}

#[test]
fn a_script_that_ends_the_process() {
    let lua = Lua::field(8, "if file:find('bad') then os.exit(3) end return 'x'");
    let err = lua.value("bad").unwrap_err();
    assert!(matches!(err, PluginError::Crashed { .. }), "{err}");
    assert_eq!(lua.value("good").unwrap(), text("x"));
}

/// What scripts print must not get into the messages to the app.
#[test]
fn printing() {
    assert_eq!(eval("print('{}'); io.write('x\\n'); return 'ok'"), "ok");
}

fn full_text(lua: &Lua, max: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let part = &mut |part: &str| {
        parts.push(part.to_owned());
        parts.len() < max
    };
    lua.session
        .full_text(&lua.path("x"), 0, &Control::new(), part)
        .unwrap();
    parts
}

#[test]
fn full_texts() {
    // In pieces, by the offset in bytes, also in the middle of characters.
    let pieces = Lua::field(
        9,
        "local all = string.rep('aä€', 3000)\n\
         if unit < 0 then return nil end\n\
         return all:sub(unit + 1, unit + 1000)",
    );
    assert_eq!(full_text(&pieces, usize::MAX).concat(), "aä€".repeat(3000));

    // As upstream's `fulltextodtwdx.lua`: all at once, more than fits into
    // a message.
    let whole = Lua::field(
        9,
        "if unit ~= 0 then return nil end\n\
         return string.rep('ä\\1\\2', 6 * 1024 * 1024)",
    );
    let mut len = 0;
    let part = &mut |part: &str| {
        assert!(part.len() <= 1024 * 1024);
        len += part.len();
        true
    };
    let control = Control::new();
    whole
        .session
        .full_text(&whole.path("x"), 0, &control, part)
        .unwrap();
    assert_eq!(len, 4 * 6 * 1024 * 1024);
    // As a value there is only the start.
    let Value::Text(start) = whole.value("x").unwrap() else {
        panic!()
    };
    assert!(start.len() <= 32 * 1024);
    assert!(
        full_text(&Lua::field(9, "return nil"), 9)
            .concat()
            .is_empty()
    );

    // Stopped early: the script is told, once.
    let early = Lua::field(
        9,
        "local f = io.open(file .. '.log', 'a')\n\
         if unit <= 0 then f:write(unit, ';') end\n\
         f:close()\n\
         return string.rep('x', 40000)",
    );
    assert_eq!(full_text(&early, 1).len(), 1);
    early.session.shutdown();
    assert_eq!(fs::read_to_string(early.path("x.log")).unwrap(), "0;-1;");
}

#[cfg(unix)] // for the links and the attributes
#[test]
fn files() {
    let body = "\
        local dir = SysUtils.ExtractFilePath(file)\n\
        local out = {}\n\
        local function add(...) for _, v in ipairs({...}) do out[#out+1] = tostring(v) end end\n\
        add(SysUtils.FileExists(file), SysUtils.FileExists(dir), SysUtils.DirectoryExists(dir))\n\
        add(SysUtils.FileExists(nil), SysUtils.CreateDirectory(dir .. 'a/b/c'))\n\
        add(SysUtils.CreateSymbolicLink('file.txt', dir .. 'l1'))\n\
        add(SysUtils.CreateSymbolicLink('l1', dir .. 'l2'))\n\
        add(SysUtils.CreateHardLink(file, dir .. 'hard'))\n\
        add(SysUtils.ReadSymbolicLink(dir .. 'l2'))\n\
        add(SysUtils.ReadSymbolicLink(dir .. 'l2', true) == file)\n\
        add(SysUtils.ReadSymbolicLink(file, true) == '')\n\
        add(SysUtils.FileGetAttr(dir .. 'a'), SysUtils.FileGetAttr(dir .. 'l1'))\n\
        add(SysUtils.FileGetAttr(dir .. 'nothing'))\n\
        add(SysUtils.FileSetTime(file, 1000000000, 0, 0))\n\
        add(SysUtils.GetFileProperty(file, 4), SysUtils.GetFileProperty(file, 0))\n\
        add(SysUtils.GetFileProperty(dir .. 'a', 0), SysUtils.GetFileProperty(file, 8))\n\
        add(#SysUtils.GetFileProperty(file, 1), SysUtils.GetFileProperty(file, 9) == '')\n\
        add(SysUtils.GetFileProperty(dir .. 'nothing', 4) == nil)\n\
        add(SysUtils.CreateSymbolicLink(dir .. 'a', dir .. 'to_a'))\n\
        add(SysUtils.RemoveDirectory(dir .. 'to_a'), SysUtils.DirectoryExists(dir .. 'a/b'))\n\
        add(SysUtils.RemoveDirectory(dir .. 'a'), SysUtils.DirectoryExists(dir .. 'a'))\n\
        return table.concat(out, ' ')";
    assert_eq!(
        eval(body),
        "true false true false true true true true l1 true true 48 1056 -1 true \
         1000000000 0 0 text/plain 10 true true true true true true false"
    );
}

#[test]
fn finding_files() {
    let find = |mask: &str| {
        eval(&format!(
            "local dir = SysUtils.ExtractFilePath(file)\n\
             SysUtils.CreateDirectory(dir .. 'sub')\n\
             for _, name in ipairs({{'b.c', '.hidden.c'}}) do\n\
               local f = io.open(dir .. name, 'w'); f:write('12345'); f:close()\n\
             end\n\
             local names = {{}}\n\
             local h, found = SysUtils.FindFirst(dir .. '{mask}')\n\
             while h do\n\
               names[#names+1] = found.Name .. ':' .. found.Size .. ':' .. found.Attr\n\
               last = h; h, found = SysUtils.FindNext(h)\n\
             end\n\
             SysUtils.FindClose(last); SysUtils.FindClose(last); SysUtils.FindClose(nil)\n\
             table.sort(names); return table.concat(names, ' ')"
        ))
    };
    assert_eq!(find("*.C"), ".hidden.c:5:34 b.c:5:32");
    assert_eq!(find("sub"), "sub:0:16");
    assert_eq!(find("nothing"), "");
    let all = find("*");
    let names: Vec<_> = all.split([' ', ':']).step_by(3).collect();
    let wanted = [
        "..",
        ".",
        ".hidden.c",
        "b.c",
        "file.txt",
        "script.lua",
        "sub",
    ];
    assert_eq!(names, wanted);
}

#[cfg(windows)]
#[test]
fn programs() {
    let run = "local ok, out = SysUtils.RunCommand('cmd', '/D', '/C', 'echo a b')\n\
               local bad, none = SysUtils.RunCommand('cmd', '/D', '/C', 'exit 1')\n\
               return tostring(ok) .. out .. tostring(bad) .. tostring(none) ..\n\
                 tostring(SysUtils.RunCommand('no-such-program'))";
    assert_eq!(eval(run).replace('\r', ""), "truea b\nfalsenilfalse");
}

#[cfg(unix)]
#[test]
fn programs_and_the_environment() {
    let run = "local ok, out = SysUtils.RunCommand('sh', '-c', 'echo \"$1\"; echo no >&2', '-', 'a b')\n\
               local bad, none = SysUtils.RunCommand('false')\n\
               return tostring(ok) .. out .. tostring(bad) .. tostring(none) ..\n\
                 tostring(SysUtils.RunCommand('/no/such/program'))";
    assert_eq!(eval(run), "truea b\nfalsenilfalse");
    // More than a pipe holds.
    let much = "local ok, out = SysUtils.RunCommand('head', '-c', '3000000', '/dev/zero')\n\
                return tostring(ok) .. #out";
    assert_eq!(eval(much), "true3000000");
    let env = "local a = os.setenv('DC_LUA', 'x y')\n\
               local b = SysUtils.ExpandEnv('<$DC_LUA>')\n\
               local c = os.getenv('DC_LUA')\n\
               local d = os.unsetenv('DC_LUA')\n\
               return a .. b .. c .. d .. tostring(os.getenv('DC_LUA')) .. os.setenv('a=b', 'c')";
    assert_eq!(eval(env), "0<x y>x y0nil-1");
    let names = "local p = SysUtils\n\
                 return table.concat({p.EscapeStr('a b'), p.GetAbsolutePath('../c', '/a/b'),\n\
                 p.GetRelativePath('/a/c', '/a/b'), p.ExtractFileExt('/x/y.tar.gz'),\n\
                 p.ExtractFileDir('/x/y'), p.ExtractFileName('/x/y'), p.PathDelim,\n\
                 tostring(p.MatchesMask('A.TXT', '*.txt')), tostring(p.MatchesMask('A.TXT', '*.txt', 1)),\n\
                 tostring(p.MatchesMaskList('a.c', '*.h,*.c', ','))}, '|')";
    assert_eq!(eval(names), "a\\ b|/a/c|../c|.gz|/x|y|/|true|false|true");
}

/// Temporary names are free, different once used, and gone with the helper.
#[test]
fn temporary_files() {
    let lua = Lua::field(
        8,
        "local a = SysUtils.GetTempName()\n\
         local f = io.open(a, 'w'); f:write('x'); f:close()\n\
         if a == SysUtils.GetTempName() then return 'same' end\n\
         return a",
    );
    let path = PathBuf::from(lua.value("x").unwrap().to_text());
    assert!(path.exists(), "{}", path.display());
    lua.session.shutdown();
    assert!(!path.exists() && !path.parent().unwrap().exists());
}

#[test]
fn text_functions() {
    let body = "\
        local u, out = LazUtf8, {}\n\
        for at, c in u.Next('aä€') do out[#out+1] = at .. c end\n\
        out[#out+1] = u.Pos('€', 'aä€') .. u.Pos('x', 'aä€')\n\
        out[#out+1] = u.Copy('aä€b', 2, 2) .. u.Length('aä€')\n\
        out[#out+1] = u.UpperCase('äß') .. u.LowerCase('Ä')\n\
        out[#out+1] = u.DetectEncoding('abc') .. #u.ConvertEncoding('ä', 'utf8', 'cp1252')\n\
        out[#out+1] = tostring(Char.IsUpper('aÄ', 2)) .. tostring(Char.IsDigit('a'))\n\
        out[#out+1] = Char.GetUnicodeCategory('a') .. select('#', Char.IsLower('', 1))\n\
        return table.concat(out, ' ')";
    assert_eq!(eval(body), "1a 2ä 4€ 30 ä€3 ÄSSä utf81 truefalse 51");
}

#[test]
fn what_needs_the_main_window() {
    let body = "DC.LogWrite('a message'); DC.LogWrite('a problem', 2)\n\
                local ok, err = pcall(DC.ExecuteCommand, 'cm_Delete')\n\
                return tostring(err)";
    let err = eval(body);
    assert!(
        err.contains("DC.ExecuteCommand cannot be used in a content plugin"),
        "{err}"
    );
    assert_eq!(eval("Dialogs.MessageBox('a', 'b', 0); return 'x'"), "");
}

/// The scripts that come with Double Commander, if it is checked out next to
/// this repository.
#[test]
fn upstream_scripts() {
    let scripts =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../doublecmd/plugins/wdx/scripts");
    let load = |name: &str| {
        let source = fs::read_to_string(scripts.join(name)).ok()?;
        Some(Lua::new(&source))
    };
    if let Some(lua) = load("textlinewdx.lua") {
        fs::write(lua.path("a.txt"), "one\ntwo\n").unwrap();
        let control = Control::new();
        let fields = [(0, 0), (1, 0), (2, 0)];
        let values = lua.session.values(&lua.path("a.txt"), &fields, &control);
        assert_eq!(values.unwrap(), [text("one"), text("two"), Value::Empty]);
        let info = lua.session.known_info().unwrap();
        assert_eq!(info.detect, "(EXT=\"TXT\") | (EXT=\"INI\")");
    }
    if let Some(lua) = load("descriptionwdx.lua") {
        fs::write(lua.path("descript.ion"), "\u{feff}a.txt A file\n").unwrap();
        assert_eq!(lua.value("a.txt").unwrap(), text("A file"));
    }
    if let Some(lua) = load("fulltextodtwdx.lua") {
        // Needs a program that may not be there.
        assert!(full_text(&lua, usize::MAX).is_empty());
    }
}
