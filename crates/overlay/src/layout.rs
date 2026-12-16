// Platform-neutral geometry: where the pill's parts, the review card, the caption plate and
// each annotation go. Both presenters draw from these numbers, so they agree on every hit area.
// Invariants: pure functions, no OS calls; pill and plate rectangles are window-local with y
// down; annotation geometry is in desktop units; `scale` turns dp into the caller's units
// (1.0 on macOS, dpi/96 on Windows).

use opendive_core::overlay::MarkShape;
use opendive_core::types::{Point, Rect};

use crate::scene::{Button, PointF};
use crate::theme;

/// A rectangle with sub-unit precision.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn center(&self) -> PointF {
        PointF::new(self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    pub fn contains(&self, p: PointF) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.right() && p.y < self.bottom()
    }
    /// Grown by `d` on every side.
    pub fn inflate(&self, d: f32) -> RectF {
        RectF::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
    /// Moved by (dx, dy).
    pub fn offset(&self, dx: f32, dy: f32) -> RectF {
        RectF::new(self.x + dx, self.y + dy, self.w, self.h)
    }
}

impl From<Rect> for RectF {
    fn from(r: Rect) -> Self {
        RectF::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
    }
}

// ---- the pill and the review card ----

const PAD: f32 = 12.0;
const ROW_H: f32 = 40.0;
const MARK_R: f32 = 8.0;
const GAP: f32 = 9.0;
const STOP_SIDE: f32 = 26.0;
const STOP_INSET: f32 = 7.0;
const LABEL_MIN: f32 = 76.0;
const CARD_W: f32 = 348.0;
const CARD_PAD: f32 = 14.0;
const BTN_H: f32 = 30.0;
const CANCEL_W: f32 = 84.0;
const APPROVE_W: f32 = 100.0;
const RING_R: f32 = 11.0;

/// What the presenter measured for the review card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReviewMetrics {
    /// Height of the prompt wrapped at [`review_text_width`].
    pub prompt_h: f32,
    /// True when a countdown ring is shown.
    pub countdown: bool,
}

/// The review card's parts, in the pill window's coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReviewLayout {
    /// The hairline between the status row and the card body.
    pub rule_y: f32,
    pub prompt: RectF,
    pub cancel: RectF,
    pub approve: RectF,
    /// The countdown ring, when there is a countdown.
    pub ring: Option<(PointF, f32)>,
}

/// The pill window's size and parts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PillLayout {
    pub w: f32,
    pub h: f32,
    /// Height of the status row (the whole pill when there is no review).
    pub row_h: f32,
    pub mark_center: PointF,
    pub mark_r: f32,
    pub label: RectF,
    pub stop: RectF,
    pub review: Option<ReviewLayout>,
}

/// The width the review prompt is wrapped at.
pub fn review_text_width(scale: f32) -> f32 {
    (CARD_W - 2.0 * CARD_PAD) * scale
}

/// Lay out the pill for a label `label_w` wide and, when a review is open, its card.
pub fn pill_layout(scale: f32, label_w: f32, review: Option<ReviewMetrics>) -> PillLayout {
    let s = scale;
    let label_w = label_w.max(LABEL_MIN * s).ceil();
    let label_x = (PAD + 2.0 * MARK_R + GAP) * s;
    let mut w = label_x + label_w + (PAD + STOP_SIDE + STOP_INSET) * s;
    if review.is_some() {
        w = w.max(CARD_W * s);
    }
    let w = w.ceil();
    let row_h = ROW_H * s;
    let stop = RectF::new(
        w - (STOP_INSET + STOP_SIDE) * s,
        (ROW_H - STOP_SIDE) / 2.0 * s,
        STOP_SIDE * s,
        STOP_SIDE * s,
    );
    let label = RectF::new(label_x, 0.0, stop.x - PAD * s - label_x, row_h);
    let mut h = row_h;
    let review = review.map(|m| {
        let prompt = RectF::new(
            CARD_PAD * s,
            row_h + 10.0 * s,
            w - 2.0 * CARD_PAD * s,
            m.prompt_h.ceil(),
        );
        let by = prompt.bottom() + 12.0 * s;
        let approve = RectF::new(w - (PAD + APPROVE_W) * s, by, APPROVE_W * s, BTN_H * s);
        let cancel = RectF::new(
            approve.x - (8.0 + CANCEL_W) * s,
            by,
            CANCEL_W * s,
            BTN_H * s,
        );
        let ring = m.countdown.then(|| {
            (
                PointF::new((CARD_PAD + RING_R + 1.0) * s, by + BTN_H * s / 2.0),
                RING_R * s,
            )
        });
        h = (by + (BTN_H + PAD) * s).ceil();
        ReviewLayout {
            rule_y: row_h,
            prompt,
            cancel,
            approve,
            ring,
        }
    });
    PillLayout {
        w,
        h,
        row_h,
        mark_center: PointF::new((PAD + MARK_R) * s, row_h / 2.0),
        mark_r: MARK_R * s,
        label,
        stop,
        review,
    }
}

impl PillLayout {
    /// The control under a point in the pill window, if any. Stop has a little slop around it so
    /// it is easy to hit in a hurry.
    pub fn hit(&self, p: PointF) -> Option<Button> {
        let slop = self.stop.w * 0.2;
        if self.stop.inflate(slop).contains(p) && p.y < self.row_h {
            return Some(Button::Stop);
        }
        let r = self.review.as_ref()?;
        if r.approve.contains(p) {
            Some(Button::Approve)
        } else if r.cancel.contains(p) {
            Some(Button::Cancel)
        } else {
            None
        }
    }

    /// Where the pill window goes on a display: top centre of its usable area. Returns the
    /// window's top-left in desktop units.
    pub fn origin_on(&self, usable: Rect, scale: f32) -> PointF {
        PointF::new(
            (usable.x as f32 + (usable.w as f32 - self.w) / 2.0).round(),
            usable.y as f32 + theme::PILL_TOP * scale,
        )
    }
}

// ---- the caption ----

/// Padding of the caption plate around its text: horizontal, vertical (dp).
pub const CAPTION_PAD: (f32, f32) = (16.0, 10.0);

/// The caption plate on a display, in desktop units: bottom centre, clear of the Dock or taskbar.
pub fn caption_plate(display: Rect, text_w: f32, text_h: f32, scale: f32) -> RectF {
    let w = (text_w + 2.0 * CAPTION_PAD.0 * scale)
        .ceil()
        .min(display.w as f32 - 16.0 * scale);
    let h = (text_h + 2.0 * CAPTION_PAD.1 * scale).ceil();
    let x = (display.x as f32 + (display.w as f32 - w) / 2.0).round();
    let y = ((display.y + display.h) as f32 - theme::CAPTION_BOTTOM * scale - h)
        .round()
        .max(display.y as f32);
    RectF::new(x, y, w, h)
}

/// The widest a caption's text may be on a display.
pub fn caption_text_width(display: Rect, scale: f32) -> f32 {
    (theme::CAPTION_MAX_W * scale)
        .min(display.w as f32 * 0.7)
        .max(120.0 * scale)
}

// ---- annotations ----

/// An arrow: a shaft from `tail` to `tip` and the two back corners of its head.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arrow {
    pub tail: PointF,
    pub tip: PointF,
    pub head: [PointF; 2],
}

/// Where a label plate attaches.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LabelAnchor {
    pub at: PointF,
    /// True: the plate sits above `at`; false: below it.
    pub above: bool,
    /// True: the plate is centred on `at.x`; false: its left edge starts there.
    pub centered: bool,
}

/// One annotation's geometry in desktop units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkGeom {
    pub shape: MarkShape,
    /// The ellipse's bounding box (Circle) or the box itself (Box); the target with padding for
    /// an Arrow.
    pub outline: RectF,
    /// Corner radius for a Box.
    pub corner: f32,
    pub arrow: Option<Arrow>,
    pub label: LabelAnchor,
}

/// Padding of a label plate around its text: horizontal, vertical (dp).
pub const LABEL_PAD: (f32, f32) = (8.0, 4.0);

/// Geometry for an annotation of `rect` on the display with these bounds.
pub fn mark_geom(rect: Rect, shape: MarkShape, display: Rect, scale: f32) -> MarkGeom {
    let s = scale;
    let r = RectF::from(rect);
    let pad = theme::MARK_PAD * s;
    let top = display.y as f32;
    let left = display.x as f32;
    let right = (display.x + display.w) as f32;
    let room_above = 30.0 * s;
    match shape {
        MarkShape::Circle => {
            // The ellipse through the rectangle's corners, plus padding; never a speck.
            let w = (r.w * std::f32::consts::SQRT_2 + 2.0 * pad).max(28.0 * s);
            let h = (r.h * std::f32::consts::SQRT_2 + 2.0 * pad).max(28.0 * s);
            let c = r.center();
            let outline = RectF::new(c.x - w / 2.0, c.y - h / 2.0, w, h);
            let above = outline.y - room_above >= top;
            let at = PointF::new(
                c.x,
                if above {
                    outline.y - 5.0 * s
                } else {
                    outline.bottom() + 5.0 * s
                },
            );
            MarkGeom {
                shape,
                outline,
                corner: 0.0,
                arrow: None,
                label: LabelAnchor {
                    at,
                    above,
                    centered: true,
                },
            }
        }
        MarkShape::Box => {
            let outline = r.inflate(pad);
            let above = outline.y - room_above >= top;
            let at = PointF::new(
                outline.x,
                if above {
                    outline.y - 5.0 * s
                } else {
                    outline.bottom() + 5.0 * s
                },
            );
            MarkGeom {
                shape,
                outline,
                corner: 7.0 * s,
                arrow: None,
                label: LabelAnchor {
                    at,
                    above,
                    centered: false,
                },
            }
        }
        MarkShape::Arrow => {
            let outline = r.inflate(pad);
            let (dx, dy) = (46.0 * s, 60.0 * s);
            let c = r.center();
            // Comes down from the upper left unless there is no room; then from below, or from
            // the right.
            let from_above = outline.y - dy - room_above >= top;
            let from_left = c.x - dx - 8.0 * s >= left || c.x + dx + 8.0 * s > right;
            let tip = PointF::new(
                c.x,
                if from_above {
                    outline.y
                } else {
                    outline.bottom()
                },
            );
            let tail = PointF::new(
                if from_left { c.x - dx } else { c.x + dx },
                if from_above { tip.y - dy } else { tip.y + dy },
            );
            let ang = (tip.y - tail.y).atan2(tip.x - tail.x);
            let head_len = 15.0 * s;
            let spread = 0.45f32;
            let corner =
                |a: f32| PointF::new(tip.x - head_len * a.cos(), tip.y - head_len * a.sin());
            let arrow = Arrow {
                tail,
                tip,
                head: [corner(ang - spread), corner(ang + spread)],
            };
            let at = PointF::new(
                tail.x,
                if from_above {
                    tail.y - 5.0 * s
                } else {
                    tail.y + 5.0 * s
                },
            );
            MarkGeom {
                shape,
                outline,
                corner: 0.0,
                arrow: Some(arrow),
                label: LabelAnchor {
                    at,
                    above: from_above,
                    centered: true,
                },
            }
        }
    }
}

/// The plate of a label whose text measures `text_w` by `text_h`, kept inside the display.
pub fn label_plate(
    anchor: LabelAnchor,
    text_w: f32,
    text_h: f32,
    display: Rect,
    scale: f32,
) -> RectF {
    let w = text_w + 2.0 * LABEL_PAD.0 * scale;
    let h = text_h + 2.0 * LABEL_PAD.1 * scale;
    let mut x = if anchor.centered {
        anchor.at.x - w / 2.0
    } else {
        anchor.at.x
    };
    let mut y = if anchor.above {
        anchor.at.y - h
    } else {
        anchor.at.y
    };
    let m = 4.0 * scale;
    x = x
        .min((display.x + display.w) as f32 - w - m)
        .max(display.x as f32 + m);
    y = y
        .min((display.y + display.h) as f32 - h - m)
        .max(display.y as f32 + m);
    RectF::new(x.round(), y.round(), w.ceil(), h.ceil())
}

/// The index of the display containing `p`, else the nearest one, else `None` for no displays.
pub fn display_for(displays: &[Rect], p: Point) -> Option<usize> {
    if let Some(i) = displays.iter().position(|d| d.contains(p)) {
        return Some(i);
    }
    let dist = |d: &Rect| {
        let cx = p.x.clamp(d.x, d.x + d.w.max(1) - 1) as i64;
        let cy = p.y.clamp(d.y, d.y + d.h.max(1) - 1) as i64;
        (cx - p.x as i64).pow(2) + (cy - p.y as i64).pow(2)
    };
    (0..displays.len()).min_by_key(|&i| dist(&displays[i]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0, 0, 1440, 900);

    #[test]
    fn pill_without_review_is_one_row_and_stop_is_hittable() {
        let l = pill_layout(1.0, 60.0, None);
        assert_eq!(l.h, 40.0);
        assert!(l.review.is_none());
        assert!(l.w > l.stop.right() && l.stop.x > l.label.right());
        assert_eq!(l.hit(l.stop.center()), Some(Button::Stop));
        assert_eq!(
            l.hit(PointF::new(l.stop.x - 2.0, l.stop.y + 2.0)),
            Some(Button::Stop),
            "slop"
        );
        assert_eq!(l.hit(l.mark_center), None);
        assert_eq!(l.hit(l.label.center()), None);
    }

    #[test]
    fn pill_grows_with_a_long_label_but_never_shrinks_below_the_minimum() {
        let short = pill_layout(1.0, 10.0, None);
        let min = pill_layout(1.0, 76.0, None);
        let long = pill_layout(1.0, 200.0, None);
        assert_eq!(short.w, min.w);
        assert!(long.w > min.w);
    }

    #[test]
    fn review_card_has_separate_buttons_below_the_prompt() {
        let m = ReviewMetrics {
            prompt_h: 54.0,
            countdown: true,
        };
        let l = pill_layout(1.0, 90.0, Some(m));
        let r = l.review.unwrap();
        assert!(l.w >= 348.0);
        assert!(r.prompt.y >= l.row_h && r.prompt.h == 54.0);
        assert!(r.approve.y >= r.prompt.bottom() && r.cancel.right() <= r.approve.x);
        assert!(l.h >= r.approve.bottom());
        assert_eq!(l.hit(r.approve.center()), Some(Button::Approve));
        assert_eq!(l.hit(r.cancel.center()), Some(Button::Cancel));
        assert_eq!(l.hit(l.stop.center()), Some(Button::Stop));
        assert_eq!(l.hit(r.prompt.center()), None);
        let (c, rad) = r.ring.unwrap();
        assert!(c.x + rad < r.cancel.x, "ring clear of the buttons");
        assert!(pill_layout(
            1.0,
            90.0,
            Some(ReviewMetrics {
                prompt_h: 54.0,
                countdown: false
            })
        )
        .review
        .unwrap()
        .ring
        .is_none());
        assert!((review_text_width(1.0) - r.prompt.w).abs() < 1.0);
    }

    #[test]
    fn layout_scales_with_dpi() {
        let a = pill_layout(
            1.0,
            80.0,
            Some(ReviewMetrics {
                prompt_h: 40.0,
                countdown: true,
            }),
        );
        let b = pill_layout(
            2.0,
            160.0,
            Some(ReviewMetrics {
                prompt_h: 80.0,
                countdown: true,
            }),
        );
        assert!((b.w - 2.0 * a.w).abs() <= 2.0 && (b.h - 2.0 * a.h).abs() <= 2.0);
        assert!((b.stop.w - 2.0 * a.stop.w).abs() < 1e-3);
    }

    #[test]
    fn pill_sits_at_the_top_centre() {
        let l = pill_layout(1.0, 80.0, None);
        let o = l.origin_on(Rect::new(0, 25, 1440, 875), 1.0);
        assert!((o.x + l.w / 2.0 - 720.0).abs() <= 1.0);
        assert_eq!(o.y, 35.0);
    }

    #[test]
    fn caption_plate_is_bottom_centre_and_inside_the_display() {
        let d = Rect::new(1440, -200, 1920, 1080);
        let p = caption_plate(d, 300.0, 20.0, 1.0);
        assert!((p.center().x - (1440.0 + 960.0)).abs() <= 1.0);
        assert!(p.bottom() <= (d.y + d.h) as f32 && p.y >= d.y as f32);
        assert!(caption_text_width(d, 1.0) <= 720.0);
        let huge = caption_plate(Rect::new(0, 0, 400, 300), 5000.0, 20.0, 1.0);
        assert!(huge.w <= 400.0);
    }

    #[test]
    fn circle_surrounds_the_target_and_box_pads_it() {
        let r = Rect::new(400, 300, 120, 40);
        let c = mark_geom(r, MarkShape::Circle, SCREEN, 1.0);
        // The rectangle's corner lies inside the ellipse.
        let (a, b) = (c.outline.w / 2.0, c.outline.h / 2.0);
        let (dx, dy) = (60.0f32, 20.0f32);
        assert!((dx / a).powi(2) + (dy / b).powi(2) < 1.0);
        assert!(c.label.above && c.label.centered);
        let b = mark_geom(r, MarkShape::Box, SCREEN, 1.0);
        assert_eq!(b.outline, RectF::new(394.0, 294.0, 132.0, 52.0));
        assert!(b.arrow.is_none() && b.label.above && !b.label.centered);
        let tiny = mark_geom(Rect::new(10, 500, 2, 2), MarkShape::Circle, SCREEN, 1.0);
        assert!(tiny.outline.w >= 28.0);
    }

    #[test]
    fn labels_flip_below_when_there_is_no_room_above() {
        let b = mark_geom(Rect::new(400, 8, 120, 40), MarkShape::Box, SCREEN, 1.0);
        assert!(!b.label.above);
        assert!(b.label.at.y > b.outline.bottom());
    }

    #[test]
    fn arrow_points_at_the_target_from_where_there_is_room() {
        let r = Rect::new(700, 400, 80, 30);
        let g = mark_geom(r, MarkShape::Arrow, SCREEN, 1.0);
        let a = g.arrow.unwrap();
        assert_eq!(a.tip, PointF::new(740.0, 394.0));
        assert!(
            a.tail.y < a.tip.y && a.tail.x < a.tip.x,
            "from the upper left"
        );
        for h in a.head {
            let d = ((h.x - a.tip.x).powi(2) + (h.y - a.tip.y).powi(2)).sqrt();
            assert!((d - 15.0).abs() < 0.01);
            assert!(h.y < a.tip.y, "head opens back toward the tail");
        }
        // At the top of the display it comes from below.
        let g = mark_geom(Rect::new(700, 4, 80, 30), MarkShape::Arrow, SCREEN, 1.0);
        let a = g.arrow.unwrap();
        assert!(a.tail.y > a.tip.y && !g.label.above);
        // At the left edge it comes from the right.
        let g = mark_geom(Rect::new(2, 400, 20, 20), MarkShape::Arrow, SCREEN, 1.0);
        assert!(g.arrow.unwrap().tail.x > g.arrow.unwrap().tip.x);
    }

    #[test]
    fn label_plate_stays_inside_the_display() {
        let a = LabelAnchor {
            at: PointF::new(2.0, 2.0),
            above: true,
            centered: true,
        };
        let p = label_plate(a, 100.0, 16.0, SCREEN, 1.0);
        assert!(p.x >= 0.0 && p.y >= 0.0);
        let a = LabelAnchor {
            at: PointF::new(1439.0, 899.0),
            above: false,
            centered: false,
        };
        let p = label_plate(a, 100.0, 16.0, SCREEN, 1.0);
        assert!(p.right() <= 1440.0 && p.bottom() <= 900.0);
    }

    #[test]
    fn display_for_picks_containing_then_nearest() {
        let ds = [Rect::new(0, 0, 1440, 900), Rect::new(1440, 0, 1920, 1080)];
        assert_eq!(display_for(&ds, Point::new(10, 10)), Some(0));
        assert_eq!(display_for(&ds, Point::new(2000, 500)), Some(1));
        assert_eq!(display_for(&ds, Point::new(5000, 500)), Some(1));
        assert_eq!(display_for(&ds, Point::new(-50, 2000)), Some(0));
        assert_eq!(display_for(&[], Point::new(0, 0)), None);
    }
}
