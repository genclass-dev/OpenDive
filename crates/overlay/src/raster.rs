// The CPU rasteriser: draws each part of the overlay into a premultiplied-alpha bitmap with
// tiny-skia (pure Rust). The Windows presenter hands these bitmaps to layered windows; the module
// compiles on every OS so its tests run on any host.
// Invariants: no OS calls (text comes through the `TextRaster` trait); every function is pure and
// returns `None` instead of panicking when a size is zero or too large; all sizes are in pixels,
// with dp values multiplied by `scale`.

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
    Pixmap, Point as SkPoint, Rect as SkRect, SpreadMode, Stroke, Transform,
};

use opendive_core::overlay::MarkShape;
use opendive_core::types::Rect;

use crate::layout::{self, PillLayout, RectF};
use crate::scene::{Button, Mark, MarkSample, PointF};
use crate::theme::{self, MarkMotion, Rgb};

/// Where text comes from: the presenter's OS text engine, or a stand-in in tests.
pub trait TextRaster {
    /// The size of `text` at `px` pixels, wrapped at `max_w`.
    fn measure(&self, text: &str, px: f32, bold: bool, max_w: f32) -> (f32, f32);
    /// Coverage of `text` laid out in a `w` by `h` box: one byte per pixel, rows top to bottom,
    /// `w * h` bytes (anything else is ignored by the caller).
    fn mask(&self, text: &str, px: f32, bold: bool, w: u32, h: u32, center: bool) -> Vec<u8>;
}

/// One edge of a display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

/// The largest bitmap side this module will allocate.
const MAX_SIDE: u32 = 16_384;

fn pixmap(w: u32, h: u32) -> Option<Pixmap> {
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    Pixmap::new(w, h)
}

fn color(c: Rgb, a: f32) -> Color {
    Color::from_rgba8(c.0, c.1, c.2, (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn paint(c: Rgb, a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(color(c, a));
    p.anti_alias = true;
    p
}

fn stroke(width: f32) -> Stroke {
    Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    }
}

fn rounded(r: RectF, radius: f32) -> Option<Path> {
    if r.w <= 0.0 || r.h <= 0.0 {
        return None;
    }
    let rad = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    if rad <= 0.01 {
        return Some(PathBuilder::from_rect(SkRect::from_xywh(
            r.x, r.y, r.w, r.h,
        )?));
    }
    // A circle's quarter as one cubic.
    let k = rad * 0.552_284_8;
    let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
    let mut b = PathBuilder::new();
    b.move_to(x0 + rad, y0);
    b.line_to(x1 - rad, y0);
    b.cubic_to(x1 - rad + k, y0, x1, y0 + rad - k, x1, y0 + rad);
    b.line_to(x1, y1 - rad);
    b.cubic_to(x1, y1 - rad + k, x1 - rad + k, y1, x1 - rad, y1);
    b.line_to(x0 + rad, y1);
    b.cubic_to(x0 + rad - k, y1, x0, y1 - rad + k, x0, y1 - rad);
    b.line_to(x0, y0 + rad);
    b.cubic_to(x0, y0 + rad - k, x0 + rad - k, y0, x0 + rad, y0);
    b.close();
    b.finish()
}

/// An arc as a polyline. Angles are in turns, 0 at twelve o'clock, growing clockwise.
fn arc(c: PointF, r: f32, from_turn: f32, to_turn: f32) -> Option<Path> {
    let sweep = to_turn - from_turn;
    if r <= 0.0 || sweep.abs() < 1e-4 {
        return None;
    }
    let steps = ((sweep.abs() * 64.0).ceil() as usize).max(2);
    let mut b = PathBuilder::new();
    for i in 0..=steps {
        let a = (from_turn + sweep * i as f32 / steps as f32) * std::f32::consts::TAU;
        let (x, y) = (c.x + r * a.sin(), c.y - r * a.cos());
        if i == 0 {
            b.move_to(x, y);
        } else {
            b.line_to(x, y);
        }
    }
    b.finish()
}

fn line(points: &[PointF]) -> Option<Path> {
    let mut b = PathBuilder::new();
    for (i, p) in points.iter().enumerate() {
        if i == 0 {
            b.move_to(p.x, p.y);
        } else {
            b.line_to(p.x, p.y);
        }
    }
    b.finish()
}

fn fill(pm: &mut Pixmap, path: Option<Path>, c: Rgb, a: f32) {
    if let Some(p) = path {
        pm.fill_path(
            &p,
            &paint(c, a),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn draw(pm: &mut Pixmap, path: &Option<Path>, c: Rgb, a: f32, width: f32) {
    if let Some(p) = path {
        pm.stroke_path(p, &paint(c, a), &stroke(width), Transform::identity(), None);
    }
}

/// A stroke with a dark outline under it, so it reads on any background.
fn draw_outlined(pm: &mut Pixmap, path: &Option<Path>, c: Rgb, width: f32, outline: f32) {
    draw(pm, path, theme::GRAPHITE, 0.88, width + 2.0 * outline);
    draw(pm, path, c, 1.0, width);
}

/// Blend text coverage in colour `c` into `pm` with its top-left at (x, y).
#[allow(clippy::too_many_arguments)]
fn blend_mask(pm: &mut Pixmap, mask: &[u8], x: i32, y: i32, w: u32, h: u32, c: Rgb, alpha: f32) {
    if mask.len() != (w as usize) * (h as usize) {
        return;
    }
    let (pw, ph) = (pm.width() as i32, pm.height() as i32);
    let data = pm.data_mut();
    for row in 0..h as i32 {
        let py = y + row;
        if py < 0 || py >= ph {
            continue;
        }
        for col in 0..w as i32 {
            let px = x + col;
            if px < 0 || px >= pw {
                continue;
            }
            let cov = mask[(row as usize) * (w as usize) + col as usize] as f32 / 255.0 * alpha;
            if cov <= 0.0 {
                continue;
            }
            let i = ((py * pw + px) * 4) as usize;
            let inv = 1.0 - cov;
            let src = [
                c.0 as f32 * cov,
                c.1 as f32 * cov,
                c.2 as f32 * cov,
                255.0 * cov,
            ];
            for k in 0..4 {
                data[i + k] = (src[k] + data[i + k] as f32 * inv).round().min(255.0) as u8;
            }
        }
    }
}

/// Draw `text` inside `r` (already measured to fit), left-aligned or centred.
#[allow(clippy::too_many_arguments)]
fn text_in(
    pm: &mut Pixmap,
    text: &dyn TextRaster,
    s: &str,
    px: f32,
    bold: bool,
    r: RectF,
    center: bool,
    c: Rgb,
) {
    let (w, h) = (r.w.ceil().max(0.0) as u32, r.h.ceil().max(0.0) as u32);
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return;
    }
    let mask = text.mask(s, px, bold, w, h, center);
    blend_mask(
        pm,
        &mask,
        r.x.round() as i32,
        r.y.round() as i32,
        w,
        h,
        c,
        1.0,
    );
}

/// A pixmap's pixels as premultiplied BGRA, the order a Windows DIB section uses.
pub fn to_bgra(pm: &Pixmap) -> Vec<u8> {
    let mut out = pm.data().to_vec();
    for px in out.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    out
}

// ---- the edge glow ----

/// The depth of a glow strip in pixels.
pub fn glow_depth(scale: f32) -> u32 {
    (theme::GLOW_DEPTH * scale).ceil().max(1.0) as u32
}

/// One strip of the edge glow at full strength: `len` pixels along the edge and
/// [`glow_depth`] deep. The presenter pulses it with the window's constant alpha.
pub fn glow_strip(edge: Edge, len: u32, scale: f32, c: Rgb) -> Option<Pixmap> {
    let d = glow_depth(scale);
    let (w, h) = match edge {
        Edge::Top | Edge::Bottom => (len, d),
        Edge::Left | Edge::Right => (d, len),
    };
    let mut pm = pixmap(w, h)?;
    let (wf, hf, df) = (w as f32, h as f32, d as f32);
    // From the screen edge inward.
    let (start, end) = match edge {
        Edge::Top => (SkPoint::from_xy(0.0, 0.0), SkPoint::from_xy(0.0, df)),
        Edge::Bottom => (SkPoint::from_xy(0.0, df), SkPoint::from_xy(0.0, 0.0)),
        Edge::Left => (SkPoint::from_xy(0.0, 0.0), SkPoint::from_xy(df, 0.0)),
        Edge::Right => (SkPoint::from_xy(df, 0.0), SkPoint::from_xy(0.0, 0.0)),
    };
    let stops = vec![
        GradientStop::new(0.0, color(c, 0.85)),
        GradientStop::new(0.3, color(c, 0.26)),
        GradientStop::new(1.0, color(c, 0.0)),
    ];
    let p = Paint {
        shader: LinearGradient::new(start, end, stops, SpreadMode::Pad, Transform::identity())?,
        ..Paint::default()
    };
    pm.fill_rect(
        SkRect::from_xywh(0.0, 0.0, wf, hf)?,
        &p,
        Transform::identity(),
        None,
    );
    // The hairline at the very edge.
    let t = (theme::GLOW_LINE * scale).max(1.0);
    let hair = match edge {
        Edge::Top => SkRect::from_xywh(0.0, 0.0, wf, t),
        Edge::Bottom => SkRect::from_xywh(0.0, hf - t, wf, t),
        Edge::Left => SkRect::from_xywh(0.0, 0.0, t, hf),
        Edge::Right => SkRect::from_xywh(wf - t, 0.0, t, hf),
    }?;
    let mut hp = paint(c, 0.95);
    hp.anti_alias = false;
    pm.fill_rect(hair, &hp, Transform::identity(), None);
    Some(pm)
}

// ---- the agent's cursor ----

/// The side of the square cursor sprite in pixels; the cursor's hot spot is its centre.
pub fn cursor_sprite_side(scale: f32) -> u32 {
    (2.0 * theme::CURSOR_SPRITE_HALF * scale).ceil() as u32
}

/// A ripple inside the cursor sprite: offset of its centre from the hot spot in pixels, radius
/// in dp, opacity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpriteRipple {
    pub dx: f32,
    pub dy: f32,
    pub radius: f32,
    pub opacity: f32,
}

/// The cursor (a hollow ring with a tick toward the upper left and a centre dot) and any ripples.
pub fn cursor_sprite(scale: f32, ripples: &[SpriteRipple]) -> Option<Pixmap> {
    let side = cursor_sprite_side(scale);
    let mut pm = pixmap(side, side)?;
    let c = PointF::new(side as f32 / 2.0, side as f32 / 2.0);
    for r in ripples {
        let ring = PathBuilder::from_circle(c.x + r.dx, c.y + r.dy, r.radius * scale);
        draw(
            &mut pm,
            &ring,
            theme::GRAPHITE,
            0.5 * r.opacity,
            5.0 * scale,
        );
        draw(&mut pm, &ring, theme::ACCENT, r.opacity, 3.0 * scale);
    }
    let r = theme::CURSOR_R * scale;
    let k = std::f32::consts::FRAC_1_SQRT_2;
    let (t0, t1) = (r + scale, r + theme::CURSOR_TICK * scale);
    let ring = PathBuilder::from_circle(c.x, c.y, r);
    let tick = line(&[
        PointF::new(c.x - t0 * k, c.y - t0 * k),
        PointF::new(c.x - t1 * k, c.y - t1 * k),
    ]);
    let (sw, ow) = (theme::CURSOR_STROKE * scale, theme::CURSOR_OUTLINE * scale);
    draw(&mut pm, &ring, theme::GRAPHITE, 0.92, sw + 2.0 * ow);
    draw(&mut pm, &tick, theme::GRAPHITE, 0.92, sw + 2.0 * ow);
    draw(&mut pm, &ring, theme::ACCENT, 1.0, sw);
    draw(&mut pm, &tick, theme::ACCENT, 1.0, sw);
    fill(
        &mut pm,
        PathBuilder::from_circle(c.x, c.y, 2.9 * scale),
        theme::GRAPHITE,
        0.92,
    );
    fill(
        &mut pm,
        PathBuilder::from_circle(c.x, c.y, 2.2 * scale),
        theme::ACCENT,
        1.0,
    );
    Some(pm)
}

// ---- annotations and the caption ----

struct InkLabel {
    plate: RectF,
    text: String,
}

/// Draw the annotations and the caption of one display. Returns the desktop rectangle the
/// bitmap covers (just the area that has ink, so the window stays small) and the bitmap, or
/// `None` when there is nothing to draw.
pub fn ink(
    display: Rect,
    scale: f32,
    marks: &[Mark],
    caption: Option<&str>,
    text: &dyn TextRaster,
) -> Option<(Rect, Pixmap)> {
    let label_px = theme::LABEL_FONT * scale;
    let caption_px = theme::CAPTION_FONT * scale;
    let grow = (theme::MARK_STROKE / 2.0 + theme::MARK_OUTLINE + 2.0) * scale;
    let mut extent: Option<RectF> = None;
    let mut add = |r: RectF| {
        extent = Some(match extent {
            None => r,
            Some(e) => {
                let (x, y) = (e.x.min(r.x), e.y.min(r.y));
                RectF::new(
                    x,
                    y,
                    e.right().max(r.right()) - x,
                    e.bottom().max(r.bottom()) - y,
                )
            }
        });
    };

    let mut geoms = Vec::with_capacity(marks.len());
    for m in marks {
        let g = layout::mark_geom(m.rect, m.shape, display, scale);
        match g.arrow {
            Some(a) => {
                for p in [a.tail, a.tip, a.head[0], a.head[1]] {
                    add(RectF::new(p.x, p.y, 0.0, 0.0).inflate(grow));
                }
            }
            None => add(g.outline.inflate(grow)),
        }
        let label = m.label.as_deref().map(|s| {
            let (tw, th) = text.measure(s, label_px, true, 360.0 * scale);
            let plate = layout::label_plate(g.label, tw, th, display, scale);
            add(plate.inflate(scale));
            InkLabel {
                plate,
                text: s.to_string(),
            }
        });
        geoms.push((g, label));
    }
    let cap = caption.map(|s| {
        let (tw, th) = text.measure(
            s,
            caption_px,
            false,
            layout::caption_text_width(display, scale),
        );
        let plate = layout::caption_plate(display, tw, th, scale);
        add(plate.inflate(scale));
        (plate, s)
    });

    // Clamp to the display and snap to whole pixels.
    let e = extent?;
    let (dx0, dy0) = (display.x as f32, display.y as f32);
    let (dx1, dy1) = (
        (display.x + display.w) as f32,
        (display.y + display.h) as f32,
    );
    let x0 = e.x.floor().max(dx0);
    let y0 = e.y.floor().max(dy0);
    let x1 = e.right().ceil().min(dx1);
    let y1 = e.bottom().ceil().min(dy1);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let area = Rect::new(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32);
    let mut pm = pixmap(area.w as u32, area.h as u32)?;
    let local = |r: RectF| r.offset(-x0, -y0);
    let lp = |p: PointF| PointF::new(p.x - x0, p.y - y0);

    let (sw, ow) = (theme::MARK_STROKE * scale, theme::MARK_OUTLINE * scale);
    for (g, label) in &geoms {
        let o = local(g.outline);
        let path = match (g.shape, g.arrow) {
            (MarkShape::Arrow, Some(a)) => {
                let mut b = PathBuilder::new();
                let (tail, tip, h0, h1) = (lp(a.tail), lp(a.tip), lp(a.head[0]), lp(a.head[1]));
                b.move_to(tail.x, tail.y);
                b.line_to(tip.x, tip.y);
                b.move_to(h0.x, h0.y);
                b.line_to(tip.x, tip.y);
                b.line_to(h1.x, h1.y);
                b.finish()
            }
            (MarkShape::Box, _) => rounded(o, g.corner),
            _ => SkRect::from_xywh(o.x, o.y, o.w, o.h).and_then(PathBuilder::from_oval),
        };
        draw_outlined(&mut pm, &path, theme::ACCENT, sw, ow);
        if let Some(l) = label {
            let p = local(l.plate);
            fill(&mut pm, rounded(p, 7.0 * scale), theme::GRAPHITE, 0.92);
            draw(
                &mut pm,
                &rounded(p.inflate(-0.5 * scale), 7.0 * scale),
                theme::ACCENT,
                0.9,
                scale,
            );
            let inner = RectF::new(
                p.x + layout::LABEL_PAD.0 * scale,
                p.y + layout::LABEL_PAD.1 * scale,
                p.w - 2.0 * layout::LABEL_PAD.0 * scale,
                p.h - 2.0 * layout::LABEL_PAD.1 * scale,
            );
            text_in(
                &mut pm,
                text,
                &l.text,
                label_px,
                true,
                inner,
                true,
                theme::INK,
            );
        }
    }
    if let Some((plate, s)) = cap {
        let p = local(plate);
        fill(
            &mut pm,
            rounded(p, theme::CORNER * scale),
            theme::GRAPHITE,
            0.90,
        );
        draw(
            &mut pm,
            &rounded(p.inflate(-0.5 * scale), theme::CORNER * scale),
            theme::GRAPHITE_EDGE,
            0.95,
            scale,
        );
        let inner = RectF::new(
            p.x + layout::CAPTION_PAD.0 * scale,
            p.y + layout::CAPTION_PAD.1 * scale,
            p.w - 2.0 * layout::CAPTION_PAD.0 * scale,
            p.h - 2.0 * layout::CAPTION_PAD.1 * scale,
        );
        text_in(&mut pm, text, s, caption_px, false, inner, true, theme::INK);
    }
    Some((area, pm))
}

// ---- the pill and the review card ----

/// What the review card shows at one instant.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewArt<'a> {
    pub prompt: &'a str,
    /// Part of the countdown left, 1.0 down to 0.0.
    pub remaining: f32,
    /// The number inside the ring.
    pub seconds_left: u32,
}

/// What the pill shows at one instant.
#[derive(Clone, Debug, PartialEq)]
pub struct PillArt<'a> {
    pub label: &'a str,
    pub mark: MarkSample,
    pub review: Option<ReviewArt<'a>>,
    /// The button the mouse is held on.
    pub pressed: Option<Button>,
}

/// The text sizes the pill is laid out and drawn with: (pill and body text, ring number).
pub fn pill_font_px(scale: f32) -> (f32, f32) {
    (theme::PILL_FONT * scale, 10.5 * scale)
}

/// Draw the pill (and the review card when `lay.review` is set) at the size of `lay`.
pub fn pill(
    lay: &PillLayout,
    art: &PillArt<'_>,
    scale: f32,
    text: &dyn TextRaster,
) -> Option<Pixmap> {
    let mut pm = pixmap(lay.w.ceil() as u32, lay.h.ceil() as u32)?;
    let (px, small_px) = pill_font_px(scale);
    let full = RectF::new(0.0, 0.0, lay.w, lay.h);
    fill(
        &mut pm,
        rounded(full, theme::CORNER * scale),
        theme::GRAPHITE,
        0.95,
    );
    draw(
        &mut pm,
        &rounded(full.inflate(-0.5 * scale), theme::CORNER * scale),
        theme::GRAPHITE_EDGE,
        1.0,
        scale,
    );

    // The ring mark.
    let (c, r, m) = (lay.mark_center, lay.mark_r, art.mark);
    let w = 2.4 * scale;
    match m.motion {
        MarkMotion::Bars => {
            for x in [c.x - r * 0.5, c.x + r * 0.5] {
                draw(
                    &mut pm,
                    &line(&[PointF::new(x, c.y - r * 0.7), PointF::new(x, c.y + r * 0.7)]),
                    m.color,
                    1.0,
                    3.2 * scale,
                );
            }
        }
        MarkMotion::Solid => {
            draw(
                &mut pm,
                &PathBuilder::from_circle(c.x, c.y, r),
                m.color,
                1.0,
                w,
            );
            fill(
                &mut pm,
                PathBuilder::from_circle(c.x, c.y, 2.6 * scale),
                m.color,
                1.0,
            );
        }
        MarkMotion::Rest | MarkMotion::Breathe | MarkMotion::Orbit => {
            // An open ring with the gap at the top; the dot rides in it, or travels round.
            let gap = 0.9 / std::f32::consts::TAU;
            draw(
                &mut pm,
                &arc(c, r, gap / 2.0, 1.0 - gap / 2.0),
                m.color,
                1.0,
                w,
            );
            let turn = if m.motion == MarkMotion::Orbit {
                m.turn
            } else {
                0.0
            };
            let a = turn * std::f32::consts::TAU;
            let dot = PathBuilder::from_circle(c.x + r * a.sin(), c.y - r * a.cos(), 2.7 * scale);
            fill(
                &mut pm,
                dot,
                m.color,
                if m.motion == MarkMotion::Breathe {
                    m.dot
                } else {
                    1.0
                },
            );
        }
    }

    // The phase word, centred on the row.
    let (_, lh) = text.measure(art.label, px, true, lay.label.w.max(1.0));
    let lr = RectF::new(
        lay.label.x,
        lay.label.y + (lay.label.h - lh) / 2.0,
        lay.label.w,
        lh,
    );
    text_in(&mut pm, text, art.label, px, true, lr, false, theme::INK);

    // Stop: a red rounded square with a square glyph.
    let dim = |b: Button| if art.pressed == Some(b) { 0.6 } else { 1.0 };
    fill(
        &mut pm,
        rounded(lay.stop, 8.0 * scale),
        theme::STOP,
        dim(Button::Stop),
    );
    let side = lay.stop.w * 0.36;
    let sc = lay.stop.center();
    fill(
        &mut pm,
        rounded(
            RectF::new(sc.x - side / 2.0, sc.y - side / 2.0, side, side),
            2.0 * scale,
        ),
        theme::INK,
        1.0,
    );

    if let (Some(rl), Some(rv)) = (lay.review.as_ref(), art.review.as_ref()) {
        fill(
            &mut pm,
            rounded(RectF::new(0.0, rl.rule_y, lay.w, scale.max(1.0)), 0.0),
            theme::GRAPHITE_EDGE,
            1.0,
        );
        text_in(
            &mut pm,
            text,
            rv.prompt,
            px,
            false,
            rl.prompt,
            false,
            theme::INK,
        );

        let button =
            |pm: &mut Pixmap, b: Button, r: RectF, title: &str, bg: Rgb, fg: Rgb, border: bool| {
                fill(pm, rounded(r, 8.0 * scale), bg, dim(b));
                if border {
                    draw(
                        pm,
                        &rounded(r.inflate(-0.5 * scale), 8.0 * scale),
                        theme::GRAPHITE_EDGE,
                        1.0,
                        scale,
                    );
                }
                let (_, th) = text.measure(title, px, true, r.w);
                text_in(
                    pm,
                    text,
                    title,
                    px,
                    true,
                    RectF::new(r.x, r.y + (r.h - th) / 2.0, r.w, th),
                    true,
                    fg,
                );
            };
        button(
            &mut pm,
            Button::Cancel,
            rl.cancel,
            "Cancel",
            theme::GRAPHITE_RAISED,
            theme::INK,
            true,
        );
        button(
            &mut pm,
            Button::Approve,
            rl.approve,
            "Approve",
            theme::ACCENT,
            theme::GRAPHITE,
            false,
        );

        if let Some((rc, rr)) = rl.ring {
            draw(
                &mut pm,
                &PathBuilder::from_circle(rc.x, rc.y, rr),
                theme::GRAPHITE_EDGE,
                1.0,
                2.6 * scale,
            );
            // Starts full and drains clockwise from twelve o'clock.
            draw(
                &mut pm,
                &arc(rc, rr, 0.0, rv.remaining.clamp(0.0, 1.0)),
                theme::ACCENT,
                1.0,
                2.6 * scale,
            );
            let n = rv.seconds_left.to_string();
            let (_, nh) = text.measure(&n, small_px, true, 2.0 * rr);
            text_in(
                &mut pm,
                text,
                &n,
                small_px,
                true,
                RectF::new(rc.x - rr, rc.y - nh / 2.0, 2.0 * rr, nh),
                true,
                theme::INK,
            );
        }
    }
    Some(pm)
}

/// A stand-in text engine for tests and for hosts without one: every character is a solid block.
pub struct BlockText;

impl TextRaster for BlockText {
    fn measure(&self, text: &str, px: f32, _bold: bool, max_w: f32) -> (f32, f32) {
        let adv = (px * 0.55).max(1.0);
        let per_line = ((max_w / adv).floor() as usize).max(1);
        let n = text.chars().count().max(1);
        let lines = n.div_ceil(per_line);
        (
            (n.min(per_line) as f32 * adv).ceil(),
            (lines as f32 * px * 1.25).ceil(),
        )
    }

    fn mask(&self, text: &str, px: f32, _bold: bool, w: u32, h: u32, _center: bool) -> Vec<u8> {
        let mut out = vec![0u8; (w as usize) * (h as usize)];
        let adv = (px * 0.55).max(1.0);
        let line_h = px * 1.25;
        let per_line = ((w as f32 / adv).floor() as usize).max(1);
        for (i, ch) in text.chars().enumerate() {
            if ch.is_whitespace() {
                continue;
            }
            let (col, row) = (i % per_line, i / per_line);
            let (x0, y0) = (
                (col as f32 * adv) as u32 + 1,
                (row as f32 * line_h + line_h * 0.2) as u32,
            );
            let (x1, y1) = (
                (((col + 1) as f32) * adv) as u32,
                (row as f32 * line_h + line_h * 0.9) as u32,
            );
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    out[(y * w + x) as usize] = 255;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{pill_layout, ReviewMetrics};
    use opendive_core::overlay::Phase;

    fn px(pm: &Pixmap, x: f32, y: f32) -> [u8; 4] {
        let p = pm
            .pixel(x.round() as u32, y.round() as u32)
            .expect("inside the bitmap");
        [p.red(), p.green(), p.blue(), p.alpha()]
    }

    fn amberish(p: [u8; 4]) -> bool {
        p[3] > 200 && p[0] > 200 && p[1] > 120 && p[2] < 90
    }

    #[test]
    fn glow_is_strongest_at_the_screen_edge_and_gone_at_its_depth() {
        let c = Rgb(255, 176, 32);
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            let pm = glow_strip(edge, 200, 1.0, c).unwrap();
            let d = glow_depth(1.0) as f32;
            let at = |t: f32| match edge {
                Edge::Top => px(&pm, 100.0, t),
                Edge::Bottom => px(&pm, 100.0, d - 1.0 - t),
                Edge::Left => px(&pm, t, 100.0),
                Edge::Right => px(&pm, d - 1.0 - t, 100.0),
            };
            let (outer, mid, inner) = (at(0.0)[3], at(d * 0.3)[3], at(d - 1.0)[3]);
            assert!(outer > 230, "{edge:?} hairline {outer}");
            assert!(
                mid < outer && mid > inner,
                "{edge:?} falls off: {outer} {mid} {inner}"
            );
            assert!(inner < 12, "{edge:?} ends clear: {inner}");
            match edge {
                Edge::Top | Edge::Bottom => assert_eq!((pm.width(), pm.height()), (200, d as u32)),
                _ => assert_eq!((pm.width(), pm.height()), (d as u32, 200)),
            }
        }
    }

    #[test]
    fn glow_scales_with_dpi_and_refuses_empty_sizes() {
        assert_eq!(glow_depth(2.0), 2 * glow_depth(1.0));
        assert!(glow_strip(Edge::Top, 0, 1.0, theme::ACCENT).is_none());
        assert!(glow_strip(Edge::Top, 100_000, 1.0, theme::ACCENT).is_none());
    }

    #[test]
    fn bgra_swaps_red_and_blue_and_keeps_premultiplied_alpha() {
        let pm = glow_strip(Edge::Top, 8, 1.0, Rgb(255, 0, 0)).unwrap();
        let rgba = px(&pm, 4.0, 0.0);
        let bgra = to_bgra(&pm);
        let i = 4 * 4;
        assert_eq!([bgra[i + 2], bgra[i + 1], bgra[i], bgra[i + 3]], rgba);
        assert!(rgba[0] > 200 && rgba[2] == 0);
        for p in bgra.as_chunks::<4>().0 {
            assert!(
                p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3],
                "premultiplied"
            );
        }
    }

    #[test]
    fn cursor_is_a_hollow_ring_with_a_dot_at_the_hot_spot() {
        for scale in [1.0f32, 2.0] {
            let pm = cursor_sprite(scale, &[]).unwrap();
            let side = cursor_sprite_side(scale) as f32;
            assert_eq!(pm.width() as f32, side);
            let c = side / 2.0;
            assert!(amberish(px(&pm, c, c)), "dot at the centre");
            assert!(amberish(px(&pm, c + theme::CURSOR_R * scale, c)), "ring");
            let hollow = px(&pm, c + theme::CURSOR_R * scale * 0.55, c);
            assert_eq!(hollow[3], 0, "hollow between dot and ring");
            assert_eq!(px(&pm, 1.0, 1.0)[3], 0, "corner clear");
            // The tick points to the upper left, and only there.
            let k = std::f32::consts::FRAC_1_SQRT_2
                * (theme::CURSOR_R + theme::CURSOR_TICK * 0.6)
                * scale;
            assert!(px(&pm, c - k, c - k)[3] > 200);
            assert_eq!(px(&pm, c + k, c + k)[3], 0);
        }
    }

    #[test]
    fn ripple_draws_a_ring_at_its_radius() {
        let r = SpriteRipple {
            dx: 0.0,
            dy: 0.0,
            radius: 26.0,
            opacity: 0.8,
        };
        let pm = cursor_sprite(1.0, &[r]).unwrap();
        let c = cursor_sprite_side(1.0) as f32 / 2.0;
        assert!(px(&pm, c + 26.0, c)[3] > 120);
        assert_eq!(px(&pm, c + 18.0, c)[3], 0, "between cursor and ripple");
        let none = cursor_sprite(1.0, &[]).unwrap();
        assert_eq!(px(&none, c + 26.0, c)[3], 0);
    }

    fn mark(rect: Rect, shape: MarkShape, label: Option<&str>) -> Mark {
        Mark {
            rect,
            shape,
            label: label.map(str::to_string),
            at_ms: 0,
        }
    }

    #[test]
    fn ink_is_none_when_there_is_nothing_to_draw() {
        assert!(ink(Rect::new(0, 0, 800, 600), 1.0, &[], None, &BlockText).is_none());
    }

    #[test]
    fn ink_covers_only_the_marked_area_and_draws_a_hollow_box() {
        let display = Rect::new(0, 0, 1440, 900);
        let target = Rect::new(400, 300, 120, 40);
        let (area, pm) = ink(
            display,
            1.0,
            &[mark(target, MarkShape::Box, None)],
            None,
            &BlockText,
        )
        .unwrap();
        assert!(area.w < 200 && area.h < 120, "small window, got {area:?}");
        assert!(area.x <= 394 && area.y <= 294 && area.x + area.w >= 526 && area.y + area.h >= 346);
        let at = |x: f32, y: f32| px(&pm, x - area.x as f32, y - area.y as f32);
        assert!(amberish(at(460.0, 294.0)), "top edge of the box");
        assert!(amberish(at(394.0, 320.0)), "left edge of the box");
        assert_eq!(at(460.0, 320.0)[3], 0, "the target itself stays clear");
    }

    #[test]
    fn ink_draws_circle_arrow_label_and_caption() {
        let display = Rect::new(100, 50, 1440, 900);
        let marks = [
            mark(Rect::new(500, 400, 60, 40), MarkShape::Circle, Some("here")),
            mark(Rect::new(900, 600, 80, 30), MarkShape::Arrow, None),
        ];
        let (area, pm) = ink(
            display,
            1.0,
            &marks,
            Some("Opening the settings"),
            &BlockText,
        )
        .unwrap();
        let at = |x: f32, y: f32| px(&pm, x - area.x as f32, y - area.y as f32);
        // Circle: on the ellipse to the right of the target's centre, clear at the centre.
        let g = layout::mark_geom(marks[0].rect, MarkShape::Circle, display, 1.0);
        assert!(amberish(at(g.outline.right(), g.outline.center().y)));
        assert_eq!(at(530.0, 420.0)[3], 0);
        // Arrow: the tip touches the padded target, the shaft's middle is drawn.
        let a = layout::mark_geom(marks[1].rect, MarkShape::Arrow, display, 1.0)
            .arrow
            .unwrap();
        assert!(at((a.tail.x + a.tip.x) / 2.0, (a.tail.y + a.tip.y) / 2.0)[3] > 200);
        // Label plate above the circle and caption plate at the bottom are dark plates.
        let (tw, th) = BlockText.measure("here", theme::LABEL_FONT, true, 360.0);
        let lp = layout::label_plate(g.label, tw, th, display, 1.0);
        let lpx = at(lp.x + 3.0, lp.center().y);
        assert!(lpx[3] > 200 && lpx[0] < 80, "label plate {lpx:?}");
        let (cw, ch) = BlockText.measure("Opening the settings", theme::CAPTION_FONT, false, 720.0);
        let cp = layout::caption_plate(display, cw, ch, 1.0);
        let cpx = at(cp.x + 6.0, cp.center().y);
        assert!(cpx[3] > 200 && cpx[0] < 80, "caption plate {cpx:?}");
        // Its text is light on the plate.
        let mut light = 0;
        for x in (cp.x as i32 + 16)..(cp.right() as i32 - 16) {
            if at(x as f32, cp.center().y)[0] > 200 {
                light += 1;
            }
        }
        assert!(light > 20, "caption text drawn, {light} light pixels");
        assert!(area.x >= display.x && area.y >= display.y);
        assert!(
            area.x + area.w <= display.x + display.w && area.y + area.h <= display.y + display.h
        );
    }

    fn sample(phase: Phase, now: u64) -> MarkSample {
        let mut s = crate::scene::Scene::new();
        s.apply(opendive_core::overlay::OverlayCmd::Phase(phase), 0);
        s.mark_sample(now)
    }

    #[test]
    fn pill_is_a_rounded_dark_plate_with_a_red_stop() {
        let lay = pill_layout(1.0, 60.0, None);
        let art = PillArt {
            label: "Thinking",
            mark: sample(Phase::Thinking, 0),
            review: None,
            pressed: None,
        };
        let pm = pill(&lay, &art, 1.0, &BlockText).unwrap();
        assert_eq!((pm.width() as f32, pm.height() as f32), (lay.w, lay.h));
        assert_eq!(px(&pm, 0.0, 0.0)[3], 0, "rounded corner is clear");
        let body = px(&pm, lay.w / 2.0, 3.0);
        assert!(body[3] > 230 && body[0] < 60, "graphite body {body:?}");
        let sc = lay.stop.center();
        let glyph = px(&pm, sc.x, sc.y);
        assert!(
            glyph[0] > 220 && glyph[1] > 220,
            "light square glyph {glyph:?}"
        );
        let red = px(&pm, lay.stop.x + 3.0, sc.y);
        assert!(
            red[0] > 220 && red[1] < 120 && red[2] < 110,
            "red stop {red:?}"
        );
        // The orbiting dot starts at the top of the ring.
        let dot = px(&pm, lay.mark_center.x, lay.mark_center.y - lay.mark_r);
        assert!(amberish(dot), "dot at twelve o'clock {dot:?}");
    }

    #[test]
    fn pressed_stop_is_dimmed() {
        let lay = pill_layout(1.0, 60.0, None);
        let mark = sample(Phase::Acting, 0);
        let up = pill(
            &lay,
            &PillArt {
                label: "Acting",
                mark,
                review: None,
                pressed: None,
            },
            1.0,
            &BlockText,
        )
        .unwrap();
        let down = pill(
            &lay,
            &PillArt {
                label: "Acting",
                mark,
                review: None,
                pressed: Some(Button::Stop),
            },
            1.0,
            &BlockText,
        )
        .unwrap();
        let at = (lay.stop.x + 3.0, lay.stop.center().y);
        assert!(px(&down, at.0, at.1)[0] < px(&up, at.0, at.1)[0]);
    }

    #[test]
    fn review_card_has_an_amber_approve_and_a_draining_ring() {
        let lay = pill_layout(
            1.0,
            90.0,
            Some(ReviewMetrics {
                prompt_h: 36.0,
                countdown: true,
            }),
        );
        let rl = lay.review.unwrap();
        let draw_at = |remaining: f32| {
            let art = PillArt {
                label: "Needs your OK",
                mark: sample(Phase::Review, 0),
                review: Some(ReviewArt {
                    prompt: "Send this email to the whole team?",
                    remaining,
                    seconds_left: 2,
                }),
                pressed: None,
            };
            pill(&lay, &art, 1.0, &BlockText).unwrap()
        };
        let pm = draw_at(0.5);
        assert!(
            amberish(px(&pm, rl.approve.x + 5.0, rl.approve.y + 5.0)),
            "approve is amber"
        );
        let cancel = px(&pm, rl.cancel.x + 6.0, rl.cancel.y + 6.0);
        assert!(
            cancel[3] > 230 && cancel[0] < 90,
            "cancel is a raised dark plate {cancel:?}"
        );
        let (c, r) = rl.ring.unwrap();
        // Half left: the right side (three o'clock) is still amber, the left side is only track.
        assert!(amberish(px(&pm, c.x + r, c.y)));
        assert!(!amberish(px(&pm, c.x - r, c.y)));
        let full = draw_at(1.0);
        assert!(amberish(px(&full, c.x - r, c.y)));
        let empty = draw_at(0.0);
        assert!(!amberish(px(&empty, c.x + r, c.y)));
    }

    #[test]
    fn block_text_wraps_and_measures() {
        let (w1, h1) = BlockText.measure("abcd", 10.0, false, 1000.0);
        let (w2, h2) = BlockText.measure("abcdabcdabcdabcd", 10.0, false, 30.0);
        assert!(w1 <= 23.0 && h1 <= 13.0);
        assert!(w2 <= 30.0 && h2 > 2.0 * h1);
        let m = BlockText.mask("ab", 10.0, false, 20, 13, false);
        assert_eq!(m.len(), 260);
        assert!(m.contains(&255) && m.contains(&0));
    }
}
