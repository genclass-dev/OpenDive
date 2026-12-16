// Synthetic input: turns one `Input` gesture into Quartz events and posts them.
// Invariants: every event is created from a private event source and carries `INPUT_TAG` in
// its source user data, so the user-input watch can tell it from real input; planning (building
// the events) is separate from posting, so the plan can be checked without injecting anything;
// the only sleeps are the documented constants below.

use std::time::Duration;

use opendive_core::types::{Input, Key, Mods, MouseButton, PermissionKind, Point};
use opendive_core::{Error, Result};

use crate::ffi::{self, Cf};
use crate::keys::{self, flags_for};

/// Marks every event this backend posts ("OpenDive" in ASCII, shortened to fit).
pub const INPUT_TAG: i64 = 0x4F70_656E_4469_7665;

/// After moving the pointer and before pressing: lets hover-revealed controls and tracking
/// areas see the pointer arrive.
const SETTLE_AFTER_MOVE: Duration = Duration::from_micros(1000);
/// Between press and release: a press and release in the same instant is ignored by some
/// controls that sample the button state.
const HOLD: Duration = Duration::from_micros(2000);
/// Between the clicks of a double or triple click.
const BETWEEN_CLICKS: Duration = Duration::from_micros(2000);
/// After pressing at the start of a drag: the source needs a turn of its event loop to begin
/// tracking before the pointer leaves.
const DRAG_START: Duration = Duration::from_millis(10);
/// Between the intermediate moves of a drag: drag sources only start a drag after several
/// distinct moves, and drop targets must see the pointer over them.
const DRAG_STEP: Duration = Duration::from_millis(4);
/// Before releasing at the end of a drag: the drop target needs to register the hover.
const DRAG_END: Duration = Duration::from_millis(10);
/// Number of intermediate moves in a drag.
const DRAG_STEPS: i32 = 6;
/// After each chunk of typed text, so a slow application keeps the chunks in order.
const BETWEEN_TEXT_CHUNKS: Duration = Duration::from_micros(1000);
/// Most UTF-16 units one keyboard event can carry.
const TEXT_CHUNK_UNITS: usize = 20;

/// One step of a planned gesture.
pub enum Step {
    Post(Cf),
    Wait(Duration),
}

/// Builds and posts tagged events.
pub struct Injector {
    source: Option<Cf>,
}

impl Injector {
    pub fn new() -> Self {
        // SAFETY: creates an event source with its own modifier state, so keys the user is
        // holding do not leak into injected events; tagging it is a local setter.
        let source = unsafe {
            let s = Cf::from_owned(ffi::CGEventSourceCreate(ffi::kCGEventSourceStatePrivate));
            if let Some(s) = &s {
                ffi::CGEventSourceSetUserData(s.as_ptr(), INPUT_TAG);
            }
            s
        };
        Self { source }
    }

    fn source_ptr(&self) -> ffi::CGEventSourceRef {
        self.source
            .as_ref()
            .map(|s| s.as_ptr())
            .unwrap_or(std::ptr::null())
    }

    fn finish(&self, ev: ffi::CGEventRef, flags: u64) -> Result<Cf> {
        let ev = Cf::from_owned(ev)
            .ok_or_else(|| Error::Os("could not create an input event".into()))?;
        // SAFETY: `ev` is a live CGEvent; both setters only write fields of the event.
        unsafe {
            ffi::CGEventSetFlags(ev.as_ptr(), flags);
            ffi::CGEventSetIntegerValueField(ev.as_ptr(), ffi::kCGEventSourceUserData, INPUT_TAG);
        }
        Ok(ev)
    }

    fn mouse(&self, kind: u32, at: Point, button: u32, clicks: i64, flags: u64) -> Result<Cf> {
        let pos = ffi::CGPoint {
            x: at.x as f64,
            y: at.y as f64,
        };
        // SAFETY: creates a mouse event from our source (or the default one when null).
        let ev = self.finish(
            unsafe { ffi::CGEventCreateMouseEvent(self.source_ptr(), kind, pos, button) },
            flags,
        )?;
        if clicks > 0 {
            // SAFETY: `ev` is a live CGEvent.
            unsafe {
                ffi::CGEventSetIntegerValueField(ev.as_ptr(), ffi::kCGMouseEventClickState, clicks)
            };
        }
        Ok(ev)
    }

    fn key(&self, code: u16, down: bool, flags: u64, text: Option<&[u16]>) -> Result<Cf> {
        // SAFETY: creates a keyboard event from our source.
        let ev = self.finish(
            unsafe { ffi::CGEventCreateKeyboardEvent(self.source_ptr(), code, down) },
            flags,
        )?;
        if let Some(units) = text {
            // SAFETY: `units` is a valid UTF-16 buffer of the given length; the event copies it.
            unsafe {
                ffi::CGEventKeyboardSetUnicodeString(ev.as_ptr(), units.len(), units.as_ptr())
            };
        }
        Ok(ev)
    }

    fn key_press(
        &self,
        steps: &mut Vec<Step>,
        code: u16,
        flags: u64,
        text: Option<&[u16]>,
    ) -> Result<()> {
        steps.push(Step::Post(self.key(code, true, flags, text)?));
        steps.push(Step::Post(self.key(code, false, flags, text)?));
        Ok(())
    }

    fn text(&self, steps: &mut Vec<Step>, text: &str) -> Result<()> {
        let mut chunk: Vec<u16> = Vec::with_capacity(TEXT_CHUNK_UNITS);
        let mut buf = [0u16; 2];
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            // Line breaks and tabs are real key presses: a Unicode string carrying them is
            // inserted literally by some applications and ignored by others.
            let special = match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    Some(keys::VK_RETURN)
                }
                '\n' => Some(keys::VK_RETURN),
                '\t' => Some(keys::VK_TAB),
                _ => None,
            };
            if let Some(code) = special {
                self.flush_text(steps, &mut chunk)?;
                self.key_press(steps, code, 0, None)?;
                continue;
            }
            let units = ch.encode_utf16(&mut buf);
            if chunk.len() + units.len() > TEXT_CHUNK_UNITS {
                self.flush_text(steps, &mut chunk)?;
            }
            chunk.extend_from_slice(units);
        }
        self.flush_text(steps, &mut chunk)
    }

    fn flush_text(&self, steps: &mut Vec<Step>, chunk: &mut Vec<u16>) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        if !steps.is_empty() {
            steps.push(Step::Wait(BETWEEN_TEXT_CHUNKS));
        }
        // Virtual key 0 with an explicit string: the string, not the key, is what is typed.
        self.key_press(steps, 0, 0, Some(chunk))?;
        chunk.clear();
        Ok(())
    }

    /// Build the events for one gesture without posting anything.
    pub fn plan(&self, input: &Input) -> Result<Vec<Step>> {
        let mut steps = Vec::new();
        match input {
            Input::Move { to } => {
                steps.push(Step::Post(self.mouse(
                    ffi::kCGEventMouseMoved,
                    *to,
                    ffi::kCGMouseButtonLeft,
                    0,
                    0,
                )?));
            }
            Input::Click {
                at,
                button,
                count,
                mods,
            } => {
                let (down, up, number) = match button {
                    MouseButton::Left => (
                        ffi::kCGEventLeftMouseDown,
                        ffi::kCGEventLeftMouseUp,
                        ffi::kCGMouseButtonLeft,
                    ),
                    MouseButton::Right => (
                        ffi::kCGEventRightMouseDown,
                        ffi::kCGEventRightMouseUp,
                        ffi::kCGMouseButtonRight,
                    ),
                    MouseButton::Middle => (
                        ffi::kCGEventOtherMouseDown,
                        ffi::kCGEventOtherMouseUp,
                        ffi::kCGMouseButtonCenter,
                    ),
                };
                let flags = flags_for(*mods);
                steps.push(Step::Post(self.mouse(
                    ffi::kCGEventMouseMoved,
                    *at,
                    ffi::kCGMouseButtonLeft,
                    0,
                    flags,
                )?));
                steps.push(Step::Wait(SETTLE_AFTER_MOVE));
                let count = (*count).clamp(1, 3) as i64;
                for n in 1..=count {
                    if n > 1 {
                        steps.push(Step::Wait(BETWEEN_CLICKS));
                    }
                    // The click state tells the application this is the n-th click of a
                    // multi-click, whatever the time between the events.
                    steps.push(Step::Post(self.mouse(down, *at, number, n, flags)?));
                    steps.push(Step::Wait(HOLD));
                    steps.push(Step::Post(self.mouse(up, *at, number, n, flags)?));
                }
            }
            Input::Drag { from, to } => {
                let left = ffi::kCGMouseButtonLeft;
                steps.push(Step::Post(self.mouse(
                    ffi::kCGEventMouseMoved,
                    *from,
                    left,
                    0,
                    0,
                )?));
                steps.push(Step::Wait(SETTLE_AFTER_MOVE));
                steps.push(Step::Post(self.mouse(
                    ffi::kCGEventLeftMouseDown,
                    *from,
                    left,
                    1,
                    0,
                )?));
                steps.push(Step::Wait(DRAG_START));
                for i in 1..=DRAG_STEPS {
                    let p = Point::new(
                        from.x + (to.x - from.x) * i / (DRAG_STEPS + 1),
                        from.y + (to.y - from.y) * i / (DRAG_STEPS + 1),
                    );
                    steps.push(Step::Post(self.mouse(
                        ffi::kCGEventLeftMouseDragged,
                        p,
                        left,
                        1,
                        0,
                    )?));
                    steps.push(Step::Wait(DRAG_STEP));
                }
                steps.push(Step::Post(self.mouse(
                    ffi::kCGEventLeftMouseDragged,
                    *to,
                    left,
                    1,
                    0,
                )?));
                steps.push(Step::Wait(DRAG_END));
                steps.push(Step::Post(self.mouse(
                    ffi::kCGEventLeftMouseUp,
                    *to,
                    left,
                    1,
                    0,
                )?));
            }
            Input::Scroll { at, dx, dy } => {
                steps.push(Step::Post(self.mouse(
                    ffi::kCGEventMouseMoved,
                    *at,
                    ffi::kCGMouseButtonLeft,
                    0,
                    0,
                )?));
                // Quartz: a positive wheel value moves the content down or right (towards the
                // start). The core's positive dy scrolls towards the end, so the sign flips.
                // SAFETY: creates a scroll event with two wheels, in lines.
                let ev = self.finish(
                    unsafe {
                        ffi::CGEventCreateScrollWheelEvent2(
                            self.source_ptr(),
                            ffi::kCGScrollEventUnitLine,
                            2,
                            dy.saturating_neg(),
                            dx.saturating_neg(),
                            0,
                        )
                    },
                    0,
                )?;
                // SAFETY: `ev` is a live CGEvent.
                unsafe {
                    ffi::CGEventSetLocation(
                        ev.as_ptr(),
                        ffi::CGPoint {
                            x: at.x as f64,
                            y: at.y as f64,
                        },
                    )
                };
                steps.push(Step::Post(ev));
            }
            Input::KeyPress { key, mods } => match keys::stroke(*key) {
                Some(s) => {
                    let mut flags = flags_for(*mods) | s.extra_flags;
                    if s.shift {
                        flags |= ffi::kCGEventFlagMaskShift;
                    }
                    self.key_press(&mut steps, s.code, flags, None)?;
                }
                None => match key {
                    // A character with no ANSI key can still be typed when no shortcut
                    // modifier is involved.
                    Key::Char(c) if mods.is_empty() || *mods == Mods(Mods::SHIFT) => {
                        let mut tmp = [0u8; 4];
                        self.text(&mut steps, c.encode_utf8(&mut tmp))?;
                    }
                    _ => return Err(Error::Unsupported("this key has no key code on macOS")),
                },
            },
            Input::Text { text } => self.text(&mut steps, text)?,
        }
        Ok(steps)
    }

    /// Post a planned gesture.
    pub fn post(steps: &[Step]) {
        for step in steps {
            match step {
                // SAFETY: `ev` is a live CGEvent; posting copies it into the event stream.
                Step::Post(ev) => unsafe { ffi::CGEventPost(ffi::kCGHIDEventTap, ev.as_ptr()) },
                Step::Wait(d) => std::thread::sleep(*d),
            }
        }
    }

    /// Inject one gesture. Returns after the events are posted.
    pub fn input(&self, input: &Input) -> Result<()> {
        // SAFETY: plain C query; never prompts.
        if !unsafe { ffi::CGPreflightPostEventAccess() } {
            return Err(Error::Permission(PermissionKind::Accessibility));
        }
        let steps = self.plan(input)?;
        Self::post(&steps);
        Ok(())
    }
}

impl Default for Injector {
    fn default() -> Self {
        Self::new()
    }
}

// These tests build events and read their fields back. Nothing is ever posted.
#[cfg(test)]
mod tests {
    use super::*;

    /// The time a planned gesture spends sleeping.
    fn planned_wait(steps: &[Step]) -> Duration {
        steps
            .iter()
            .map(|s| {
                if let Step::Wait(d) = s {
                    *d
                } else {
                    Duration::ZERO
                }
            })
            .sum()
    }

    fn events(steps: &[Step]) -> Vec<&Cf> {
        steps
            .iter()
            .filter_map(|s| if let Step::Post(e) = s { Some(e) } else { None })
            .collect()
    }
    fn kind(e: &Cf) -> u32 {
        unsafe { ffi::CGEventGetType(e.as_ptr()) }
    }
    fn field(e: &Cf, f: u32) -> i64 {
        unsafe { ffi::CGEventGetIntegerValueField(e.as_ptr(), f) }
    }
    fn flags(e: &Cf) -> u64 {
        unsafe { ffi::CGEventGetFlags(e.as_ptr()) }
    }
    fn location(e: &Cf) -> (i32, i32) {
        let p = unsafe { ffi::CGEventGetLocation(e.as_ptr()) };
        (p.x.round() as i32, p.y.round() as i32)
    }
    fn typed(e: &Cf) -> String {
        let mut buf = [0u16; 64];
        let mut len = 0usize;
        unsafe {
            ffi::CGEventKeyboardGetUnicodeString(e.as_ptr(), buf.len(), &mut len, buf.as_mut_ptr())
        };
        String::from_utf16_lossy(&buf[..len])
    }
    const MODS: u64 = ffi::kCGEventFlagMaskShift
        | ffi::kCGEventFlagMaskControl
        | ffi::kCGEventFlagMaskAlternate
        | ffi::kCGEventFlagMaskCommand;

    #[test]
    fn every_event_is_tagged() {
        let inj = Injector::new();
        let inputs = [
            Input::Move {
                to: Point::new(10, 20),
            },
            Input::Click {
                at: Point::new(10, 20),
                button: MouseButton::Left,
                count: 2,
                mods: Mods::NONE,
            },
            Input::Drag {
                from: Point::new(0, 0),
                to: Point::new(70, 70),
            },
            Input::Scroll {
                at: Point::new(5, 5),
                dx: 0,
                dy: 3,
            },
            Input::KeyPress {
                key: Key::Enter,
                mods: Mods::NONE,
            },
            Input::Text {
                text: "hello\nworld".into(),
            },
        ];
        for input in &inputs {
            let steps = inj.plan(input).unwrap();
            assert!(!events(&steps).is_empty());
            for e in events(&steps) {
                assert_eq!(
                    field(e, ffi::kCGEventSourceUserData),
                    INPUT_TAG,
                    "{input:?}"
                );
            }
        }
    }

    #[test]
    fn single_click() {
        let inj = Injector::new();
        let steps = inj
            .plan(&Input::Click {
                at: Point::new(300, 200),
                button: MouseButton::Left,
                count: 1,
                mods: Mods::NONE,
            })
            .unwrap();
        let ev = events(&steps);
        assert_eq!(
            ev.iter().map(|e| kind(e)).collect::<Vec<_>>(),
            vec![
                ffi::kCGEventMouseMoved,
                ffi::kCGEventLeftMouseDown,
                ffi::kCGEventLeftMouseUp
            ]
        );
        for e in &ev {
            assert_eq!(location(e), (300, 200));
            assert_eq!(flags(e) & MODS, 0);
        }
        assert_eq!(field(ev[1], ffi::kCGMouseEventClickState), 1);
        assert_eq!(field(ev[2], ffi::kCGMouseEventClickState), 1);
        // A click must stay fast.
        assert!(planned_wait(&steps) <= Duration::from_millis(10));
    }

    #[test]
    fn double_and_triple_click_states() {
        let inj = Injector::new();
        for count in [2u8, 3] {
            let steps = inj
                .plan(&Input::Click {
                    at: Point::new(1, 1),
                    button: MouseButton::Left,
                    count,
                    mods: Mods::NONE,
                })
                .unwrap();
            let ev = events(&steps);
            let states: Vec<i64> = ev[1..]
                .iter()
                .map(|e| field(e, ffi::kCGMouseEventClickState))
                .collect();
            let want: Vec<i64> = (1..=count as i64).flat_map(|n| [n, n]).collect();
            assert_eq!(states, want);
            assert!(planned_wait(&steps) <= Duration::from_millis(15));
        }
    }

    #[test]
    fn right_and_middle_buttons_and_modifiers() {
        let inj = Injector::new();
        let steps = inj
            .plan(&Input::Click {
                at: Point::new(4, 4),
                button: MouseButton::Right,
                count: 1,
                mods: Mods(Mods::META | Mods::SHIFT),
            })
            .unwrap();
        let ev = events(&steps);
        assert_eq!(kind(ev[1]), ffi::kCGEventRightMouseDown);
        assert_eq!(kind(ev[2]), ffi::kCGEventRightMouseUp);
        assert_eq!(
            flags(ev[1]) & MODS,
            ffi::kCGEventFlagMaskCommand | ffi::kCGEventFlagMaskShift
        );

        let steps = inj
            .plan(&Input::Click {
                at: Point::new(4, 4),
                button: MouseButton::Middle,
                count: 1,
                mods: Mods::NONE,
            })
            .unwrap();
        let ev = events(&steps);
        assert_eq!(kind(ev[1]), ffi::kCGEventOtherMouseDown);
        assert_eq!(field(ev[1], ffi::kCGMouseEventButtonNumber), 2);
    }

    #[test]
    fn drag_moves_in_between() {
        let inj = Injector::new();
        let steps = inj
            .plan(&Input::Drag {
                from: Point::new(100, 100),
                to: Point::new(240, 30),
            })
            .unwrap();
        let ev = events(&steps);
        assert_eq!(kind(ev[0]), ffi::kCGEventMouseMoved);
        assert_eq!(kind(ev[1]), ffi::kCGEventLeftMouseDown);
        assert_eq!(location(ev[1]), (100, 100));
        let drags: Vec<_> = ev
            .iter()
            .filter(|e| kind(e) == ffi::kCGEventLeftMouseDragged)
            .collect();
        assert_eq!(drags.len(), DRAG_STEPS as usize + 1);
        let xs: Vec<i32> = drags.iter().map(|e| location(e).0).collect();
        assert!(xs.windows(2).all(|w| w[1] > w[0]), "{xs:?}");
        assert_eq!(location(drags.last().unwrap()), (240, 30));
        let last = ev.last().unwrap();
        assert_eq!(kind(last), ffi::kCGEventLeftMouseUp);
        assert_eq!(location(last), (240, 30));
    }

    #[test]
    fn scroll_direction_and_place() {
        let inj = Injector::new();
        let steps = inj
            .plan(&Input::Scroll {
                at: Point::new(50, 60),
                dx: 2,
                dy: 5,
            })
            .unwrap();
        let ev = events(&steps);
        assert_eq!(kind(ev[0]), ffi::kCGEventMouseMoved);
        assert_eq!(kind(ev[1]), ffi::kCGEventScrollWheel);
        assert_eq!(location(ev[1]), (50, 60));
        // Scrolling the content towards its end is a negative wheel value.
        assert_eq!(field(ev[1], ffi::kCGScrollWheelEventDeltaAxis1), -5);
        assert_eq!(field(ev[1], ffi::kCGScrollWheelEventDeltaAxis2), -2);
        assert_eq!(planned_wait(&steps), Duration::ZERO);
    }

    #[test]
    fn key_presses() {
        let inj = Injector::new();
        let steps = inj
            .plan(&Input::KeyPress {
                key: Key::Char('c'),
                mods: Mods(Mods::META),
            })
            .unwrap();
        let ev = events(&steps);
        assert_eq!(
            ev.iter().map(|e| kind(e)).collect::<Vec<_>>(),
            vec![ffi::kCGEventKeyDown, ffi::kCGEventKeyUp]
        );
        assert_eq!(field(ev[0], ffi::kCGKeyboardEventKeycode), 0x08);
        assert_eq!(flags(ev[0]) & MODS, ffi::kCGEventFlagMaskCommand);
        assert_eq!(planned_wait(&steps), Duration::ZERO);

        let steps = inj
            .plan(&Input::KeyPress {
                key: Key::Char('?'),
                mods: Mods::NONE,
            })
            .unwrap();
        let ev = events(&steps);
        assert_eq!(field(ev[0], ffi::kCGKeyboardEventKeycode), 0x2C);
        assert_eq!(flags(ev[0]) & MODS, ffi::kCGEventFlagMaskShift);

        let steps = inj
            .plan(&Input::KeyPress {
                key: Key::Escape,
                mods: Mods::NONE,
            })
            .unwrap();
        assert_eq!(field(events(&steps)[0], ffi::kCGKeyboardEventKeycode), 0x35);

        let steps = inj
            .plan(&Input::KeyPress {
                key: Key::Left,
                mods: Mods(Mods::ALT),
            })
            .unwrap();
        let e = events(&steps)[0];
        assert_eq!(field(e, ffi::kCGKeyboardEventKeycode), 0x7B);
        assert_eq!(flags(e) & MODS, ffi::kCGEventFlagMaskAlternate);

        assert!(matches!(
            inj.plan(&Input::KeyPress {
                key: Key::F(24),
                mods: Mods::NONE
            }),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            inj.plan(&Input::KeyPress {
                key: Key::Char('é'),
                mods: Mods(Mods::META)
            }),
            Err(Error::Unsupported(_))
        ));
        // Without a shortcut modifier the character is typed as text instead.
        let steps = inj
            .plan(&Input::KeyPress {
                key: Key::Char('é'),
                mods: Mods::NONE,
            })
            .unwrap();
        assert_eq!(typed(events(&steps)[0]), "é");
    }

    #[test]
    fn text_is_typed_as_unicode_in_chunks() {
        let inj = Injector::new();
        let text = "The quick brown fox jumps over the lazy dog. Ça coûte 5 € — 你好 😀!";
        let steps = inj.plan(&Input::Text { text: text.into() }).unwrap();
        let ev = events(&steps);
        let mut out = String::new();
        for pair in ev.chunks(2) {
            assert_eq!(kind(pair[0]), ffi::kCGEventKeyDown);
            assert_eq!(kind(pair[1]), ffi::kCGEventKeyUp);
            let s = typed(pair[0]);
            assert!(s.encode_utf16().count() <= TEXT_CHUNK_UNITS);
            assert_eq!(flags(pair[0]) & MODS, 0);
            out.push_str(&s);
        }
        assert_eq!(out, text);
        let chunks = ev.len() / 2;
        assert_eq!(
            chunks,
            text.encode_utf16()
                .count()
                .div_ceil(TEXT_CHUNK_UNITS)
                .max(chunks)
        );
        assert!(planned_wait(&steps) <= BETWEEN_TEXT_CHUNKS * chunks as u32);
    }

    #[test]
    fn a_surrogate_pair_is_never_split() {
        let inj = Injector::new();
        // 19 ASCII units, then an emoji that needs two: it must start a new chunk.
        let text = format!("{}😀", "a".repeat(19));
        let steps = inj.plan(&Input::Text { text }).unwrap();
        let ev = events(&steps);
        assert_eq!(ev.len(), 4);
        assert_eq!(typed(ev[0]), "a".repeat(19));
        assert_eq!(typed(ev[2]), "😀");
    }

    #[test]
    fn line_breaks_and_tabs_are_key_presses() {
        let inj = Injector::new();
        let steps = inj
            .plan(&Input::Text {
                text: "ab\r\ncd\te\n".into(),
            })
            .unwrap();
        let ev = events(&steps);
        let downs: Vec<&Cf> = ev
            .iter()
            .copied()
            .filter(|e| kind(e) == ffi::kCGEventKeyDown)
            .collect();
        let seen: Vec<(i64, String)> = downs
            .iter()
            .map(|e| (field(e, ffi::kCGKeyboardEventKeycode), typed(e)))
            .collect();
        assert_eq!(seen[0].1, "ab");
        assert_eq!(seen[1].0, keys::VK_RETURN as i64);
        assert_eq!(seen[2].1, "cd");
        assert_eq!(seen[3].0, keys::VK_TAB as i64);
        assert_eq!(seen[4].1, "e");
        assert_eq!(seen[5].0, keys::VK_RETURN as i64);
        assert_eq!(seen.len(), 6);
    }

    #[test]
    fn empty_text_plans_nothing() {
        let inj = Injector::new();
        assert!(inj
            .plan(&Input::Text {
                text: String::new()
            })
            .unwrap()
            .is_empty());
    }
}
