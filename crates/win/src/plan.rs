// Turns one input gesture into the exact sequence of events to inject, independent of the OS
// call that injects them.
// Invariants: every key or button that is pressed is released in the same plan, modifiers are
// pressed first and released last in reverse order, and a plan never contains coordinates that
// were not normalised over the virtual desktop. Pure, so the sequences are unit-tested on any
// host; `inject.rs` only translates `Ev` into SendInput structures.

use opendive_core::types::{Mods, MouseButton, Point, Rect};

use crate::geom::normalize_abs;
use crate::keys::{mod_keys, text_plan, KeyCode, TextUnit, KEY_ENTER, KEY_SHIFT, KEY_TAB};

/// One event to inject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ev {
    /// Move the pointer to an absolute position, normalised to 0..=65535 over the virtual
    /// desktop.
    Move { nx: i32, ny: i32 },
    /// Press or release a mouse button where the pointer is.
    Button { button: MouseButton, down: bool },
    /// Vertical wheel; positive rotates away from the user (content moves towards its start).
    Wheel { delta: i32 },
    /// Horizontal wheel; positive scrolls to the right.
    HWheel { delta: i32 },
    /// Press or release a physical key.
    Key { code: KeyCode, down: bool },
    /// Press or release a Unicode "packet" key carrying one UTF-16 unit.
    Unicode { unit: u16, down: bool },
}

fn move_to(p: Point, vdesk: Rect) -> Ev {
    let (nx, ny) = normalize_abs(p, vdesk);
    Ev::Move { nx, ny }
}

fn press_mods(out: &mut Vec<Ev>, mods: &[KeyCode]) {
    for &code in mods {
        out.push(Ev::Key { code, down: true });
    }
}

fn release_mods(out: &mut Vec<Ev>, mods: &[KeyCode]) {
    for &code in mods.iter().rev() {
        out.push(Ev::Key { code, down: false });
    }
}

/// The button to inject for a logical button. With "swap primary and secondary buttons" on,
/// the injected left button acts as the secondary one, so the two are exchanged.
pub fn physical_button(button: MouseButton, swapped: bool) -> MouseButton {
    match (button, swapped) {
        (MouseButton::Left, true) => MouseButton::Right,
        (MouseButton::Right, true) => MouseButton::Left,
        (b, _) => b,
    }
}

/// Move the pointer.
pub fn move_plan(to: Point, vdesk: Rect) -> Vec<Ev> {
    vec![move_to(to, vdesk)]
}

/// Click `count` times at `at` with `mods` held. A count of 0 is treated as 1.
pub fn click_plan(
    at: Point,
    button: MouseButton,
    count: u8,
    mods: Mods,
    vdesk: Rect,
    swapped: bool,
) -> Vec<Ev> {
    let mods = mod_keys(mods);
    let button = physical_button(button, swapped);
    let count = count.clamp(1, 5) as usize;
    let mut out = Vec::with_capacity(1 + 2 * count + 2 * mods.len());
    out.push(move_to(at, vdesk));
    press_mods(&mut out, &mods);
    for _ in 0..count {
        out.push(Ev::Button { button, down: true });
        out.push(Ev::Button {
            button,
            down: false,
        });
    }
    release_mods(&mut out, &mods);
    out
}

/// A drag is injected in three parts with pauses between them, because applications decide
/// that a drag has started from the moves they see while the button is down.
pub struct DragPlan {
    /// Move to the start and press.
    pub press: Vec<Ev>,
    /// Moves on the way, one batch each.
    pub moves: Vec<Ev>,
    /// Move to the end and release.
    pub release: Vec<Ev>,
}

pub fn drag_plan(from: Point, to: Point, vdesk: Rect, swapped: bool) -> DragPlan {
    let button = physical_button(MouseButton::Left, swapped);
    let moves = crate::geom::drag_path(from, to, 40, 16)
        .into_iter()
        .map(|p| move_to(p, vdesk))
        .collect();
    DragPlan {
        press: vec![move_to(from, vdesk), Ev::Button { button, down: true }],
        moves,
        release: vec![
            move_to(to, vdesk),
            Ev::Button {
                button,
                down: false,
            },
        ],
    }
}

/// Scroll at `at`. `v_delta` and `h_delta` are already in wheel units with the Windows sign.
pub fn scroll_plan(at: Point, v_delta: i32, h_delta: i32, vdesk: Rect) -> Vec<Ev> {
    let mut out = Vec::with_capacity(3);
    out.push(move_to(at, vdesk));
    if v_delta != 0 {
        out.push(Ev::Wheel { delta: v_delta });
    }
    if h_delta != 0 {
        out.push(Ev::HWheel { delta: h_delta });
    }
    out
}

/// Press and release `code` with `mods` held. `shift` adds Shift when the active layout needs
/// it to produce the character (and `mods` does not already hold it).
pub fn key_plan(code: KeyCode, mods: Mods, shift: bool) -> Vec<Ev> {
    let mut held = mod_keys(mods);
    if shift && !held.contains(&KEY_SHIFT) {
        held.push(KEY_SHIFT);
    }
    let mut out = Vec::with_capacity(2 + 2 * held.len());
    press_mods(&mut out, &held);
    out.push(Ev::Key { code, down: true });
    out.push(Ev::Key { code, down: false });
    release_mods(&mut out, &held);
    out
}

/// Type text as Unicode: each UTF-16 unit is a press and a release (a surrogate pair is two
/// units, in order); line breaks and tabs are the real Enter and Tab keys.
pub fn text_events(text: &str) -> Vec<Ev> {
    let plan = text_plan(text);
    let mut out = Vec::with_capacity(plan.len() * 2);
    for unit in plan {
        match unit {
            TextUnit::Unit(unit) => {
                out.push(Ev::Unicode { unit, down: true });
                out.push(Ev::Unicode { unit, down: false });
            }
            TextUnit::Enter => {
                out.push(Ev::Key {
                    code: KEY_ENTER,
                    down: true,
                });
                out.push(Ev::Key {
                    code: KEY_ENTER,
                    down: false,
                });
            }
            TextUnit::Tab => {
                out.push(Ev::Key {
                    code: KEY_TAB,
                    down: true,
                });
                out.push(Ev::Key {
                    code: KEY_TAB,
                    down: false,
                });
            }
        }
    }
    out
}

/// Split events into batches of at most `max` events without separating a press from the
/// release that follows it.
pub fn batches(events: &[Ev], max: usize) -> Vec<&[Ev]> {
    let max = max.max(2);
    let mut out = Vec::new();
    let mut start = 0;
    while start < events.len() {
        let mut end = (start + max).min(events.len());
        if end < events.len() && (end - start) % 2 == 1 {
            end -= 1;
        }
        out.push(&events[start..end]);
        start = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{named_key, KEY_ALT, KEY_CTRL, KEY_WIN};
    use opendive_core::types::Key;

    const VDESK: Rect = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };

    /// Every press has a later release of the same thing, and nothing is released first.
    fn balanced(events: &[Ev]) -> bool {
        let mut keys: Vec<KeyCode> = Vec::new();
        let mut buttons: Vec<MouseButton> = Vec::new();
        let mut units: Vec<u16> = Vec::new();
        for e in events {
            match *e {
                Ev::Key { code, down: true } => keys.push(code),
                Ev::Key { code, down: false } => match keys.iter().rposition(|k| *k == code) {
                    Some(i) => {
                        keys.remove(i);
                    }
                    None => return false,
                },
                Ev::Button { button, down: true } => buttons.push(button),
                Ev::Button {
                    button,
                    down: false,
                } => match buttons.iter().rposition(|b| *b == button) {
                    Some(i) => {
                        buttons.remove(i);
                    }
                    None => return false,
                },
                Ev::Unicode { unit, down: true } => units.push(unit),
                Ev::Unicode { unit, down: false } => match units.iter().rposition(|u| *u == unit) {
                    Some(i) => {
                        units.remove(i);
                    }
                    None => return false,
                },
                _ => {}
            }
        }
        keys.is_empty() && buttons.is_empty() && units.is_empty()
    }

    #[test]
    fn single_click_moves_then_presses_and_releases() {
        let p = click_plan(
            Point::new(960, 540),
            MouseButton::Left,
            1,
            Mods::NONE,
            VDESK,
            false,
        );
        assert_eq!(p.len(), 3);
        assert!(matches!(p[0], Ev::Move { .. }));
        assert_eq!(
            p[1],
            Ev::Button {
                button: MouseButton::Left,
                down: true
            }
        );
        assert_eq!(
            p[2],
            Ev::Button {
                button: MouseButton::Left,
                down: false
            }
        );
        assert!(balanced(&p));
    }

    #[test]
    fn double_click_is_two_press_release_pairs() {
        let p = click_plan(
            Point::new(10, 10),
            MouseButton::Left,
            2,
            Mods::NONE,
            VDESK,
            false,
        );
        let downs = p
            .iter()
            .filter(|e| matches!(e, Ev::Button { down: true, .. }))
            .count();
        let ups = p
            .iter()
            .filter(|e| matches!(e, Ev::Button { down: false, .. }))
            .count();
        assert_eq!((downs, ups), (2, 2));
        assert!(balanced(&p));
        // A count of zero still clicks once.
        let p0 = click_plan(
            Point::new(10, 10),
            MouseButton::Left,
            0,
            Mods::NONE,
            VDESK,
            false,
        );
        assert_eq!(p0.len(), 3);
    }

    #[test]
    fn click_modifiers_wrap_the_click_and_release_in_reverse() {
        let mods = Mods(Mods::CTRL | Mods::SHIFT);
        let p = click_plan(Point::new(5, 5), MouseButton::Right, 1, mods, VDESK, false);
        assert_eq!(
            p,
            vec![
                p[0],
                Ev::Key {
                    code: KEY_CTRL,
                    down: true
                },
                Ev::Key {
                    code: KEY_SHIFT,
                    down: true
                },
                Ev::Button {
                    button: MouseButton::Right,
                    down: true
                },
                Ev::Button {
                    button: MouseButton::Right,
                    down: false
                },
                Ev::Key {
                    code: KEY_SHIFT,
                    down: false
                },
                Ev::Key {
                    code: KEY_CTRL,
                    down: false
                },
            ]
        );
        assert!(balanced(&p));
    }

    #[test]
    fn swapped_buttons_exchange_left_and_right_only() {
        assert_eq!(physical_button(MouseButton::Left, true), MouseButton::Right);
        assert_eq!(physical_button(MouseButton::Right, true), MouseButton::Left);
        assert_eq!(
            physical_button(MouseButton::Middle, true),
            MouseButton::Middle
        );
        assert_eq!(physical_button(MouseButton::Left, false), MouseButton::Left);
        let p = click_plan(
            Point::new(5, 5),
            MouseButton::Left,
            1,
            Mods::NONE,
            VDESK,
            true,
        );
        assert_eq!(
            p[1],
            Ev::Button {
                button: MouseButton::Right,
                down: true
            }
        );
    }

    #[test]
    fn drag_presses_at_the_start_moves_and_releases_at_the_end() {
        let from = Point::new(100, 100);
        let to = Point::new(700, 500);
        let d = drag_plan(from, to, VDESK, false);
        assert_eq!(
            d.press,
            vec![
                move_to(from, VDESK),
                Ev::Button {
                    button: MouseButton::Left,
                    down: true
                }
            ]
        );
        assert_eq!(
            d.release,
            vec![
                move_to(to, VDESK),
                Ev::Button {
                    button: MouseButton::Left,
                    down: false
                }
            ]
        );
        assert!(d.moves.len() >= 2 && d.moves.len() <= 15);
        assert!(d.moves.iter().all(|e| matches!(e, Ev::Move { .. })));
        let all: Vec<Ev> = d
            .press
            .iter()
            .chain(d.moves.iter())
            .chain(d.release.iter())
            .copied()
            .collect();
        assert!(balanced(&all));
    }

    #[test]
    fn scroll_moves_first_and_skips_zero_axes() {
        let at = Point::new(300, 300);
        assert_eq!(
            scroll_plan(at, -120, 0, VDESK),
            vec![move_to(at, VDESK), Ev::Wheel { delta: -120 }]
        );
        assert_eq!(
            scroll_plan(at, 0, 40, VDESK),
            vec![move_to(at, VDESK), Ev::HWheel { delta: 40 }]
        );
        assert_eq!(scroll_plan(at, 0, 0, VDESK).len(), 1);
    }

    #[test]
    fn key_press_holds_modifiers_around_the_key() {
        let c = crate::keys::us_char_key('c').unwrap().0;
        let p = key_plan(c, Mods(Mods::CTRL), false);
        assert_eq!(
            p,
            vec![
                Ev::Key {
                    code: KEY_CTRL,
                    down: true
                },
                Ev::Key {
                    code: c,
                    down: true
                },
                Ev::Key {
                    code: c,
                    down: false
                },
                Ev::Key {
                    code: KEY_CTRL,
                    down: false
                },
            ]
        );
        let all = key_plan(
            named_key(Key::Tab).unwrap(),
            Mods(Mods::META | Mods::CTRL | Mods::ALT | Mods::SHIFT),
            false,
        );
        assert_eq!(all.len(), 10);
        assert_eq!(
            all[0],
            Ev::Key {
                code: KEY_CTRL,
                down: true
            }
        );
        assert_eq!(
            all[1],
            Ev::Key {
                code: KEY_ALT,
                down: true
            }
        );
        assert_eq!(
            all[3],
            Ev::Key {
                code: KEY_WIN,
                down: true
            }
        );
        assert_eq!(
            all[9],
            Ev::Key {
                code: KEY_CTRL,
                down: false
            }
        );
        assert!(balanced(&all));
    }

    #[test]
    fn layout_shift_is_added_once() {
        let k = crate::keys::us_char_key('a').unwrap().0;
        let p = key_plan(k, Mods::NONE, true);
        assert_eq!(p.len(), 4);
        assert_eq!(
            p[0],
            Ev::Key {
                code: KEY_SHIFT,
                down: true
            }
        );
        assert_eq!(
            p[3],
            Ev::Key {
                code: KEY_SHIFT,
                down: false
            }
        );
        // Shift already held by the caller is not pressed twice.
        assert_eq!(key_plan(k, Mods(Mods::SHIFT), true).len(), 4);
        assert!(balanced(&p));
    }

    #[test]
    fn text_is_unicode_units_with_real_enter_and_tab() {
        let p = text_events("a\n\u{1F600}\t");
        assert_eq!(
            p,
            vec![
                Ev::Unicode {
                    unit: 97,
                    down: true
                },
                Ev::Unicode {
                    unit: 97,
                    down: false
                },
                Ev::Key {
                    code: KEY_ENTER,
                    down: true
                },
                Ev::Key {
                    code: KEY_ENTER,
                    down: false
                },
                Ev::Unicode {
                    unit: 0xD83D,
                    down: true
                },
                Ev::Unicode {
                    unit: 0xD83D,
                    down: false
                },
                Ev::Unicode {
                    unit: 0xDE00,
                    down: true
                },
                Ev::Unicode {
                    unit: 0xDE00,
                    down: false
                },
                Ev::Key {
                    code: KEY_TAB,
                    down: true
                },
                Ev::Key {
                    code: KEY_TAB,
                    down: false
                },
            ]
        );
        assert!(balanced(&p));
        assert!(text_events("").is_empty());
    }

    #[test]
    fn batches_keep_press_and_release_together() {
        let p = text_events("abcdefg");
        assert_eq!(p.len(), 14);
        let b = batches(&p, 5);
        assert!(b
            .iter()
            .all(|chunk| chunk.len() % 2 == 0 && chunk.len() <= 5));
        assert!(b.iter().all(|chunk| balanced(chunk)));
        let total: usize = b.iter().map(|c| c.len()).sum();
        assert_eq!(total, 14);
        assert_eq!(batches(&p, 1000).len(), 1);
        assert!(batches(&[], 10).is_empty());
    }
}
