// Key tables for SendInput: virtual-key codes, set-1 scan codes and extended-key flags for the
// core's layout-independent keys, the US fallback for printable characters, and the plan for
// typing text as Unicode.
// Invariants: pure (no OS calls) so it is unit-tested on any host; the virtual-key numbers are
// compared against the `windows` crate's constants at compile time in `inject.rs`.

use opendive_core::types::{Key, Mods};

/// One physical key as SendInput needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyCode {
    /// Virtual-key code.
    pub vk: u16,
    /// Set-1 make code, without the 0xE0 prefix.
    pub scan: u16,
    /// True when the key carries the 0xE0 prefix (`KEYEVENTF_EXTENDEDKEY`).
    pub extended: bool,
}

const fn kc(vk: u16, scan: u16, extended: bool) -> KeyCode {
    KeyCode { vk, scan, extended }
}

pub const VK_BACK: u16 = 0x08;
pub const VK_TAB: u16 = 0x09;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_SPACE: u16 = 0x20;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_LMENU: u16 = 0xA4;
pub const VK_LWIN: u16 = 0x5B;

pub const KEY_ENTER: KeyCode = kc(VK_RETURN, 0x1C, false);
pub const KEY_TAB: KeyCode = kc(VK_TAB, 0x0F, false);
pub const KEY_SHIFT: KeyCode = kc(VK_LSHIFT, 0x2A, false);
pub const KEY_CTRL: KeyCode = kc(VK_LCONTROL, 0x1D, false);
pub const KEY_ALT: KeyCode = kc(VK_LMENU, 0x38, false);
pub const KEY_WIN: KeyCode = kc(VK_LWIN, 0x5B, true);

/// The key code of a named (non-character) key. `None` for `Key::Char` and for function keys
/// outside F1 to F24.
pub fn named_key(key: Key) -> Option<KeyCode> {
    Some(match key {
        Key::Char(_) => return None,
        Key::Enter => KEY_ENTER,
        Key::Tab => KEY_TAB,
        Key::Escape => kc(VK_ESCAPE, 0x01, false),
        Key::Backspace => kc(VK_BACK, 0x0E, false),
        Key::Delete => kc(0x2E, 0x53, true),
        Key::Space => kc(VK_SPACE, 0x39, false),
        Key::Up => kc(0x26, 0x48, true),
        Key::Down => kc(0x28, 0x50, true),
        Key::Left => kc(0x25, 0x4B, true),
        Key::Right => kc(0x27, 0x4D, true),
        Key::Home => kc(0x24, 0x47, true),
        Key::End => kc(0x23, 0x4F, true),
        Key::PageUp => kc(0x21, 0x49, true),
        Key::PageDown => kc(0x22, 0x51, true),
        Key::F(n) => {
            let scan = match n {
                1..=10 => 0x3B + (n as u16 - 1),
                11 => 0x57,
                12 => 0x58,
                13..=23 => 0x64 + (n as u16 - 13),
                24 => 0x76,
                _ => return None,
            };
            kc(0x70 + (n as u16 - 1), scan, false)
        }
    })
}

/// Modifier keys to hold for `mods`, in press order (release in reverse).
pub fn mod_keys(mods: Mods) -> Vec<KeyCode> {
    let mut out = Vec::with_capacity(4);
    if mods.has(Mods::CTRL) {
        out.push(KEY_CTRL);
    }
    if mods.has(Mods::ALT) {
        out.push(KEY_ALT);
    }
    if mods.has(Mods::SHIFT) {
        out.push(KEY_SHIFT);
    }
    if mods.has(Mods::META) {
        out.push(KEY_WIN);
    }
    out
}

/// The key that types `c` on a US keyboard, and whether Shift is needed. Used when the active
/// layout cannot produce the character (for example Ctrl+C on a Cyrillic layout).
pub fn us_char_key(c: char) -> Option<(KeyCode, bool)> {
    const LETTER_SCAN: [u16; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
        0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    if c.is_ascii_alphabetic() {
        let i = (c.to_ascii_lowercase() as u8 - b'a') as usize;
        return Some((
            kc(0x41 + i as u16, LETTER_SCAN[i], false),
            c.is_ascii_uppercase(),
        ));
    }
    if c.is_ascii_digit() {
        let d = (c as u8 - b'0') as u16;
        let scan = if d == 0 { 0x0B } else { 0x01 + d };
        return Some((kc(0x30 + d, scan, false), false));
    }
    if c == ' ' {
        return Some((kc(VK_SPACE, 0x39, false), false));
    }
    // (unshifted, shifted, virtual key, scan code)
    const PUNCT: [(char, char, u16, u16); 21] = [
        ('1', '!', 0x31, 0x02),
        ('2', '@', 0x32, 0x03),
        ('3', '#', 0x33, 0x04),
        ('4', '$', 0x34, 0x05),
        ('5', '%', 0x35, 0x06),
        ('6', '^', 0x36, 0x07),
        ('7', '&', 0x37, 0x08),
        ('8', '*', 0x38, 0x09),
        ('9', '(', 0x39, 0x0A),
        ('0', ')', 0x30, 0x0B),
        ('-', '_', 0xBD, 0x0C),
        ('=', '+', 0xBB, 0x0D),
        ('[', '{', 0xDB, 0x1A),
        (']', '}', 0xDD, 0x1B),
        ('\\', '|', 0xDC, 0x2B),
        (';', ':', 0xBA, 0x27),
        ('\'', '"', 0xDE, 0x28),
        ('`', '~', 0xC0, 0x29),
        (',', '<', 0xBC, 0x33),
        ('.', '>', 0xBE, 0x34),
        ('/', '?', 0xBF, 0x35),
    ];
    for (plain, shifted, vk, scan) in PUNCT {
        if c == plain {
            return Some((kc(vk, scan, false), false));
        }
        if c == shifted {
            return Some((kc(vk, scan, false), true));
        }
    }
    None
}

/// One step of typing text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextUnit {
    /// One UTF-16 code unit sent with `KEYEVENTF_UNICODE` (a surrogate pair is two of these).
    Unit(u16),
    /// A line break, sent as the Enter key so every application treats it as one.
    Enter,
    /// A tab, sent as the Tab key.
    Tab,
}

/// Break text into the steps to type it. "\r\n", "\n" and "\r" each become one Enter; other
/// control characters are dropped because they are not typed text.
pub fn text_plan(text: &str) -> Vec<TextUnit> {
    let mut out = Vec::with_capacity(text.len());
    let mut buf = [0u16; 2];
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(TextUnit::Enter);
            }
            '\n' => out.push(TextUnit::Enter),
            '\t' => out.push(TextUnit::Tab),
            c if c.is_control() => {}
            c => {
                for u in c.encode_utf16(&mut buf) {
                    out.push(TextUnit::Unit(*u));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_keys_are_extended_and_others_are_not() {
        for k in [
            Key::Up,
            Key::Down,
            Key::Left,
            Key::Right,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
            Key::Delete,
        ] {
            assert!(named_key(k).unwrap().extended, "{k:?}");
        }
        for k in [
            Key::Enter,
            Key::Tab,
            Key::Escape,
            Key::Backspace,
            Key::Space,
            Key::F(5),
        ] {
            assert!(!named_key(k).unwrap().extended, "{k:?}");
        }
    }

    #[test]
    fn named_keys_have_the_documented_codes() {
        assert_eq!(named_key(Key::Enter), Some(kc(0x0D, 0x1C, false)));
        assert_eq!(named_key(Key::Escape), Some(kc(0x1B, 0x01, false)));
        assert_eq!(named_key(Key::Left), Some(kc(0x25, 0x4B, true)));
        assert_eq!(named_key(Key::Delete), Some(kc(0x2E, 0x53, true)));
        assert_eq!(named_key(Key::Char('a')), None);
    }

    #[test]
    fn function_keys_cover_f1_to_f24() {
        assert_eq!(named_key(Key::F(1)), Some(kc(0x70, 0x3B, false)));
        assert_eq!(named_key(Key::F(10)), Some(kc(0x79, 0x44, false)));
        assert_eq!(named_key(Key::F(11)), Some(kc(0x7A, 0x57, false)));
        assert_eq!(named_key(Key::F(12)), Some(kc(0x7B, 0x58, false)));
        assert_eq!(named_key(Key::F(13)), Some(kc(0x7C, 0x64, false)));
        assert_eq!(named_key(Key::F(24)), Some(kc(0x87, 0x76, false)));
        assert_eq!(named_key(Key::F(0)), None);
        assert_eq!(named_key(Key::F(25)), None);
    }

    #[test]
    fn modifiers_press_in_a_fixed_order_and_meta_is_the_windows_key() {
        let all = Mods(Mods::META | Mods::CTRL | Mods::ALT | Mods::SHIFT);
        assert_eq!(mod_keys(all), vec![KEY_CTRL, KEY_ALT, KEY_SHIFT, KEY_WIN]);
        assert_eq!(mod_keys(Mods(Mods::META)), vec![KEY_WIN]);
        assert!(mod_keys(Mods(Mods::META))[0].extended);
        assert!(mod_keys(Mods::NONE).is_empty());
    }

    #[test]
    fn us_letters_digits_and_punctuation() {
        assert_eq!(us_char_key('c'), Some((kc(0x43, 0x2E, false), false)));
        assert_eq!(us_char_key('C'), Some((kc(0x43, 0x2E, false), true)));
        assert_eq!(us_char_key('q'), Some((kc(0x51, 0x10, false), false)));
        assert_eq!(us_char_key('m'), Some((kc(0x4D, 0x32, false), false)));
        assert_eq!(us_char_key('1'), Some((kc(0x31, 0x02, false), false)));
        assert_eq!(us_char_key('0'), Some((kc(0x30, 0x0B, false), false)));
        assert_eq!(us_char_key('!'), Some((kc(0x31, 0x02, false), true)));
        assert_eq!(us_char_key('/'), Some((kc(0xBF, 0x35, false), false)));
        assert_eq!(us_char_key('?'), Some((kc(0xBF, 0x35, false), true)));
        assert_eq!(us_char_key('+'), Some((kc(0xBB, 0x0D, false), true)));
        assert_eq!(us_char_key('é'), None);
        assert_eq!(us_char_key('\n'), None);
    }

    #[test]
    fn every_us_letter_has_a_distinct_scan_code() {
        let mut seen = std::collections::HashSet::new();
        for c in 'a'..='z' {
            let (k, shift) = us_char_key(c).unwrap();
            assert!(!shift);
            assert_eq!(k.vk, c.to_ascii_uppercase() as u16);
            assert!(seen.insert(k.scan), "duplicate scan code for {c}");
        }
        assert_eq!(seen.len(), 26);
    }

    #[test]
    fn text_plan_handles_line_breaks_tabs_and_control_characters() {
        use TextUnit::*;
        assert_eq!(
            text_plan("a\r\nb\nc\rd"),
            vec![Unit(97), Enter, Unit(98), Enter, Unit(99), Enter, Unit(100)]
        );
        assert_eq!(text_plan("x\ty"), vec![Unit(120), Tab, Unit(121)]);
        assert_eq!(text_plan("a\u{0}\u{7}b"), vec![Unit(97), Unit(98)]);
        assert!(text_plan("").is_empty());
    }

    #[test]
    fn text_plan_splits_astral_characters_into_surrogate_pairs() {
        use TextUnit::*;
        // U+1F600 is D83D DE00 in UTF-16.
        assert_eq!(text_plan("\u{1F600}"), vec![Unit(0xD83D), Unit(0xDE00)]);
        assert_eq!(text_plan("é漢"), vec![Unit(0xE9), Unit(0x6F22)]);
    }
}
