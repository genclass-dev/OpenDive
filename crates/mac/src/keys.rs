// Virtual key codes for the core's layout-independent `Key`, plus modifier flag conversion.
// Invariants: pure tables, no OS calls. Character keys use the ANSI (US) positions, as the
// macOS virtual key codes are positional; text that must be layout-independent goes through
// `Input::Text`, which types Unicode strings instead.

use opendive_core::types::{Key, Mods};

use crate::ffi::{
    kCGEventFlagMaskAlternate, kCGEventFlagMaskCommand, kCGEventFlagMaskControl,
    kCGEventFlagMaskNumericPad, kCGEventFlagMaskSecondaryFn, kCGEventFlagMaskShift,
};

pub const VK_RETURN: u16 = 0x24;
pub const VK_TAB: u16 = 0x30;
pub const VK_SPACE: u16 = 0x31;
pub const VK_BACKSPACE: u16 = 0x33;
pub const VK_ESCAPE: u16 = 0x35;
pub const VK_FORWARD_DELETE: u16 = 0x75;
pub const VK_HOME: u16 = 0x73;
pub const VK_END: u16 = 0x77;
pub const VK_PAGE_UP: u16 = 0x74;
pub const VK_PAGE_DOWN: u16 = 0x79;
pub const VK_LEFT: u16 = 0x7B;
pub const VK_RIGHT: u16 = 0x7C;
pub const VK_DOWN: u16 = 0x7D;
pub const VK_UP: u16 = 0x7E;

/// How to press one key: its virtual key code, whether Shift must be held to produce the
/// character, and the device flags a real keyboard sets for that key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    pub code: u16,
    pub shift: bool,
    pub extra_flags: u64,
}

const fn plain(code: u16) -> Stroke {
    Stroke {
        code,
        shift: false,
        extra_flags: 0,
    }
}

const fn func(code: u16) -> Stroke {
    Stroke {
        code,
        shift: false,
        extra_flags: kCGEventFlagMaskSecondaryFn,
    }
}

const fn arrow(code: u16) -> Stroke {
    Stroke {
        code,
        shift: false,
        extra_flags: kCGEventFlagMaskSecondaryFn | kCGEventFlagMaskNumericPad,
    }
}

/// ANSI position of an unshifted printable character.
fn ansi_unshifted(c: char) -> Option<u16> {
    Some(match c {
        'a' => 0x00,
        's' => 0x01,
        'd' => 0x02,
        'f' => 0x03,
        'h' => 0x04,
        'g' => 0x05,
        'z' => 0x06,
        'x' => 0x07,
        'c' => 0x08,
        'v' => 0x09,
        'b' => 0x0B,
        'q' => 0x0C,
        'w' => 0x0D,
        'e' => 0x0E,
        'r' => 0x0F,
        'y' => 0x10,
        't' => 0x11,
        '1' => 0x12,
        '2' => 0x13,
        '3' => 0x14,
        '4' => 0x15,
        '6' => 0x16,
        '5' => 0x17,
        '=' => 0x18,
        '9' => 0x19,
        '7' => 0x1A,
        '-' => 0x1B,
        '8' => 0x1C,
        '0' => 0x1D,
        ']' => 0x1E,
        'o' => 0x1F,
        'u' => 0x20,
        '[' => 0x21,
        'i' => 0x22,
        'p' => 0x23,
        'l' => 0x25,
        'j' => 0x26,
        '\'' => 0x27,
        'k' => 0x28,
        ';' => 0x29,
        '\\' => 0x2A,
        ',' => 0x2B,
        '/' => 0x2C,
        'n' => 0x2D,
        'm' => 0x2E,
        '.' => 0x2F,
        '`' => 0x32,
        _ => return None,
    })
}

/// The unshifted character on the same ANSI key as a shifted symbol.
fn ansi_unshift(c: char) -> Option<char> {
    Some(match c {
        '!' => '1',
        '@' => '2',
        '#' => '3',
        '$' => '4',
        '%' => '5',
        '^' => '6',
        '&' => '7',
        '*' => '8',
        '(' => '9',
        ')' => '0',
        '_' => '-',
        '+' => '=',
        '{' => '[',
        '}' => ']',
        '|' => '\\',
        ':' => ';',
        '"' => '\'',
        '<' => ',',
        '>' => '.',
        '?' => '/',
        '~' => '`',
        _ => return None,
    })
}

/// Virtual key code of a function key, F1 to F20 (macOS defines no codes for F21 to F24).
fn function_key(n: u8) -> Option<u16> {
    Some(match n {
        1 => 0x7A,
        2 => 0x78,
        3 => 0x63,
        4 => 0x76,
        5 => 0x60,
        6 => 0x61,
        7 => 0x62,
        8 => 0x64,
        9 => 0x65,
        10 => 0x6D,
        11 => 0x67,
        12 => 0x6F,
        13 => 0x69,
        14 => 0x6B,
        15 => 0x71,
        16 => 0x6A,
        17 => 0x40,
        18 => 0x4F,
        19 => 0x50,
        20 => 0x5A,
        _ => return None,
    })
}

/// Look up how to press `key`. `None` when the key has no ANSI position (for example an
/// accented letter, or F21 and above).
pub fn stroke(key: Key) -> Option<Stroke> {
    Some(match key {
        Key::Char(c) => match c {
            ' ' => plain(VK_SPACE),
            '\n' | '\r' => plain(VK_RETURN),
            '\t' => plain(VK_TAB),
            _ => {
                if let Some(code) = ansi_unshifted(c) {
                    plain(code)
                } else if c.is_ascii_uppercase() {
                    Stroke {
                        code: ansi_unshifted(c.to_ascii_lowercase())?,
                        shift: true,
                        extra_flags: 0,
                    }
                } else {
                    Stroke {
                        code: ansi_unshifted(ansi_unshift(c)?)?,
                        shift: true,
                        extra_flags: 0,
                    }
                }
            }
        },
        Key::Enter => plain(VK_RETURN),
        Key::Tab => plain(VK_TAB),
        Key::Escape => plain(VK_ESCAPE),
        Key::Backspace => plain(VK_BACKSPACE),
        Key::Delete => func(VK_FORWARD_DELETE),
        Key::Space => plain(VK_SPACE),
        Key::Up => arrow(VK_UP),
        Key::Down => arrow(VK_DOWN),
        Key::Left => arrow(VK_LEFT),
        Key::Right => arrow(VK_RIGHT),
        Key::Home => func(VK_HOME),
        Key::End => func(VK_END),
        Key::PageUp => func(VK_PAGE_UP),
        Key::PageDown => func(VK_PAGE_DOWN),
        Key::F(n) => func(function_key(n)?),
    })
}

/// Convert the core's modifier bits to Quartz event flags.
pub fn flags_for(mods: Mods) -> u64 {
    let mut f = 0;
    if mods.has(Mods::META) {
        f |= kCGEventFlagMaskCommand;
    }
    if mods.has(Mods::CTRL) {
        f |= kCGEventFlagMaskControl;
    }
    if mods.has(Mods::ALT) {
        f |= kCGEventFlagMaskAlternate;
    }
    if mods.has(Mods::SHIFT) {
        f |= kCGEventFlagMaskShift;
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_digits() {
        assert_eq!(stroke(Key::Char('a')), Some(plain(0x00)));
        assert_eq!(stroke(Key::Char('z')), Some(plain(0x06)));
        assert_eq!(stroke(Key::Char('c')), Some(plain(0x08)));
        assert_eq!(stroke(Key::Char('v')), Some(plain(0x09)));
        assert_eq!(stroke(Key::Char('5')), Some(plain(0x17)));
        assert_eq!(stroke(Key::Char('6')), Some(plain(0x16)));
        assert_eq!(stroke(Key::Char('0')), Some(plain(0x1D)));
    }

    #[test]
    fn every_ascii_printable_has_a_key() {
        for b in 0x20u8..0x7F {
            let c = b as char;
            assert!(stroke(Key::Char(c)).is_some(), "no key for {c:?}");
        }
    }

    #[test]
    fn unshifted_codes_are_unique() {
        let chars = "abcdefghijklmnopqrstuvwxyz0123456789-=[]\\;',./`";
        let mut seen = std::collections::HashSet::new();
        for c in chars.chars() {
            let s = stroke(Key::Char(c)).unwrap();
            assert!(!s.shift);
            assert!(seen.insert(s.code), "duplicate code for {c:?}");
        }
        assert_eq!(seen.len(), chars.chars().count());
    }

    #[test]
    fn shifted_characters() {
        assert_eq!(
            stroke(Key::Char('A')),
            Some(Stroke {
                code: 0x00,
                shift: true,
                extra_flags: 0
            })
        );
        assert_eq!(
            stroke(Key::Char('?')),
            Some(Stroke {
                code: 0x2C,
                shift: true,
                extra_flags: 0
            })
        );
        assert_eq!(
            stroke(Key::Char('+')),
            Some(Stroke {
                code: 0x18,
                shift: true,
                extra_flags: 0
            })
        );
        assert_eq!(
            stroke(Key::Char('~')),
            Some(Stroke {
                code: 0x32,
                shift: true,
                extra_flags: 0
            })
        );
    }

    #[test]
    fn named_keys() {
        assert_eq!(stroke(Key::Enter).unwrap().code, 0x24);
        assert_eq!(stroke(Key::Tab).unwrap().code, 0x30);
        assert_eq!(stroke(Key::Escape).unwrap().code, 0x35);
        assert_eq!(stroke(Key::Backspace).unwrap().code, 0x33);
        assert_eq!(stroke(Key::Delete).unwrap().code, 0x75);
        assert_eq!(stroke(Key::Space).unwrap().code, 0x31);
        assert_eq!(stroke(Key::Left).unwrap().code, 0x7B);
        assert_eq!(stroke(Key::Right).unwrap().code, 0x7C);
        assert_eq!(stroke(Key::Down).unwrap().code, 0x7D);
        assert_eq!(stroke(Key::Up).unwrap().code, 0x7E);
        assert_eq!(stroke(Key::Home).unwrap().code, 0x73);
        assert_eq!(stroke(Key::End).unwrap().code, 0x77);
        assert_eq!(stroke(Key::PageUp).unwrap().code, 0x74);
        assert_eq!(stroke(Key::PageDown).unwrap().code, 0x79);
        assert_eq!(
            stroke(Key::Up).unwrap().extra_flags,
            kCGEventFlagMaskSecondaryFn | kCGEventFlagMaskNumericPad
        );
    }

    #[test]
    fn function_keys() {
        assert_eq!(stroke(Key::F(1)).unwrap().code, 0x7A);
        assert_eq!(stroke(Key::F(5)).unwrap().code, 0x60);
        assert_eq!(stroke(Key::F(12)).unwrap().code, 0x6F);
        assert_eq!(stroke(Key::F(20)).unwrap().code, 0x5A);
        assert_eq!(stroke(Key::F(0)), None);
        assert_eq!(stroke(Key::F(21)), None);
        let mut seen = std::collections::HashSet::new();
        for n in 1..=20 {
            assert!(seen.insert(stroke(Key::F(n)).unwrap().code));
        }
    }

    #[test]
    fn characters_without_an_ansi_key() {
        assert_eq!(stroke(Key::Char('é')), None);
        assert_eq!(stroke(Key::Char('€')), None);
    }

    #[test]
    fn modifier_flags() {
        assert_eq!(flags_for(Mods::NONE), 0);
        assert_eq!(flags_for(Mods(Mods::META)), kCGEventFlagMaskCommand);
        assert_eq!(
            flags_for(Mods(Mods::META | Mods::SHIFT)),
            kCGEventFlagMaskCommand | kCGEventFlagMaskShift
        );
        assert_eq!(
            flags_for(Mods(Mods::CTRL | Mods::ALT)),
            kCGEventFlagMaskControl | kCGEventFlagMaskAlternate
        );
    }
}
