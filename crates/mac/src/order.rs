// Reading-order sort for snapshot elements, and the text clean-up shared by labels and values.
// Invariants: pure functions, deterministic for equal input (ties fall back to the element id);
// the sort never drops or duplicates an element.

use opendive_core::types::Element;

/// The tallest band, in desktop units, that counts as one line when grouping elements.
const MAX_LINE_BAND: i32 = 48;

/// Sort elements top to bottom, then left to right.
///
/// A plain (y, x) sort breaks rows of controls whose tops differ by a pixel or two, so elements
/// are first grouped into lines: an element joins the current line when its top lies within half
/// of the smaller of the two heights (capped) from the line's top. Lines are then sorted by x.
pub fn sort_reading_order(elements: &mut [Element]) {
    elements.sort_by_key(|e| (e.rect.y, e.rect.x, e.depth, e.id));
    let mut start = 0;
    while start < elements.len() {
        let top = elements[start].rect.y;
        let line_h = elements[start].rect.h.max(1);
        let mut end = start + 1;
        while end < elements.len() {
            let e = &elements[end];
            let band = line_h.min(e.rect.h.max(1)).min(MAX_LINE_BAND);
            if e.rect.y - top <= band / 2 {
                end += 1;
            } else {
                break;
            }
        }
        elements[start..end].sort_by_key(|e| (e.rect.x, e.rect.y, e.depth, e.id));
        start = end;
    }
}

/// Collapse runs of whitespace (including line breaks) to single spaces, trim, and cut to
/// `max_chars` characters, adding an ellipsis when something was cut.
pub fn clean_text(s: &str, max_chars: usize, already_cut: bool) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars * 4));
    let mut count = 0usize;
    let mut pending_space = false;
    let mut cut = already_cut;
    for ch in s.chars() {
        if ch.is_whitespace() || ch.is_control() || ch == '\u{fffc}' {
            pending_space = !out.is_empty();
            continue;
        }
        let need = if pending_space { 2 } else { 1 };
        if count + need > max_chars {
            cut = true;
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
        count += need;
    }
    if cut && !out.is_empty() {
        out.push('…');
    }
    out
}

/// Format a number the way a person would read a control's value: whole numbers without a
/// fraction, others with at most three decimals and no trailing zeros.
pub fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        return format!("{}", v.round() as i64);
    }
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendive_core::types::{Flags, Rect, Role};

    fn el(id: u32, x: i32, y: i32, w: i32, h: i32) -> Element {
        Element {
            id,
            role: Role::Button,
            label: String::new(),
            value: None,
            rect: Rect::new(x, y, w, h),
            flags: Flags::default(),
            depth: 0,
        }
    }

    fn ids(v: &[Element]) -> Vec<u32> {
        v.iter().map(|e| e.id).collect()
    }

    #[test]
    fn rows_then_columns() {
        let mut v = vec![
            el(1, 200, 100, 50, 20),
            el(2, 10, 100, 50, 20),
            el(3, 10, 10, 50, 20),
            el(4, 100, 10, 50, 20),
        ];
        sort_reading_order(&mut v);
        assert_eq!(ids(&v), vec![3, 4, 2, 1]);
    }

    #[test]
    fn small_vertical_offsets_stay_on_one_line() {
        // A toolbar whose items sit one to three units apart vertically.
        let mut v = vec![
            el(1, 300, 12, 40, 24),
            el(2, 100, 10, 40, 28),
            el(3, 200, 13, 40, 22),
            el(4, 10, 11, 40, 26),
        ];
        sort_reading_order(&mut v);
        assert_eq!(ids(&v), vec![4, 2, 3, 1]);
    }

    #[test]
    fn a_tall_element_does_not_swallow_the_lines_beside_it() {
        // A tall text area on the right next to three short rows on the left.
        let mut v = vec![
            el(1, 400, 10, 300, 400),
            el(2, 10, 10, 100, 20),
            el(3, 10, 40, 100, 20),
            el(4, 10, 70, 100, 20),
        ];
        sort_reading_order(&mut v);
        assert_eq!(ids(&v), vec![2, 1, 3, 4]);
    }

    #[test]
    fn ties_are_broken_by_id() {
        let mut a = vec![
            el(2, 10, 10, 20, 20),
            el(1, 10, 10, 20, 20),
            el(3, 10, 10, 20, 20),
        ];
        sort_reading_order(&mut a);
        assert_eq!(ids(&a), vec![1, 2, 3]);
    }

    #[test]
    fn keeps_every_element() {
        let mut v: Vec<Element> = (0..100)
            .map(|i| el(i, (i as i32 * 37) % 500, (i as i32 * 91) % 700, 30, 18))
            .collect();
        sort_reading_order(&mut v);
        let mut got = ids(&v);
        got.sort_unstable();
        assert_eq!(got, (0..100).collect::<Vec<u32>>());
        // Tops never go backwards by more than a line band.
        for w in v.windows(2) {
            assert!(w[1].rect.y >= w[0].rect.y - MAX_LINE_BAND);
        }
    }

    #[test]
    fn empty_and_single() {
        let mut v: Vec<Element> = vec![];
        sort_reading_order(&mut v);
        assert!(v.is_empty());
        let mut v = vec![el(7, 1, 1, 1, 1)];
        sort_reading_order(&mut v);
        assert_eq!(ids(&v), vec![7]);
    }

    #[test]
    fn clean_text_collapses_and_cuts() {
        assert_eq!(clean_text("  Save\n  As…  ", 50, false), "Save As…");
        assert_eq!(clean_text("a\tb\r\nc", 50, false), "a b c");
        assert_eq!(clean_text("abcdefghij", 5, false), "abcde…");
        assert_eq!(clean_text("abc", 5, true), "abc…");
        assert_eq!(clean_text("", 5, false), "");
        assert_eq!(clean_text("   ", 5, true), "");
        assert_eq!(clean_text("héllo wörld", 7, false), "héllo w…");
        assert_eq!(clean_text("ab cd", 3, false), "ab…");
    }

    #[test]
    fn numbers() {
        assert_eq!(format_number(1.0), "1");
        assert_eq!(format_number(0.0), "0");
        assert_eq!(format_number(0.5), "0.5");
        assert_eq!(format_number(33.333333), "33.333");
        assert_eq!(format_number(-2.0), "-2");
        assert_eq!(format_number(f64::NAN), "");
    }
}
