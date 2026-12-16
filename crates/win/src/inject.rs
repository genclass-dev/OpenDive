// Injects input with SendInput.
// Invariants: every event carries `tag::MAGIC` in dwExtraInfo so the input watch ignores it;
// mouse positions are absolute and normalised over the whole virtual desktop; a gesture is one
// SendInput batch (a drag is a few batches with pauses), so the user's own input cannot land in
// the middle of it; if a batch is only partly accepted, everything it pressed is released.

use std::time::Duration;

use opendive_core::types::{Input, Key, Mods, MouseButton};
use opendive_core::{Error, Result};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, MapVirtualKeyExW, SendInput, VkKeyScanExW, INPUT, INPUT_0, INPUT_KEYBOARD,
    INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_BACK, VK_ESCAPE, VK_LCONTROL,
    VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RETURN, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SystemParametersInfoW, SM_SWAPBUTTON, SPI_GETWHEELSCROLLCHARS,
    SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use crate::geom::wheel_delta;
use crate::keys::{self, KeyCode};
use crate::plan::{self, Ev};
use crate::sys;
use crate::tag::MAGIC;

// The pure key table uses plain numbers; make sure they are the numbers the bindings use.
const _: () = {
    assert!(VK_BACK.0 == keys::VK_BACK);
    assert!(VK_TAB.0 == keys::VK_TAB);
    assert!(VK_RETURN.0 == keys::VK_RETURN);
    assert!(VK_ESCAPE.0 == keys::VK_ESCAPE);
    assert!(VK_SPACE.0 == keys::VK_SPACE);
    assert!(VK_LSHIFT.0 == keys::VK_LSHIFT);
    assert!(VK_LCONTROL.0 == keys::VK_LCONTROL);
    assert!(VK_LMENU.0 == keys::VK_LMENU);
    assert!(VK_LWIN.0 == keys::VK_LWIN);
};

/// Most events in one SendInput call when typing long text.
const TEXT_BATCH: usize = 1000;
/// Pause after pressing and before releasing in a drag.
const DRAG_EDGE_PAUSE: Duration = Duration::from_millis(30);
/// Pause between the moves of a drag.
const DRAG_STEP_PAUSE: Duration = Duration::from_millis(8);

/// Inject one gesture. Returns after the events are in the system's input queue.
pub(crate) fn input(input: &Input) -> Result<()> {
    let vdesk = sys::virtual_desktop();
    // SAFETY: reads a system metric.
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    match input {
        Input::Move { to } => send(&plan::move_plan(*to, vdesk)),
        Input::Click {
            at,
            button,
            count,
            mods,
        } => send(&plan::click_plan(
            *at, *button, *count, *mods, vdesk, swapped,
        )),
        Input::Drag { from, to } => {
            let drag = plan::drag_plan(*from, *to, vdesk, swapped);
            send(&drag.press)?;
            let result = (|| {
                std::thread::sleep(DRAG_EDGE_PAUSE);
                for step in &drag.moves {
                    send(std::slice::from_ref(step))?;
                    std::thread::sleep(DRAG_STEP_PAUSE);
                }
                // Arrive first, let the target see the pointer, then let go.
                send(&drag.release[..1])?;
                std::thread::sleep(DRAG_EDGE_PAUSE);
                send(&drag.release[1..])
            })();
            if result.is_err() {
                // Never leave the button held.
                let _ = send(&drag.release[1..]);
            }
            result
        }
        Input::Scroll { at, dx, dy } => {
            // Positive dy means "towards the end", which is a negative wheel rotation.
            let v = -wheel_delta(*dy, scroll_setting(SPI_GETWHEELSCROLLLINES));
            let h = wheel_delta(*dx, scroll_setting(SPI_GETWHEELSCROLLCHARS));
            send(&plan::scroll_plan(*at, v, h, vdesk))
        }
        Input::KeyPress { key, mods } => key_press(*key, *mods),
        Input::Text { text } => type_text(text),
    }
}

/// Tap the Alt key. Used before asking for the foreground, which Windows only grants to a
/// process that has just produced input.
pub(crate) fn tap_alt() {
    let _ = send(&[
        Ev::Key {
            code: keys::KEY_ALT,
            down: true,
        },
        Ev::Key {
            code: keys::KEY_ALT,
            down: false,
        },
    ]);
}

fn type_text(text: &str) -> Result<()> {
    let events = plan::text_events(text);
    let chunks = plan::batches(&events, TEXT_BATCH);
    let last = chunks.len().saturating_sub(1);
    for (i, chunk) in chunks.into_iter().enumerate() {
        send(chunk)?;
        if i != last {
            // Let the target drain its queue before the next thousand events.
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    Ok(())
}

fn key_press(key: Key, mods: Mods) -> Result<()> {
    if let Some(code) = keys::named_key(key) {
        return send(&plan::key_plan(code, mods, false));
    }
    let Key::Char(c) = key else {
        return Err(Error::Unsupported("no such key on Windows"));
    };
    let command = mods.has(Mods::CTRL) || mods.has(Mods::ALT) || mods.has(Mods::META);
    // First choice: the key that produces this character on the layout the foreground
    // application is using.
    if let Some((code, shift)) = layout_key(c) {
        return send(&plan::key_plan(code, mods, shift));
    }
    if command {
        // A shortcut on a layout without this letter (Ctrl+C on a Cyrillic layout): use the
        // key where the letter sits on a US keyboard, which is what applications match on.
        return match keys::us_char_key(c) {
            Some((code, shift)) => send(&plan::key_plan(code, mods, shift)),
            None => Err(Error::Unsupported(
                "this character has no key for a shortcut",
            )),
        };
    }
    // Just a character the layout cannot type: send it as Unicode.
    let mut buf = [0u8; 4];
    type_text(c.encode_utf8(&mut buf))
}

/// The key (and whether Shift is needed) that types `c` on the foreground window's keyboard
/// layout. `None` when the layout cannot type it with at most Shift.
fn layout_key(c: char) -> Option<(KeyCode, bool)> {
    let mut buf = [0u16; 2];
    let units = c.encode_utf16(&mut buf);
    if units.len() != 1 {
        return None;
    }
    let tid = sys::foreground()
        .map(|h| sys::window_pid_tid(h).1)
        .unwrap_or(0);
    // SAFETY: plain keyboard-layout queries.
    unsafe {
        let layout = GetKeyboardLayout(tid);
        let r = VkKeyScanExW(units[0], layout);
        if r == -1 {
            return None;
        }
        let vk = (r as u16) & 0x00FF;
        let state = ((r as u16) >> 8) as u8;
        // Bit 0 is Shift; Ctrl or Alt (AltGr characters) are not a plain key press.
        if state & !1 != 0 || vk == 0 {
            return None;
        }
        let scan = MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_VSC, Some(layout)) as u16;
        Some((
            KeyCode {
                vk,
                scan,
                extended: false,
            },
            state & 1 != 0,
        ))
    }
}

/// Lines (or characters) scrolled per wheel notch, 3 when the setting cannot be read.
fn scroll_setting(
    action: windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_ACTION,
) -> u32 {
    let mut value = 3u32;
    // SAFETY: the action writes one u32 to the pointer passed.
    let ok = unsafe {
        SystemParametersInfoW(
            action,
            0,
            Some(&mut value as *mut u32 as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    if ok {
        value
    } else {
        3
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MAGIC,
            },
        },
    }
}

fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MAGIC,
            },
        },
    }
}

fn to_input(ev: Ev) -> INPUT {
    match ev {
        Ev::Move { nx, ny } => mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            nx,
            ny,
            0,
        ),
        Ev::Button { button, down } => {
            let flags = match (button, down) {
                (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
                (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
                (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
                (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
            };
            mouse(flags, 0, 0, 0)
        }
        Ev::Wheel { delta } => mouse(MOUSEEVENTF_WHEEL, 0, 0, delta),
        Ev::HWheel { delta } => mouse(MOUSEEVENTF_HWHEEL, 0, 0, delta),
        Ev::Key { code, down } => {
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if code.extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            keyboard(code.vk, code.scan, flags)
        }
        Ev::Unicode { unit, down } => {
            let mut flags = KEYEVENTF_UNICODE;
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            keyboard(0, unit, flags)
        }
    }
}

/// Post one batch. On a partial insert, release whatever the accepted part pressed.
fn send(events: &[Ev]) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let inputs: Vec<INPUT> = events.iter().copied().map(to_input).collect();
    // SAFETY: the slice and the structure size passed describe the same memory.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
    if sent == inputs.len() {
        return Ok(());
    }
    // What the accepted part pressed and did not release itself.
    let mut held: Vec<Ev> = Vec::new();
    for ev in &events[..sent.min(events.len())] {
        match *ev {
            Ev::Key { code, down: true } => held.push(Ev::Key { code, down: false }),
            Ev::Button { button, down: true } => held.push(Ev::Button {
                button,
                down: false,
            }),
            Ev::Key { down: false, .. } | Ev::Button { down: false, .. } => {
                if let Some(i) = held.iter().rposition(|h| h == ev) {
                    held.remove(i);
                }
            }
            _ => {}
        }
    }
    let releases: Vec<INPUT> = held.into_iter().rev().map(to_input).collect();
    if !releases.is_empty() {
        // SAFETY: as above.
        unsafe { SendInput(&releases, std::mem::size_of::<INPUT>() as i32) };
    }
    Err(Error::Os(format!(
        "the system accepted {sent} of {} input events; input is blocked, possibly by a window \
         that runs with higher privileges",
        inputs.len()
    )))
}
