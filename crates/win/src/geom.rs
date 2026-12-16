// Coordinate arithmetic for the Windows backend: SendInput normalisation, image sizing,
// drag paths, reading order.
// Invariants: every desktop coordinate is a physical pixel of the virtual desktop (which can be
// negative left of or above the primary monitor); pure, so it is unit-tested on any host.

use opendive_core::types::{Element, Point, Rect};

/// Rectangle from left, top, right, bottom edges (the Win32 RECT layout).
pub fn rect_ltrb(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect::new(
        left,
        top,
        right.saturating_sub(left),
        bottom.saturating_sub(top),
    )
}

/// Intersection of two rectangles, empty (0 x 0) when they do not overlap.
pub fn intersect(a: &Rect, b: &Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let r = (a.x + a.w).min(b.x + b.w);
    let bt = (a.y + a.h).min(b.y + b.h);
    if r <= x || bt <= y {
        Rect::new(x, y, 0, 0)
    } else {
        Rect::new(x, y, r - x, bt - y)
    }
}

/// Convert a desktop pixel to the 0..=65535 coordinates SendInput expects with
/// `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`. The value aims at the centre of the pixel,
/// so the system's integer conversion back lands on the same pixel whichever rounding it uses.
/// Points outside the virtual desktop are clamped to its edge.
pub fn normalize_abs(p: Point, vdesk: Rect) -> (i32, i32) {
    (
        norm_axis(p.x, vdesk.x, vdesk.w),
        norm_axis(p.y, vdesk.y, vdesk.h),
    )
}

fn norm_axis(v: i32, origin: i32, size: i32) -> i32 {
    if size <= 0 {
        return 0;
    }
    let off = (v as i64 - origin as i64).clamp(0, size as i64 - 1);
    let n = ((2 * off + 1) * 65536) / (2 * size as i64);
    n.clamp(0, 65535) as i32
}

/// Size of an image covering `w` x `h` desktop pixels with neither side above `max_side`.
/// One image pixel per desktop pixel when it fits; never upscales; never returns zero.
pub fn fit_size(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let w = w.max(1);
    let h = h.max(1);
    let max_side = max_side.max(1);
    let long = w.max(h);
    if long <= max_side {
        return (w, h);
    }
    let sw = ((w as u64 * max_side as u64 + long as u64 / 2) / long as u64).max(1) as u32;
    let sh = ((h as u64 * max_side as u64 + long as u64 / 2) / long as u64).max(1) as u32;
    (sw.min(max_side), sh.min(max_side))
}

/// Points strictly between `from` and `to` for a drag, evenly spaced, at most `max_steps` of
/// them and about one per `px_per_step` pixels. The end points themselves are not included.
pub fn drag_path(from: Point, to: Point, px_per_step: i32, max_steps: usize) -> Vec<Point> {
    let dx = to.x as i64 - from.x as i64;
    let dy = to.y as i64 - from.y as i64;
    let dist = ((dx * dx + dy * dy) as f64).sqrt();
    let wanted = (dist / px_per_step.max(1) as f64).ceil() as usize;
    let steps = wanted.clamp(2, max_steps.max(2));
    let mut out = Vec::with_capacity(steps);
    for i in 1..steps {
        let x = from.x as i64 + dx * i as i64 / steps as i64;
        let y = from.y as i64 + dy * i as i64 / steps as i64;
        out.push(Point::new(x as i32, y as i32));
    }
    out
}

/// Sort elements into reading order: rows from top to bottom, left to right inside a row.
/// Two elements share a row when the later one starts above the vertical middle of the row's
/// first element. The element at depth 0 (the window) always comes first.
pub fn reading_order(elements: &mut Vec<Element>) {
    if elements.len() < 2 {
        return;
    }
    let mut items: Vec<Element> = std::mem::take(elements);
    items.sort_by(|a, b| {
        (a.depth != 0, a.rect.y, a.rect.x, a.id).cmp(&(b.depth != 0, b.rect.y, b.rect.x, b.id))
    });
    let mut out: Vec<Element> = Vec::with_capacity(items.len());
    let mut row: Vec<Element> = Vec::new();
    let mut row_mid = i64::MIN;
    for e in items {
        let is_root = e.depth == 0;
        if !row.is_empty() && (e.rect.y as i64 >= row_mid || is_root) {
            flush_row(&mut row, &mut out);
        }
        if row.is_empty() {
            row_mid = e.rect.y as i64 + (e.rect.h.max(1) as i64 + 1) / 2;
            if is_root {
                // The window covers everything; nothing shares its row.
                out.push(e);
                row_mid = i64::MIN;
                continue;
            }
        }
        row.push(e);
    }
    flush_row(&mut row, &mut out);
    *elements = out;
}

fn flush_row(row: &mut Vec<Element>, out: &mut Vec<Element>) {
    row.sort_by_key(|e| (e.rect.x, e.rect.y, e.id));
    out.append(row);
}

/// Wheel amount for scrolling by `lines`, in the units of `MOUSEEVENTF_WHEEL` (120 per notch),
/// given how many lines the system scrolls per notch. A setting of 0 or "one page per notch"
/// counts as the default of 3. The sign is kept and a non-zero request never rounds to zero.
pub fn wheel_delta(lines: i32, lines_per_notch: u32) -> i32 {
    if lines == 0 {
        return 0;
    }
    let per_notch = if lines_per_notch == 0 || lines_per_notch > 100 {
        3
    } else {
        lines_per_notch
    };
    let exact = lines as i64 * 120;
    let half = per_notch as i64 / 2;
    let rounded = if exact >= 0 {
        (exact + half) / per_notch as i64
    } else {
        (exact - half) / per_notch as i64
    };
    let rounded = if rounded == 0 {
        exact.signum()
    } else {
        rounded
    };
    rounded.clamp(-(120 * 1000), 120 * 1000) as i32
}

/// Drop the fourth byte of every pixel: 32-bit BGRX rows (as GDI captures them) become the
/// tightly packed 24-bit BGR rows the JPEG encoder takes. `src` holds `width * height` pixels
/// with no row padding; a short buffer yields as many whole pixels as it holds.
pub fn bgrx_to_bgr(src: &[u8], width: u32, height: u32) -> Vec<u8> {
    let pixels = (width as usize * height as usize).min(src.len() / 4);
    let mut out = Vec::with_capacity(pixels * 3);
    for i in 0..pixels {
        out.extend_from_slice(&src[i * 4..i * 4 + 3]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendive_core::types::{Flags, Role};

    #[test]
    fn ltrb_and_intersection() {
        assert_eq!(rect_ltrb(-10, 5, 30, 25), Rect::new(-10, 5, 40, 20));
        let a = Rect::new(0, 0, 100, 100);
        assert_eq!(
            intersect(&a, &Rect::new(50, 60, 100, 100)),
            Rect::new(50, 60, 50, 40)
        );
        assert!(intersect(&a, &Rect::new(100, 0, 10, 10)).is_empty());
        assert!(intersect(&a, &Rect::new(-50, -50, 10, 10)).is_empty());
    }

    /// The two integer conversions Windows is described as using for absolute coordinates.
    fn back(n: i32, origin: i32, size: i32, divisor: i64) -> i32 {
        origin + ((n as i64 * size as i64) / divisor) as i32
    }

    #[test]
    fn normalised_coordinates_land_on_the_same_pixel() {
        // Single 1080p, 4K, and a three-monitor desktop with a monitor left of the primary.
        for vdesk in [
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 0, 3840, 2160),
            Rect::new(-3840, -400, 11520, 2560),
        ] {
            for divisor in [65536i64, 65535] {
                let mut x = vdesk.x;
                while x < vdesk.x + vdesk.w {
                    let (nx, _) = normalize_abs(Point::new(x, vdesk.y), vdesk);
                    assert_eq!(
                        back(nx, vdesk.x, vdesk.w, divisor),
                        x,
                        "x={x} {vdesk:?} /{divisor}"
                    );
                    x += 7;
                }
                let mut y = vdesk.y;
                while y < vdesk.y + vdesk.h {
                    let (_, ny) = normalize_abs(Point::new(vdesk.x, y), vdesk);
                    assert_eq!(
                        back(ny, vdesk.y, vdesk.h, divisor),
                        y,
                        "y={y} {vdesk:?} /{divisor}"
                    );
                    y += 5;
                }
                let last = Point::new(vdesk.x + vdesk.w - 1, vdesk.y + vdesk.h - 1);
                let (nx, ny) = normalize_abs(last, vdesk);
                assert_eq!(back(nx, vdesk.x, vdesk.w, divisor), last.x);
                assert_eq!(back(ny, vdesk.y, vdesk.h, divisor), last.y);
            }
        }
    }

    #[test]
    fn points_outside_the_desktop_are_clamped() {
        let vdesk = Rect::new(-1920, 0, 3840, 1080);
        let (nx, ny) = normalize_abs(Point::new(-5000, -5), vdesk);
        assert_eq!(back(nx, vdesk.x, vdesk.w, 65536), -1920);
        assert_eq!(back(ny, vdesk.y, vdesk.h, 65536), 0);
        let (nx, ny) = normalize_abs(Point::new(99999, 99999), vdesk);
        assert_eq!(back(nx, vdesk.x, vdesk.w, 65536), 1919);
        assert_eq!(back(ny, vdesk.y, vdesk.h, 65536), 1079);
        assert!(nx <= 65535 && ny <= 65535);
        assert_eq!(
            normalize_abs(Point::new(1, 1), Rect::new(0, 0, 0, 0)),
            (0, 0)
        );
    }

    #[test]
    fn fit_size_keeps_one_to_one_when_it_fits() {
        assert_eq!(fit_size(1280, 720, 1568), (1280, 720));
        assert_eq!(fit_size(1568, 1568, 1568), (1568, 1568));
        assert_eq!(fit_size(0, 0, 1568), (1, 1));
    }

    #[test]
    fn fit_size_scales_the_long_side_down_and_keeps_the_shape() {
        assert_eq!(fit_size(3840, 2160, 1568), (1568, 882));
        assert_eq!(fit_size(2160, 3840, 1568), (882, 1568));
        assert_eq!(fit_size(10000, 10, 100), (100, 1));
        let (w, h) = fit_size(2560, 1440, 1568);
        assert!(w <= 1568 && h <= 1568);
        assert!((w as f64 / h as f64 - 2560.0 / 1440.0).abs() < 0.01);
    }

    #[test]
    fn drag_path_is_evenly_spaced_and_excludes_the_ends() {
        let from = Point::new(100, 100);
        let to = Point::new(400, 100);
        let path = drag_path(from, to, 30, 24);
        assert_eq!(path.len(), 9);
        assert_eq!(path[0], Point::new(130, 100));
        assert_eq!(path[8], Point::new(370, 100));
        assert!(!path.contains(&from) && !path.contains(&to));
        // Long drags are capped, short ones still get one intermediate move.
        assert_eq!(drag_path(from, Point::new(100_000, 100), 30, 24).len(), 23);
        assert_eq!(drag_path(from, Point::new(103, 100), 30, 24).len(), 1);
        assert_eq!(drag_path(from, from, 30, 24), vec![from]);
    }

    fn el(id: u32, depth: u8, x: i32, y: i32, w: i32, h: i32) -> Element {
        Element {
            id,
            role: Role::Button,
            label: String::new(),
            value: None,
            rect: Rect::new(x, y, w, h),
            flags: Flags::default(),
            depth,
        }
    }

    #[test]
    fn reading_order_is_rows_then_columns_with_the_window_first() {
        let mut v = vec![
            el(5, 2, 300, 202, 80, 30),
            el(4, 2, 10, 200, 80, 30),
            el(3, 1, 500, 12, 40, 20),
            el(2, 1, 20, 10, 40, 24),
            el(6, 3, 10, 400, 80, 30),
            el(1, 0, 0, 0, 800, 600),
            el(7, 2, 200, 8, 40, 30),
        ];
        reading_order(&mut v);
        let ids: Vec<u32> = v.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2, 7, 3, 4, 5, 6]);
    }

    #[test]
    fn reading_order_is_stable_for_identical_rects() {
        let mut v = vec![
            el(9, 1, 5, 5, 10, 10),
            el(3, 1, 5, 5, 10, 10),
            el(1, 0, 0, 0, 50, 50),
        ];
        reading_order(&mut v);
        let ids: Vec<u32> = v.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 3, 9]);
    }

    #[test]
    fn wheel_delta_scales_lines_to_notches() {
        assert_eq!(wheel_delta(3, 3), 120);
        assert_eq!(wheel_delta(-3, 3), -120);
        assert_eq!(wheel_delta(1, 3), 40);
        assert_eq!(wheel_delta(5, 3), 200);
        assert_eq!(wheel_delta(1, 1), 120);
        assert_eq!(wheel_delta(0, 3), 0);
        // "One page per notch" (u32::MAX) and 0 fall back to three lines per notch.
        assert_eq!(wheel_delta(3, u32::MAX), 120);
        assert_eq!(wheel_delta(3, 0), 120);
        // Never rounds a real request down to nothing.
        assert_eq!(wheel_delta(1, 100), 1);
        assert_eq!(wheel_delta(-1, 100), -1);
        assert_eq!(wheel_delta(i32::MAX, 1), 120_000);
    }

    #[test]
    fn bgrx_rows_lose_their_fourth_byte() {
        let src = [1u8, 2, 3, 255, 4, 5, 6, 0, 7, 8, 9, 77, 10, 11, 12, 13];
        assert_eq!(
            bgrx_to_bgr(&src, 2, 2),
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
        );
        // A buffer shorter than the stated size never reads past its end.
        assert_eq!(bgrx_to_bgr(&src[..9], 2, 2), vec![1, 2, 3, 4, 5, 6]);
        assert!(bgrx_to_bgr(&[], 0, 0).is_empty());
    }
}
