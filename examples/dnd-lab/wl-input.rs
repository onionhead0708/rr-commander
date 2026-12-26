// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Scripted pointer/keyboard input for a wlroots compositor (Sway), used by
//! `scripts/headless-drag.sh` to drive drag-and-drop tests in a headless
//! session. Creates a virtual pointer (`zwlr_virtual_pointer_v1`) and a
//! virtual keyboard (`zwp_virtual_keyboard_v1`), then reads commands from stdin:
//!
//! ```text
//! move X Y        absolute pointer position in layout coordinates
//! down | up       left button press / release
//! key NAME        press and release a key (xkb keysym name, e.g. Escape)
//! keydown NAME    press and hold a key (modifiers too, e.g. Control_L, Shift_L)
//! keyup NAME      release a held key
//! sleep MS
//! ```
//!
//! Requires `WAYLAND_DISPLAY` to point at the compositor and the output
//! layout size in `WL_INPUT_EXTENT=WxH` (default 1280x800).

use std::{
    io::{BufRead as _, Seek as _, Write as _},
    os::fd::AsFd as _,
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_pointer::ButtonState, wl_registry, wl_seat::WlSeat},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};
use xkbcommon::xkb;

const BTN_LEFT: u32 = 0x110;

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ignore ZwlrVirtualPointerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardV1);

fn main() -> anyhow::Result<()> {
    let (width, height) = std::env::var("WL_INPUT_EXTENT")
        .ok()
        .and_then(|extent| {
            let (w, h) = extent.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1280u32, 800u32));

    let conn = Connection::connect_to_env().context("connect to WAYLAND_DISPLAY")?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=7, ())?;
    let pointer_manager: ZwlrVirtualPointerManagerV1 = globals
        .bind(&qh, 1..=2, ())
        .context("compositor lacks zwlr_virtual_pointer_manager_v1")?;
    let keyboard_manager: ZwpVirtualKeyboardManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .context("compositor lacks zwp_virtual_keyboard_manager_v1")?;
    let pointer = pointer_manager.create_virtual_pointer(Some(&seat), &qh, ());
    let keyboard = keyboard_manager.create_virtual_keyboard(&seat, &qh, ());

    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_names(&context, "", "", "us", "", None, 0)
        .context("compile xkb keymap")?;
    let mut keymap_file = tempfile::tempfile()?;
    let mut keymap_text = keymap
        .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
        .into_bytes();
    keymap_text.push(0);
    keymap_file.write_all(&keymap_text)?;
    keymap_file.rewind()?;
    keyboard.keymap(
        xkb::KEYMAP_FORMAT_TEXT_V1,
        keymap_file.as_fd(),
        keymap_text.len() as u32,
    );
    queue.roundtrip(&mut State)?;

    let mut xkb_state = xkb::State::new(&keymap);
    let mut send_key = |code: u32, pressed: bool, time: u32| {
        keyboard.key(time, code, pressed.into());
        let direction = if pressed {
            xkb::KeyDirection::Down
        } else {
            xkb::KeyDirection::Up
        };
        xkb_state.update_key(xkb::Keycode::new(code + 8), direction);
        keyboard.modifiers(
            xkb_state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            xkb_state.serialize_mods(xkb::STATE_MODS_LATCHED),
            xkb_state.serialize_mods(xkb::STATE_MODS_LOCKED),
            xkb_state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        );
    };

    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u32;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            [] => continue,
            ["move", x, y] => {
                pointer.motion_absolute(now(), x.parse()?, y.parse()?, width, height);
                pointer.frame();
            }
            ["down"] => {
                pointer.button(now(), BTN_LEFT, ButtonState::Pressed);
                pointer.frame();
            }
            ["up"] => {
                pointer.button(now(), BTN_LEFT, ButtonState::Released);
                pointer.frame();
            }
            ["key", name] => {
                let code = keycode(&keymap, name)?;
                send_key(code, true, now());
                queue.roundtrip(&mut State)?;
                send_key(code, false, now());
            }
            ["keydown", name] => send_key(keycode(&keymap, name)?, true, now()),
            ["keyup", name] => send_key(keycode(&keymap, name)?, false, now()),
            ["sleep", ms] => std::thread::sleep(Duration::from_millis(ms.parse()?)),
            _ => bail!("unknown command: {line}"),
        }
        queue.roundtrip(&mut State)?;
    }
    Ok(())
}

/// Evdev keycode (xkb keycode - 8) of the first key producing `name`.
fn keycode(keymap: &xkb::Keymap, name: &str) -> anyhow::Result<u32> {
    let keysym = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    let mut found = None;
    keymap.key_for_each(|keymap, code| {
        if found.is_none() && keymap.key_get_syms_by_level(code, 0, 0).contains(&keysym) {
            found = Some(code.raw());
        }
    });
    found
        .map(|code| code - 8)
        .with_context(|| format!("no key for keysym {name}"))
}
