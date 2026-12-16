// Where the listing is blind: the largest part of the window that no listed element describes
// (a photo, a video, a camera view, a canvas, a map). The engine sends a small picture of only
// that part, so the model sees what text cannot say without paying for a whole screenshot.
// Invariants: pure functions of a snapshot or of a picture's size; nothing here reads the
// screen, and the same snapshot always gives the same answer.

use crate::types::{Element, Rect, Role, Snapshot};

/// Cells along the longer side of the window.
const GRID: i32 = 48;
/// The smallest area worth a picture, in desktop units.
const MIN_W: i32 = 200;
const MIN_H: i32 = 140;
/// And as a share of the window.
const MIN_SHARE_PERCENT: i64 = 12;
/// Listed elements are taken to describe this much around themselves (their padding).
const PAD: i32 = 4;

/// True when the listing says what is inside this element's rectangle.
fn describes(e: &Element, window_area: i64) -> bool {
    let has_value = e.value.as_deref().is_some_and(|v| !v.trim().is_empty());
    let named = has_value || !e.label.trim().is_empty();
    match e.role {
        // Pictures and containers say where something is, never what it shows.
        Role::Image
        | Role::Group
        | Role::ScrollArea
        | Role::WebArea
        | Role::Window
        | Role::Dialog
        | Role::Toolbar
        | Role::List
        | Role::Other => false,
        // Typed text is in the listing however large its box is.
        Role::TextArea | Role::TextField => {
            has_value || (named && e.rect.area() * 3 <= window_area)
        }
        // A named thing that fills a third of the window is a canvas with a title.
        _ => named && e.rect.area() * 3 <= window_area,
    }
}

/// The largest part of the frontmost window that the listing does not describe, in desktop
/// units, or `None` when the listing covers the window well enough.
pub fn blind_region(snap: &Snapshot) -> Option<Rect> {
    let win = window_on_display(snap)?;
    let cell = (win.w.max(win.h) + GRID - 1) / GRID;
    let cell = cell.max(8);
    let cols = ((win.w + cell - 1) / cell) as usize;
    let rows = ((win.h + cell - 1) / cell) as usize;
    let window_area = win.area();

    let mut covered = vec![false; cols * rows];
    for e in snap.elements.iter().filter(|e| describes(e, window_area)) {
        let r = e.rect;
        if r.is_empty() {
            continue;
        }
        // The cells whose centre lies inside the element, padding included.
        let x0 = r.x - PAD - win.x;
        let y0 = r.y - PAD - win.y;
        let x1 = r.x + r.w + PAD - win.x;
        let y1 = r.y + r.h + PAD - win.y;
        let c0 = first_cell(x0, cell);
        let c1 = last_cell(x1, cell).min(cols as i32 - 1);
        let r0 = first_cell(y0, cell);
        let r1 = last_cell(y1, cell).min(rows as i32 - 1);
        for row in r0.max(0)..=r1 {
            for col in c0.max(0)..=c1 {
                covered[row as usize * cols + col as usize] = true;
            }
        }
    }

    let (c, r, w, h) = largest_empty(&covered, cols, rows)?;
    let x = win.x + c as i32 * cell;
    let y = win.y + r as i32 * cell;
    let found = Rect {
        x,
        y,
        w: (w as i32 * cell).min(win.x + win.w - x),
        h: (h as i32 * cell).min(win.y + win.h - y),
    };
    let big_enough = found.w >= MIN_W
        && found.h >= MIN_H
        && found.area() * 100 >= window_area * MIN_SHARE_PERCENT;
    big_enough.then_some(found)
}

/// What a picture of "the whole thing" should show: the frontmost window, or the display when
/// the window is unknown or tiny.
pub fn frame(snap: &Snapshot) -> Rect {
    window_on_display(snap).unwrap_or(snap.screen)
}

/// The frontmost window, kept to the part that is on its display; `None` when that is too
/// small to be worth a picture.
fn window_on_display(snap: &Snapshot) -> Option<Rect> {
    let w = snap.window_rect;
    let on = if snap.screen.is_empty() {
        w
    } else {
        let x0 = w.x.max(snap.screen.x);
        let y0 = w.y.max(snap.screen.y);
        let x1 = (w.x + w.w).min(snap.screen.x + snap.screen.w);
        let y1 = (w.y + w.h).min(snap.screen.y + snap.screen.h);
        Rect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        }
    };
    (on.w >= MIN_W && on.h >= MIN_H).then_some(on)
}

/// True when an encoded picture is so small for its size that it can only be one flat colour:
/// an empty page, not something to look at.
pub fn looks_blank(jpeg_bytes: usize, width: u32, height: u32) -> bool {
    let pixels = width as u64 * height as u64;
    // A flat JPEG takes about 0.02 to 0.035 bytes a pixel; a screen with anything on it takes
    // well over twice that.
    pixels > 0 && (jpeg_bytes as u64) * 1000 < pixels * 40
}

/// The first cell whose centre is at or after `x`.
fn first_cell(x: i32, cell: i32) -> i32 {
    // centre of cell i is i*cell + cell/2
    let n = x - cell / 2;
    if n <= 0 {
        0
    } else {
        (n + cell - 1) / cell
    }
}

/// The last cell whose centre is before `x`; negative when there is none.
fn last_cell(x: i32, cell: i32) -> i32 {
    let n = x - cell / 2;
    if n <= 0 {
        -1
    } else {
        (n - 1) / cell
    }
}

/// The largest rectangle of cells that are all uncovered: (column, row, width, height).
fn largest_empty(
    covered: &[bool],
    cols: usize,
    rows: usize,
) -> Option<(usize, usize, usize, usize)> {
    let mut heights = vec![0usize; cols];
    let mut best: Option<(usize, usize, usize, usize)> = None;
    let mut best_area = 0usize;
    for row in 0..rows {
        for col in 0..cols {
            heights[col] = if covered[row * cols + col] {
                0
            } else {
                heights[col] + 1
            };
        }
        // Largest rectangle under this row's histogram.
        let mut stack: Vec<usize> = Vec::new();
        for col in 0..=cols {
            let h = if col == cols { 0 } else { heights[col] };
            while let Some(&top) = stack.last() {
                if heights[top] <= h {
                    break;
                }
                stack.pop();
                let height = heights[top];
                let left = stack.last().map(|&l| l + 1).unwrap_or(0);
                let width = col - left;
                if height * width > best_area {
                    best_area = height * width;
                    best = Some((left, row + 1 - height, width, height));
                }
            }
            stack.push(col);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Flags;

    fn el(id: u32, role: Role, label: &str, rect: Rect) -> Element {
        Element {
            id,
            role,
            label: label.into(),
            value: None,
            rect,
            flags: Flags::default(),
            depth: 1,
        }
    }

    fn snap(window: Rect, elements: Vec<Element>) -> Snapshot {
        Snapshot {
            window_rect: window,
            screen: Rect::new(0, 0, 1512, 982),
            elements,
            ..Snapshot::default()
        }
    }

    #[test]
    fn a_camera_view_above_a_row_of_buttons_is_the_blind_part() {
        // A window like a camera app: an unnamed preview on top, three buttons under it.
        let win = Rect::new(300, 100, 800, 600);
        let s = snap(
            win,
            vec![
                el(1, Role::Group, "", Rect::new(300, 128, 800, 480)),
                el(2, Role::Button, "Take Photo", Rect::new(660, 630, 80, 50)),
                el(3, Role::Button, "Effects", Rect::new(980, 640, 90, 30)),
                el(4, Role::Button, "View Photo", Rect::new(320, 640, 90, 30)),
            ],
        );
        let r = blind_region(&s).expect("the preview is found");
        assert!(r.w >= 700 && r.h >= 440, "{r:?}");
        assert!(r.x >= win.x && r.y >= win.y, "{r:?}");
        assert!(
            r.x + r.w <= win.x + win.w && r.y + r.h <= win.y + win.h,
            "{r:?}"
        );
        // The buttons are below it, not in it.
        assert!(r.y + r.h <= 640, "{r:?}");
    }

    #[test]
    fn a_window_full_of_listed_text_has_no_blind_part() {
        let win = Rect::new(0, 0, 900, 600);
        let mut els = Vec::new();
        let mut id = 0;
        for row in 0..15 {
            for col in 0..3 {
                id += 1;
                els.push(el(
                    id,
                    Role::Text,
                    "some words",
                    Rect::new(col * 300, row * 40, 296, 36),
                ));
            }
        }
        assert_eq!(blind_region(&snap(win, els)), None);
    }

    #[test]
    fn a_named_picture_is_still_something_only_eyes_can_read() {
        let win = Rect::new(0, 0, 1000, 700);
        let s = snap(
            win,
            vec![
                el(1, Role::Image, "IMG_2041", Rect::new(200, 60, 780, 560)),
                el(2, Role::Row, "IMG_2041.jpg", Rect::new(0, 60, 190, 30)),
                el(3, Role::Row, "IMG_2042.jpg", Rect::new(0, 92, 190, 30)),
                el(4, Role::Button, "Share", Rect::new(900, 10, 80, 30)),
            ],
        );
        let r = blind_region(&s).expect("the picture is found");
        assert!(r.w >= 700 && r.h >= 500, "{r:?}");
    }

    #[test]
    fn typed_text_counts_as_described_however_large_its_box() {
        let win = Rect::new(0, 0, 1000, 700);
        let mut page = el(1, Role::TextArea, "", Rect::new(0, 40, 1000, 660));
        page.value = Some("Dear all, here are the notes from today.".into());
        let s = snap(
            win,
            vec![page, el(2, Role::Button, "Send", Rect::new(900, 5, 80, 30))],
        );
        assert_eq!(blind_region(&s), None);
    }

    #[test]
    fn a_window_with_nothing_listed_is_blind_all_over() {
        let win = Rect::new(100, 100, 640, 480);
        let r = blind_region(&snap(win, vec![])).unwrap();
        assert_eq!(r, win);
    }

    #[test]
    fn small_gaps_and_small_windows_are_not_worth_a_picture() {
        // A gap of 150 by 100 between listed things.
        let win = Rect::new(0, 0, 900, 600);
        let s = snap(
            win,
            vec![
                el(1, Role::Text, "a", Rect::new(0, 0, 900, 125)),
                el(2, Role::Text, "b", Rect::new(0, 125, 900, 125)),
                el(3, Role::Text, "c", Rect::new(0, 250, 375, 100)),
                el(4, Role::Text, "d", Rect::new(525, 250, 375, 100)),
                el(5, Role::Text, "e", Rect::new(0, 350, 900, 125)),
                el(6, Role::Text, "f", Rect::new(0, 475, 900, 125)),
            ],
        );
        assert_eq!(blind_region(&s), None);
        assert_eq!(blind_region(&snap(Rect::new(0, 0, 150, 100), vec![])), None);
    }

    #[test]
    fn the_frame_is_the_window_kept_to_the_display() {
        let s = snap(Rect::new(1200, 700, 800, 600), vec![]);
        assert_eq!(frame(&s), Rect::new(1200, 700, 312, 282));
        // No window known: the display.
        assert_eq!(
            frame(&snap(Rect::default(), vec![])),
            Rect::new(0, 0, 1512, 982)
        );
    }

    #[test]
    fn a_flat_picture_is_told_from_one_with_something_in_it() {
        // 768 by 500: flat colour is about 10 kB at most, a screen is 30 kB and up.
        assert!(looks_blank(9_000, 768, 500));
        assert!(!looks_blank(37_000, 768, 567));
        assert!(!looks_blank(0, 0, 0));
        // The practice desktop's stand-in picture has no pixels at all.
        assert!(looks_blank(4, 1440, 900));
    }
}
