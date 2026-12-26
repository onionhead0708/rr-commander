// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Key bindings: upstream's default hotkeys (`LoadDefaultHotkeyBindings`,
//! `doublecmd/src/uglobs.pas:1146`) or the user's own (imported from
//! `shortcuts.scf` into our settings), turned into GPUI bindings for the
//! `cm_*` actions; plus the file view's built-in keys.

use std::rc::Rc;

use dc_config::Hotkey;
use gpui::{App, DummyKeyboardMapper, KeyBinding, KeyBindingContextPredicate};

use crate::actions::panel;

/// Key context of the main window.
pub const WORKSPACE: &str = "Workspace";
/// Key context of a file panel (upstream control `Files Panel`).
pub const FILE_PANEL: &str = "FilePanel";
/// The same while a name is typed in its row.
pub const RENAMING: &str = "FilePanelRename";
/// Key context of the folder tree beside the panels.
pub const FOLDER_TREE: &str = "FolderTree";
/// Key context of an open dialog; its keys win over the main window's.
pub const DIALOG: &str = "Dialog";

/// One binding ready for GPUI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// GPUI keystrokes, e.g. `ctrl-shift-f5`; chords separated by spaces.
    pub keystrokes: String,
    /// Action name, e.g. `dc::cm_Copy`.
    pub action: String,
    /// Upstream parameters.
    pub params: Vec<String>,
    /// Key context it applies in.
    pub context: &'static str,
}

/// Converts one upstream shortcut (`Ctrl+Shift+F5`, `Num+`, `Shift+Del`)
/// to a GPUI keystroke. `None` for keys GPUI cannot name.
pub fn parse_shortcut(shortcut: &str) -> Option<String> {
    let mut rest = shortcut.trim();
    let mut modifiers = Vec::new();
    while let Some((head, tail)) = rest.split_once('+') {
        // "Num+" and a bare "+" are keys, not a modifier separator.
        if tail.is_empty() {
            break;
        }
        let modifier = match head.to_ascii_lowercase().as_str() {
            "ctrl" => "ctrl",
            "shift" => "shift",
            "alt" => "alt",
            "cmd" | "meta" | "super" | "win" => {
                if cfg!(target_os = "macos") {
                    "cmd"
                } else {
                    "super"
                }
            }
            _ => break,
        };
        modifiers.push(modifier);
        rest = tail;
    }
    let key = key_name(rest)?;
    let mut out = String::new();
    for modifier in modifiers {
        out.push_str(modifier);
        out.push('-');
    }
    out.push_str(&key);
    Some(out)
}

fn key_name(key: &str) -> Option<String> {
    let lower = key.to_ascii_lowercase();
    let named = match lower.as_str() {
        "del" | "delete" => "delete",
        "ins" | "insert" => "insert",
        "pgup" | "pageup" | "prior" => "pageup",
        "pgdn" | "pagedown" | "next" => "pagedown",
        "enter" | "return" => "enter",
        "esc" | "escape" => "escape",
        "tab" => "tab",
        "space" => "space",
        "backspace" | "bksp" => "backspace",
        "home" => "home",
        "end" => "end",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        // Keypad keys as GPUI names them on Linux (xkb `KP_Add` → `add`).
        "num+" => "add",
        "num-" => "subtract",
        "num*" => "multiply",
        "num/" => "divide",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_owned());
    }
    if let Some(n) = lower.strip_prefix('f')
        && let Ok(n) = n.parse::<u8>()
        && (1..=24).contains(&n)
    {
        return Some(lower);
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_lowercase().to_string()),
        (Some(c), None) if c.is_ascii_punctuation() && c != '-' => Some(c.to_string()),
        // GPUI's keystroke syntax uses '-' as the separator; a final '-' is
        // still read as the key.
        (Some('-'), None) => Some("-".to_owned()),
        _ => None,
    }
}

/// The GPUI bindings for `hotkeys`. Hotkeys of other forms (viewer,
/// editor, …), of commands we don't have, and keys GPUI cannot name are
/// left out; their descriptions come back as the second value.
pub fn bindings(hotkeys: &[Hotkey]) -> (Vec<Binding>, Vec<String>) {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for hotkey in hotkeys {
        if hotkey.form != "Main" {
            continue;
        }
        if !crate::actions::COMMANDS.contains(&hotkey.command.as_str()) {
            skipped.push(format!(
                "{}: {} is not implemented",
                hotkey.shortcuts.join(" "),
                hotkey.command
            ));
            continue;
        }
        let keys: Option<Vec<String>> =
            hotkey.shortcuts.iter().map(|s| parse_shortcut(s)).collect();
        let Some(keys) = keys else {
            skipped.push(format!(
                "{}: key not supported ({})",
                hotkey.shortcuts.join(" "),
                hotkey.command
            ));
            continue;
        };
        let context = if hotkey.controls.is_empty() {
            WORKSPACE
        } else if hotkey.controls.iter().any(|c| c == "Files Panel") {
            FILE_PANEL
        } else {
            // The command line and the tree have none of their own.
            continue;
        };
        out.push(Binding {
            keystrokes: keys.join(" "),
            action: format!("dc::{}", hotkey.command),
            params: hotkey.params.clone(),
            context,
        });
    }
    (out, skipped)
}

/// Installs the bindings for `hotkeys` and the built-in panel keys (after
/// the widgets' own bindings, which stay).
pub fn install(cx: &mut App, hotkeys: &[Hotkey]) {
    cx.bind_keys(builtin_bindings());
    cx.bind_keys(crate::main_menu_bar::bindings());
    let (mut bindings, skipped) = bindings(hotkeys);
    if cfg!(target_os = "macos") {
        // First, so that the user's own keys win.
        bindings.splice(0..0, mac_bindings());
    }
    for line in skipped {
        tracing::debug!("hotkey skipped: {line}");
    }
    let mut keys = Vec::with_capacity(bindings.len());
    for binding in bindings {
        let data = serde_json::json!({ "params": binding.params });
        let action = match cx.build_action(&binding.action, Some(data)) {
            Ok(action) => action,
            Err(err) => {
                tracing::warn!(action = binding.action, "hotkey: {err}");
                continue;
            }
        };
        let predicate = KeyBindingContextPredicate::parse(binding.context)
            .ok()
            .map(Rc::new);
        match KeyBinding::load(
            &binding.keystrokes,
            action,
            predicate,
            false,
            None,
            &DummyKeyboardMapper,
        ) {
            Ok(key) => keys.push(key),
            Err(err) => tracing::warn!(keys = binding.keystrokes, "hotkey: {err}"),
        }
    }
    tracing::debug!(count = keys.len(), "hotkeys bound");
    cx.bind_keys(keys);
}

/// The Command keys of macOS, beside the others, e.g. upstream's Ctrl+C/X/V. Upstream gets
/// them from its Edit menu; they are bound even when the user's imported
/// hotkeys do not have them. Only in the panels: text fields have their own.
fn mac_bindings() -> Vec<Binding> {
    let binding = |keys: &str, command: &str| Binding {
        keystrokes: keys.to_owned(),
        action: format!("dc::{command}"),
        params: Vec::new(),
        context: FILE_PANEL,
    };
    vec![
        binding("cmd-c", "cm_CopyToClipboard"),
        binding("cmd-x", "cm_CutToClipboard"),
        binding("cmd-v", "cm_PasteFromClipboard"),
        // Upstream's `{$IFDEF DARWIN}` defaults (`uglobs.pas:1309`, `:1358`).
        binding("cmd-shift-.", "cm_ShowSysFiles"),
        binding("cmd-,", "cm_Options"),
        binding("cmd-down", "cm_Open"),
        binding("cmd-up", "cm_ChangeDirToParent"),
        binding("cmd-[", "cm_ViewHistoryPrev"),
        binding("cmd-]", "cm_ViewHistoryNext"),
        binding("cmd-w", "cm_CloseTab"),
        binding("cmd-t", "cm_NewTab"),
        binding("cmd-=", "cm_MainFontZoomIn"),
        binding("cmd--", "cm_MainFontZoomOut"),
    ]
}

fn builtin_bindings() -> Vec<KeyBinding> {
    let p = Some(FILE_PANEL);
    let renaming = Some("FilePanelRename > Input");
    let tree = Some(FOLDER_TREE);
    let checks = (1..=9).map(|n| {
        KeyBinding::new(
            &format!("alt-{n}"),
            crate::actions::dialog::ToggleCheck { index: n - 1 },
            Some(DIALOG),
        )
    });
    checks
        .chain([
            // Bound for the dialog, or F2 would rename the file behind it.
            KeyBinding::new("f2", crate::actions::dialog::ToggleOptions, Some(DIALOG)),
            // In the field, before its own keys.
            KeyBinding::new("up", panel::RenamePrevious, renaming),
            KeyBinding::new("down", panel::RenameNext, renaming),
            KeyBinding::new("escape", panel::RenameCancel, renaming),
            KeyBinding::new("up", panel::CursorUp, p),
            KeyBinding::new("down", panel::CursorDown, p),
            KeyBinding::new("pageup", panel::PageUp, p),
            KeyBinding::new("pagedown", panel::PageDown, p),
            KeyBinding::new("home", panel::Home, p),
            KeyBinding::new("end", panel::End, p),
            KeyBinding::new("left", panel::CursorLeft, p),
            KeyBinding::new("right", panel::CursorRight, p),
            KeyBinding::new("shift-up", panel::SelectUp, p),
            KeyBinding::new("shift-down", panel::SelectDown, p),
            KeyBinding::new("shift-left", panel::SelectLeft, p),
            KeyBinding::new("shift-right", panel::SelectRight, p),
            KeyBinding::new("shift-pageup", panel::SelectPageUp, p),
            KeyBinding::new("shift-pagedown", panel::SelectPageDown, p),
            KeyBinding::new("shift-home", panel::SelectHome, p),
            KeyBinding::new("shift-end", panel::SelectEnd, p),
            KeyBinding::new("insert", panel::ToggleSelectDown, p),
            KeyBinding::new("space", panel::ToggleSelect, p),
            KeyBinding::new("enter", panel::Activate, p),
            KeyBinding::new("backspace", panel::Parent, p),
            KeyBinding::new("tab", panel::SwitchPanel, p),
            KeyBinding::new("escape", panel::Cancel, p),
            KeyBinding::new("up", panel::CursorUp, tree),
            KeyBinding::new("down", panel::CursorDown, tree),
            KeyBinding::new("pageup", panel::PageUp, tree),
            KeyBinding::new("pagedown", panel::PageDown, tree),
            KeyBinding::new("home", panel::Home, tree),
            KeyBinding::new("end", panel::End, tree),
            KeyBinding::new("left", panel::CursorLeft, tree),
            KeyBinding::new("right", panel::CursorRight, tree),
            KeyBinding::new("enter", panel::Activate, tree),
            KeyBinding::new("tab", panel::SwitchPanel, tree),
            KeyBinding::new("escape", panel::Cancel, tree),
        ])
        .collect()
}

/// Upstream's default hotkeys for the main window, as of `hkVersion` 73
/// (macOS-only `Cmd` keys left out).
pub fn default_hotkeys() -> Vec<Hotkey> {
    let main = |keys: &str, command: &str, params: &[&str]| Hotkey {
        form: "Main".to_owned(),
        shortcuts: vec![keys.to_owned()],
        command: command.to_owned(),
        params: params.iter().map(|p| (*p).to_owned()).collect(),
        controls: Vec::new(),
    };
    let panel = |keys: &str, command: &str, params: &[&str]| Hotkey {
        controls: vec!["Files Panel".to_owned()],
        ..main(keys, command, params)
    };
    let mut hotkeys = vec![
        main("F1", "cm_HelpIndex", &[]),
        main("F2", "cm_RenameOnly", &[]),
        main("Shift+F6", "cm_RenameOnly", &[]),
        main("F3", "cm_View", &[]),
        main("Shift+F3", "cm_View", &["cursor=1"]),
        main("F4", "cm_Edit", &[]),
        main("F5", "cm_Copy", &[]),
        main("F6", "cm_Rename", &[]),
        main("F7", "cm_MakeDir", &[]),
        main("F8", "cm_Delete", &[]),
        main("Shift+F8", "cm_Delete", &["trashcan=reversesetting"]),
        main("F9", "cm_RunTerm", &[]),
        main("Alt+F8", "cm_ShowCmdLineHistory", &[]),
        main("Ctrl+Down", "cm_ShowCmdLineHistory", &[]),
        main("Ctrl+B", "cm_FlatView", &[]),
        main("Ctrl+D", "cm_DirHotList", &[]),
        main("Ctrl+F", "cm_QuickFilter", &[]),
        main("Ctrl+H", "cm_DirHistory", &[]),
        main("Alt+Down", "cm_DirHistory", &[]),
        main("Ctrl+L", "cm_CalculateSpace", &[]),
        main("Ctrl+M", "cm_MultiRename", &[]),
        main("Ctrl+O", "cm_ToggleFullscreenConsole", &[]),
        main("Ctrl+P", "cm_AddPathToCmdLine", &[]),
        main("Ctrl+Q", "cm_QuickView", &[]),
        // Not in upstream.
        main("Ctrl+Shift+Q", "cm_QuickView", &["window"]),
        main("Ctrl+S", "cm_QuickSearch", &[]),
        main("Ctrl+R", "cm_Refresh", &[]),
        main("Ctrl+T", "cm_NewTab", &[]),
        main("Ctrl+U", "cm_Exchange", &[]),
        main("Ctrl+W", "cm_CloseTab", &[]),
        main("Ctrl+F1", "cm_BriefView", &[]),
        main("Ctrl+F2", "cm_ColumnsView", &[]),
        main("Ctrl+F3", "cm_SortByName", &[]),
        main("Ctrl+F4", "cm_SortByExt", &[]),
        main("Ctrl+F5", "cm_SortByDate", &[]),
        main("Ctrl+F6", "cm_SortBySize", &[]),
        main("Ctrl+Enter", "cm_AddFilenameToCmdLine", &[]),
        main("Ctrl+PgDn", "cm_OpenArchive", &[]),
        main("Ctrl+PgUp", "cm_ChangeDirToParent", &[]),
        main("Ctrl+Alt+Enter", "cm_ShellExecute", &[]),
        main("Ctrl+Shift+A", "cm_ShowTabsList", &[]),
        main("Ctrl+Shift+B", "cm_FlatViewSel", &[]),
        main("Ctrl+Shift+D", "cm_ConfigDirHotList", &[]),
        main("Ctrl+Shift+H", "cm_HorizontalFilePanels", &[]),
        main("Ctrl+Shift+X", "cm_CopyNamesToClip", &[]),
        main("Ctrl+Shift+F1", "cm_ThumbnailsView", &[]),
        main("Ctrl+Shift+Enter", "cm_AddPathAndFilenameToCmdLine", &[]),
        main("Ctrl+Shift+Tab", "cm_PrevTab", &[]),
        main("Ctrl+Shift+F7", "cm_AddNewSearch", &[]),
        main("Ctrl+Shift+F8", "cm_TreeView", &[]),
        main("Ctrl+Tab", "cm_NextTab", &[]),
        main("Ctrl+Up", "cm_OpenDirInNewTab", &[]),
        main("Ctrl+\\", "cm_ChangeDirToRoot", &[]),
        main("Ctrl+.", "cm_ShowSysFiles", &[]),
        main("Shift+F2", "cm_FocusCmdLine", &[]),
        main("Shift+F4", "cm_EditNew", &[]),
        main("Shift+F5", "cm_CopySamePanel", &[]),
        main("Shift+F10", "cm_ContextMenu", &[]),
        main("Shift+F12", "cm_DoAnyCmCommand", &[]),
        main("Shift+Tab", "cm_FocusTreeView", &[]),
        main("Alt+V", "cm_OperationsViewer", &[]),
        main("Alt+X", "cm_Exit", &[]),
        main("Alt+Z", "cm_TargetEqualSource", &[]),
        main("Alt+F1", "cm_LeftOpenDrives", &[]),
        main("Alt+F2", "cm_RightOpenDrives", &[]),
        main("Alt+F5", "cm_PackFiles", &[]),
        main("Alt+F7", "cm_Search", &[]),
        main("Alt+F9", "cm_ExtractFiles", &[]),
        main("Alt+Del", "cm_Wipe", &[]),
        main("Alt+Enter", "cm_FileProperties", &[]),
        main("Alt+Left", "cm_ViewHistoryPrev", &[]),
        main("Alt+Right", "cm_ViewHistoryNext", &[]),
        main("Alt+Shift+Enter", "cm_CountDirContent", &[]),
        main("Alt+Shift+F9", "cm_TestArchive", &[]),
        panel("Del", "cm_Delete", &[]),
        panel("Shift+Del", "cm_Delete", &["trashcan=reversesetting"]),
        panel("Ctrl+A", "cm_MarkMarkAll", &[]),
        panel("Ctrl+Num+", "cm_MarkMarkAll", &[]),
        panel("Num+", "cm_MarkPlus", &[]),
        panel("Shift+Num+", "cm_MarkCurrentExtension", &[]),
        panel("Ctrl+Num-", "cm_MarkUnmarkAll", &[]),
        panel("Num-", "cm_MarkMinus", &[]),
        panel("Shift+Num-", "cm_UnmarkCurrentExtension", &[]),
        panel("Num*", "cm_MarkInvert", &[]),
        panel("Ctrl+Z", "cm_EditComment", &[]),
        panel("Ctrl+Shift+Home", "cm_ChangeDirToHome", &[]),
        panel("Ctrl+Left", "cm_TransferLeft", &[]),
        panel("Ctrl+Right", "cm_TransferRight", &[]),
        panel("Ctrl+Shift+C", "cm_CopyFullNamesToClip", &[]),
        panel("Ctrl+C", "cm_CopyToClipboard", &[]),
        panel("Ctrl+V", "cm_PasteFromClipboard", &[]),
        panel("Ctrl+X", "cm_CutToClipboard", &[]),
    ];
    for n in 1..=9 {
        let index = format!("index={n}");
        hotkeys.push(main(
            &format!("Alt+{n}"),
            "cm_ActivateTabByIndex",
            &[&index],
        ));
        hotkeys.push(main(&format!("Ctrl+{n}"), "cm_OpenDriveByIndex", &[&index]));
    }
    hotkeys.push(main("Alt+0", "cm_ActivateTabByIndex", &["index=-1"]));
    hotkeys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts() {
        assert_eq!(parse_shortcut("F5").as_deref(), Some("f5"));
        assert_eq!(
            parse_shortcut("Ctrl+Shift+F5").as_deref(),
            Some("ctrl-shift-f5")
        );
        assert_eq!(parse_shortcut("Shift+Del").as_deref(), Some("shift-delete"));
        assert_eq!(parse_shortcut("Num+").as_deref(), Some("add"));
        assert_eq!(parse_shortcut("Ctrl+Num+").as_deref(), Some("ctrl-add"));
        assert_eq!(
            parse_shortcut("Ctrl+PgDn").as_deref(),
            Some("ctrl-pagedown")
        );
        assert_eq!(parse_shortcut("Ctrl+\\").as_deref(), Some("ctrl-\\"));
        assert_eq!(parse_shortcut("Ctrl+.").as_deref(), Some("ctrl-."));
        assert_eq!(parse_shortcut("Alt+X").as_deref(), Some("alt-x"));
        assert_eq!(parse_shortcut("Ctrl+Mystery"), None);
    }

    #[test]
    fn every_default_key_parses_and_gpui_accepts_it() {
        for hotkey in default_hotkeys() {
            for shortcut in &hotkey.shortcuts {
                let keys = parse_shortcut(shortcut)
                    .unwrap_or_else(|| panic!("{shortcut} ({})", hotkey.command));
                gpui::Keystroke::parse(&keys).unwrap_or_else(|e| panic!("{keys}: {e}"));
            }
        }
    }

    #[test]
    fn bindings_keep_params_and_contexts() {
        let (bindings, skipped) = bindings(&default_hotkeys());
        let delete: Vec<_> = bindings
            .iter()
            .filter(|b| b.action == "dc::cm_Delete")
            .map(|b| (b.keystrokes.as_str(), b.params.clone(), b.context))
            .collect();
        assert_eq!(
            delete,
            [
                ("f8", vec![], WORKSPACE),
                (
                    "shift-f8",
                    vec!["trashcan=reversesetting".to_owned()],
                    WORKSPACE
                ),
                ("delete", vec![], FILE_PANEL),
                (
                    "shift-delete",
                    vec!["trashcan=reversesetting".to_owned()],
                    FILE_PANEL
                ),
            ]
        );
        assert!(skipped.iter().any(|s| s.contains("cm_HelpIndex")));
    }
}
