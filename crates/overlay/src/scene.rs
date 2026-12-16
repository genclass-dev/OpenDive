// The platform-neutral scene: everything the overlay shows and how it moves over time.
// Invariants: no OS calls and no clock reads, every method takes the time as `now_ms` (from
// opendive_core::clock::now_ms() in the presenters, any value in tests), so the same commands at
// the same times always give the same frames. Presenters own the windows; this owns the state.

use opendive_core::overlay::{MarkShape, OverlayCmd, Phase};
use opendive_core::types::{Point, Rect};

use crate::theme::{self, MarkMotion, PhaseStyle, Rgb};

/// What the user did on the overlay's controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OverlayEvent {
    /// The Stop button was pressed.
    Stop,
    /// Approve was pressed, or a review countdown reached zero.
    ReviewApproved,
    /// Cancel was pressed on the review card.
    ReviewCancelled,
}

/// A control the user can press.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Stop,
    Approve,
    Cancel,
}

/// A position in desktop units with sub-unit precision (animation samples).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointF {
    pub x: f32,
    pub y: f32,
}

impl PointF {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

impl From<Point> for PointF {
    fn from(p: Point) -> Self {
        Self {
            x: p.x as f32,
            y: p.y as f32,
        }
    }
}

/// What a command changed, so a presenter redraws only that part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dirty(pub u16);

impl Dirty {
    pub const NONE: Dirty = Dirty(0);
    /// The overlay was shown or hidden.
    pub const VISIBILITY: Dirty = Dirty(1);
    /// Phase, and with it the glow and the pill's label and mark.
    pub const PHASE: Dirty = Dirty(1 << 1);
    /// The cursor got a new target.
    pub const CURSOR: Dirty = Dirty(1 << 2);
    /// A click ripple was scheduled.
    pub const RIPPLE: Dirty = Dirty(1 << 3);
    pub const CAPTION: Dirty = Dirty(1 << 4);
    pub const MARKS: Dirty = Dirty(1 << 5);
    /// The review card opened, closed or changed.
    pub const REVIEW: Dirty = Dirty(1 << 6);
    pub const ALL: Dirty = Dirty(0x7f);

    pub fn has(self, other: Dirty) -> bool {
        self.0 & other.0 != 0
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Dirty {
    type Output = Dirty;
    fn bitor(self, rhs: Dirty) -> Dirty {
        Dirty(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for Dirty {
    fn bitor_assign(&mut self, rhs: Dirty) {
        self.0 |= rhs.0;
    }
}

/// One glide of the agent's cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glide {
    pub from: PointF,
    pub to: PointF,
    pub start_ms: u64,
    pub dur_ms: u32,
}

/// A click ripple; it starts when the glide that carried it lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ripple {
    pub at: Point,
    pub start_ms: u64,
}

/// One annotation.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub rect: Rect,
    pub shape: MarkShape,
    pub label: Option<String>,
    pub at_ms: u64,
}

/// An open review prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct Review {
    pub prompt: String,
    /// 0 = wait for an explicit answer.
    pub seconds: u32,
    pub start_ms: u64,
}

impl Review {
    /// When the countdown ends, if there is one.
    pub fn deadline_ms(&self) -> Option<u64> {
        (self.seconds > 0).then(|| self.start_ms + self.seconds as u64 * 1000)
    }
    /// Part of the countdown still left, 1.0 down to 0.0 (1.0 when there is no countdown).
    pub fn remaining(&self, now_ms: u64) -> f32 {
        match self.deadline_ms() {
            None => 1.0,
            Some(end) => {
                let total = (self.seconds as f32) * 1000.0;
                (end.saturating_sub(now_ms) as f32 / total).clamp(0.0, 1.0)
            }
        }
    }
    /// Whole seconds left, rounded up, for the number inside the ring.
    pub fn seconds_left(&self, now_ms: u64) -> u32 {
        match self.deadline_ms() {
            None => 0,
            Some(end) => (end.saturating_sub(now_ms)).div_ceil(1000) as u32,
        }
    }
}

/// The glow at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlowSample {
    pub color: Rgb,
    /// 0.0..=1.0.
    pub opacity: f32,
}

/// The cursor at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorSample {
    pub pos: PointF,
    pub moving: bool,
}

/// A ripple at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RippleSample {
    pub at: Point,
    /// Radius in dp.
    pub radius: f32,
    /// 0.0..=1.0.
    pub opacity: f32,
}

/// The pill's ring mark at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkSample {
    pub motion: MarkMotion,
    pub color: Rgb,
    /// Position of the dot on the ring in turns (0 = top, clockwise), for `Orbit`.
    pub turn: f32,
    /// Opacity of the dot, for `Breathe`.
    pub dot: f32,
}

/// Everything a presenter that redraws by hand needs for one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub visible: bool,
    pub phase: Phase,
    /// The word in the pill.
    pub label: String,
    pub glow: GlowSample,
    pub mark: MarkSample,
    pub cursor: Option<CursorSample>,
    pub ripples: Vec<RippleSample>,
    pub caption: Option<String>,
    pub marks: Vec<Mark>,
    pub review: Option<Review>,
}

/// Most annotations kept at once; the oldest goes first.
pub const MAX_MARKS: usize = 48;
/// Longest caption or prompt kept, in characters; longer text is cut with an ellipsis.
pub const MAX_TEXT: usize = 400;
/// Longest annotation label kept, in characters.
pub const MAX_LABEL: usize = 80;

/// The overlay's state. Apply commands with [`Scene::apply`], advance timed things with
/// [`Scene::tick`], and read it with the accessors or [`Scene::frame`].
#[derive(Clone, Debug)]
pub struct Scene {
    visible: bool,
    shown_at: u64,
    phase: Phase,
    phase_at: u64,
    stopping: bool,
    /// The user asked the system for less motion: no pulsing glow, no orbiting dot.
    reduce_motion: bool,
    glide: Option<Glide>,
    ripples: Vec<Ripple>,
    caption: Option<String>,
    marks: Vec<Mark>,
    review: Option<Review>,
}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene {
    /// An empty, hidden scene.
    pub fn new() -> Self {
        Self {
            visible: false,
            shown_at: 0,
            phase: Phase::Idle,
            phase_at: 0,
            stopping: false,
            reduce_motion: false,
            glide: None,
            ripples: Vec::new(),
            caption: None,
            marks: Vec::new(),
            review: None,
        }
    }

    /// Apply one command at time `now_ms` and say what changed.
    ///
    /// The overlay becomes visible on the first `Phase` (and on `Review`, which must never wait
    /// unseen); cursor, caption and marks sent earlier are kept and appear with it.
    pub fn apply(&mut self, cmd: OverlayCmd, now_ms: u64) -> Dirty {
        let mut dirty = Dirty::NONE;
        match cmd {
            OverlayCmd::Phase(phase) => {
                dirty |= self.show(now_ms);
                if phase != self.phase || self.stopping {
                    self.phase = phase;
                    self.phase_at = now_ms;
                    self.stopping = false;
                    dirty |= Dirty::PHASE;
                }
            }
            OverlayCmd::Cursor { to, ms, click } => {
                let to_f = PointF::from(to);
                let from = self.cursor_pos(now_ms).unwrap_or(to_f);
                // The first appearance has nowhere to glide from: it is a jump.
                let dur_ms = if self.glide.is_none() || from == to_f {
                    0
                } else {
                    ms
                };
                self.glide = Some(Glide {
                    from,
                    to: to_f,
                    start_ms: now_ms,
                    dur_ms,
                });
                dirty |= Dirty::CURSOR;
                if click {
                    self.ripples.push(Ripple {
                        at: to,
                        start_ms: now_ms + dur_ms as u64,
                    });
                    dirty |= Dirty::RIPPLE;
                }
            }
            OverlayCmd::Caption(text) => {
                let text = text
                    .map(|t| clip(t.trim(), MAX_TEXT))
                    .filter(|t| !t.is_empty());
                if text != self.caption {
                    self.caption = text;
                    dirty |= Dirty::CAPTION;
                }
            }
            OverlayCmd::Mark { rect, shape, label } => {
                let label = label
                    .map(|l| clip(l.trim(), MAX_LABEL))
                    .filter(|l| !l.is_empty());
                if self.marks.len() >= MAX_MARKS {
                    self.marks.remove(0);
                }
                self.marks.push(Mark {
                    rect,
                    shape,
                    label,
                    at_ms: now_ms,
                });
                dirty |= Dirty::MARKS;
            }
            OverlayCmd::ClearMarks => {
                if !self.marks.is_empty() {
                    self.marks.clear();
                    dirty |= Dirty::MARKS;
                }
            }
            OverlayCmd::Review { prompt, seconds } => {
                dirty |= self.show(now_ms);
                self.review = Some(Review {
                    prompt: clip(prompt.trim(), MAX_TEXT),
                    seconds,
                    start_ms: now_ms,
                });
                dirty |= Dirty::REVIEW;
            }
            OverlayCmd::ReviewClosed => {
                if self.review.take().is_some() {
                    dirty |= Dirty::REVIEW;
                }
            }
            OverlayCmd::Hide => {
                if self.visible {
                    dirty |= Dirty::ALL;
                }
                *self = Scene {
                    reduce_motion: self.reduce_motion,
                    ..Scene::new()
                };
            }
        }
        dirty
    }

    fn show(&mut self, now_ms: u64) -> Dirty {
        if self.visible {
            return Dirty::NONE;
        }
        self.visible = true;
        self.shown_at = now_ms;
        // Everything stored while hidden appears now.
        Dirty::ALL
    }

    /// Advance timed state to `now_ms`: drops finished ripples and ends a review countdown that
    /// has run out. Returns what changed and the events to deliver.
    pub fn tick(&mut self, now_ms: u64) -> (Dirty, Vec<OverlayEvent>) {
        let mut dirty = Dirty::NONE;
        let mut events = Vec::new();
        let before = self.ripples.len();
        self.ripples
            .retain(|r| now_ms < r.start_ms + theme::RIPPLE_MS as u64);
        if self.ripples.len() != before {
            dirty |= Dirty::RIPPLE;
        }
        if let Some(end) = self.review.as_ref().and_then(Review::deadline_ms) {
            if now_ms >= end {
                self.review = None;
                dirty |= Dirty::REVIEW;
                events.push(OverlayEvent::ReviewApproved);
            }
        }
        (dirty, events)
    }

    /// The user pressed a control. Returns the event to deliver, if the control was live.
    pub fn press(&mut self, button: Button, _now_ms: u64) -> (Dirty, Option<OverlayEvent>) {
        if !self.visible {
            return (Dirty::NONE, None);
        }
        match button {
            Button::Stop => {
                if self.stopping {
                    // Still deliver: a second press must never be swallowed.
                    return (Dirty::NONE, Some(OverlayEvent::Stop));
                }
                self.stopping = true;
                (Dirty::PHASE, Some(OverlayEvent::Stop))
            }
            Button::Approve => match self.review.take() {
                Some(_) => (Dirty::REVIEW, Some(OverlayEvent::ReviewApproved)),
                None => (Dirty::NONE, None),
            },
            Button::Cancel => match self.review.take() {
                Some(_) => (Dirty::REVIEW, Some(OverlayEvent::ReviewCancelled)),
                None => (Dirty::NONE, None),
            },
        }
    }

    /// Follow the system's "reduce motion" setting: the glow stops pulsing and the pill's mark
    /// stops moving (the phase is still told apart by colour, shape and word). The cursor still
    /// glides, because that is how the user follows it. Returns what changed.
    pub fn set_reduce_motion(&mut self, on: bool) -> Dirty {
        if self.reduce_motion == on {
            return Dirty::NONE;
        }
        self.reduce_motion = on;
        if self.visible {
            Dirty::PHASE
        } else {
            Dirty::NONE
        }
    }

    // ---- reads ----

    pub fn visible(&self) -> bool {
        self.visible
    }
    pub fn phase(&self) -> &Phase {
        &self.phase
    }
    /// When the current phase began.
    pub fn phase_at(&self) -> u64 {
        self.phase_at
    }
    /// How the current phase looks, with its motion taken out when the user asked for less.
    pub fn style(&self) -> PhaseStyle {
        let mut st = theme::phase_style(&self.phase);
        if self.reduce_motion {
            st.period_ms = 0;
            if matches!(st.mark, MarkMotion::Orbit | MarkMotion::Breathe) {
                st.mark = MarkMotion::Rest;
            }
        }
        st
    }
    /// True when the system's "reduce motion" setting is being followed.
    pub fn reduce_motion(&self) -> bool {
        self.reduce_motion
    }
    /// True while the cursor is on its way to its target at `now_ms`.
    pub fn gliding(&self, now_ms: u64) -> bool {
        self.glide
            .as_ref()
            .is_some_and(|g| glide_progress(g, now_ms) < 1.0)
    }
    /// The word in the pill.
    pub fn label(&self) -> &'static str {
        if self.stopping {
            "Stopping"
        } else {
            self.style().label
        }
    }
    /// True between a press on Stop and the next `Phase` command.
    pub fn stopping(&self) -> bool {
        self.stopping
    }
    pub fn caption(&self) -> Option<&str> {
        self.caption.as_deref()
    }
    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }
    pub fn review(&self) -> Option<&Review> {
        self.review.as_ref()
    }
    /// The cursor's current glide (its last command), if the cursor was ever placed.
    pub fn glide(&self) -> Option<&Glide> {
        self.glide.as_ref()
    }
    /// Ripples that have not finished, including ones that have not started yet.
    pub fn ripples(&self) -> &[Ripple] {
        &self.ripples
    }

    /// Where the agent is working: the cursor's target, used to pick the display for the caption.
    pub fn focus(&self) -> Option<Point> {
        self.glide
            .map(|g| Point::new(g.to.x.round() as i32, g.to.y.round() as i32))
    }

    /// The cursor position at `now_ms`.
    pub fn cursor_pos(&self, now_ms: u64) -> Option<PointF> {
        let g = self.glide.as_ref()?;
        let t = glide_progress(g, now_ms);
        let e = ease(t);
        Some(PointF::new(
            g.from.x + (g.to.x - g.from.x) * e,
            g.from.y + (g.to.y - g.from.y) * e,
        ))
    }

    /// The glow at `now_ms`.
    pub fn glow(&self, now_ms: u64) -> GlowSample {
        let st = self.style();
        if !self.visible || st.peak <= 0.0 {
            return GlowSample {
                color: st.color,
                opacity: 0.0,
            };
        }
        let since_phase = now_ms.saturating_sub(self.phase_at);
        let mut o = st.peak;
        if st.period_ms > 0 {
            // Starts at the floor and swells: a phase change reads as a new breath.
            let turn = (since_phase % st.period_ms as u64) as f32 / st.period_ms as f32;
            let wave = 0.5 - 0.5 * (turn * std::f32::consts::TAU).cos();
            o *= st.floor + (1.0 - st.floor) * wave;
        }
        if st.linger_ms > 0 {
            let over = since_phase.saturating_sub(st.linger_ms as u64) as f32;
            o *= (1.0 - over / theme::FADE_OUT_MS as f32).clamp(0.0, 1.0);
        }
        let fade_in = now_ms.saturating_sub(self.shown_at) as f32 / theme::FADE_IN_MS as f32;
        o *= fade_in.clamp(0.0, 1.0);
        GlowSample {
            color: st.color,
            opacity: o.clamp(0.0, 1.0),
        }
    }

    /// The pill's ring mark at `now_ms`.
    pub fn mark_sample(&self, now_ms: u64) -> MarkSample {
        let st = self.style();
        let since = now_ms.saturating_sub(self.phase_at);
        let turn = (since % theme::ORBIT_MS as u64) as f32 / theme::ORBIT_MS as f32;
        let dot = match st.mark {
            MarkMotion::Breathe if st.period_ms > 0 => {
                let t = (since % st.period_ms as u64) as f32 / st.period_ms as f32;
                0.35 + 0.65 * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos())
            }
            _ => 1.0,
        };
        MarkSample {
            motion: st.mark,
            color: st.color,
            turn,
            dot,
        }
    }

    /// Ripples that are visible at `now_ms`.
    pub fn ripple_samples(&self, now_ms: u64) -> Vec<RippleSample> {
        self.ripples
            .iter()
            .filter(|r| now_ms >= r.start_ms && now_ms < r.start_ms + theme::RIPPLE_MS as u64)
            .map(|r| {
                let t = (now_ms - r.start_ms) as f32 / theme::RIPPLE_MS as f32;
                // Fast out, slow end: the ring opens quickly and lingers as it fades.
                let grow = 1.0 - (1.0 - t) * (1.0 - t);
                RippleSample {
                    at: r.at,
                    radius: theme::RIPPLE_R0 + (theme::RIPPLE_R1 - theme::RIPPLE_R0) * grow,
                    opacity: (1.0 - t).clamp(0.0, 1.0),
                }
            })
            .collect()
    }

    /// Everything at `now_ms`, for a presenter that redraws by hand.
    pub fn frame(&self, now_ms: u64) -> Frame {
        Frame {
            visible: self.visible,
            phase: self.phase.clone(),
            label: self.label().to_string(),
            glow: self.glow(now_ms),
            mark: self.mark_sample(now_ms),
            cursor: self.glide.as_ref().and_then(|g| {
                self.cursor_pos(now_ms).map(|pos| CursorSample {
                    pos,
                    moving: glide_progress(g, now_ms) < 1.0,
                })
            }),
            ripples: self.ripple_samples(now_ms),
            caption: self.caption.clone(),
            marks: self.marks.clone(),
            review: self.review.clone(),
        }
    }

    /// True while something moves on its own at `now_ms`, so a presenter that redraws by hand
    /// knows when it can stop its frame timer.
    pub fn animating(&self, now_ms: u64) -> bool {
        if !self.visible {
            return false;
        }
        let st = self.style();
        let since_phase = now_ms.saturating_sub(self.phase_at);
        let glow_moves = st.peak > 0.0
            && (st.period_ms > 0
                || (st.linger_ms > 0
                    && since_phase <= (st.linger_ms + theme::FADE_OUT_MS) as u64 + 50));
        let fading_in = now_ms.saturating_sub(self.shown_at) <= theme::FADE_IN_MS as u64 + 50;
        let mark_moves = matches!(st.mark, MarkMotion::Orbit)
            || (st.mark == MarkMotion::Breathe && st.period_ms > 0);
        let gliding = self.gliding(now_ms);
        let counting = self.review.as_ref().is_some_and(|r| r.seconds > 0);
        glow_moves || fading_in || mark_moves || gliding || !self.ripples.is_empty() || counting
    }

    /// The next moment [`Scene::tick`] has something to do, if any: a countdown ending or a
    /// ripple finishing. Presenters that animate on the compositor arm one timer for it.
    pub fn next_deadline(&self) -> Option<u64> {
        let review = self.review.as_ref().and_then(Review::deadline_ms);
        let ripple = self
            .ripples
            .iter()
            .map(|r| r.start_ms + theme::RIPPLE_MS as u64)
            .min();
        match (review, ripple) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

fn glide_progress(g: &Glide, now_ms: u64) -> f32 {
    if g.dur_ms == 0 {
        return 1.0;
    }
    (now_ms.saturating_sub(g.start_ms) as f32 / g.dur_ms as f32).clamp(0.0, 1.0)
}

/// Cut `s` to at most `max` characters, ending in an ellipsis when cut.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// The cursor's glide curve: progress in time (0..=1) to progress in distance (0..=1).
pub fn ease(t: f32) -> f32 {
    cubic_bezier(theme::GLIDE_CURVE, t)
}

/// A CSS-style cubic-bezier timing curve through (0,0) and (1,1) with control points
/// (x1, y1) and (x2, y2).
pub fn cubic_bezier(c: [f32; 4], x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let [x1, y1, x2, y2] = c;
    let coord = |a: f32, b: f32, u: f32| {
        let v = 1.0 - u;
        3.0 * v * v * u * a + 3.0 * v * u * u * b + u * u * u
    };
    // x(u) is monotonic for control points in 0..=1, so bisection always converges.
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let mut u = x;
    for _ in 0..24 {
        let cx = coord(x1, x2, u);
        if (cx - x).abs() < 1e-5 {
            break;
        }
        if cx < x {
            lo = u;
        } else {
            hi = u;
        }
        u = (lo + hi) * 0.5;
    }
    coord(y1, y2, u)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor(x: i32, y: i32, ms: u32, click: bool) -> OverlayCmd {
        OverlayCmd::Cursor {
            to: Point::new(x, y),
            ms,
            click,
        }
    }

    #[test]
    fn hidden_until_the_first_phase() {
        let mut s = Scene::new();
        assert!(!s.visible());
        let d = s.apply(OverlayCmd::Caption(Some("hello".into())), 10);
        assert!(d.has(Dirty::CAPTION));
        assert!(!s.visible());
        assert_eq!(s.glow(10).opacity, 0.0);
        let d = s.apply(OverlayCmd::Phase(Phase::Thinking), 20);
        assert!(d.has(Dirty::VISIBILITY) && d.has(Dirty::PHASE) && d.has(Dirty::CAPTION));
        assert!(s.visible());
        assert_eq!(s.caption(), Some("hello"));
        assert_eq!(s.label(), "Thinking");
    }

    #[test]
    fn same_phase_twice_changes_nothing() {
        let mut s = Scene::new();
        s.apply(OverlayCmd::Phase(Phase::Acting), 0);
        assert_eq!(s.apply(OverlayCmd::Phase(Phase::Acting), 500), Dirty::NONE);
        assert_eq!(s.phase_at(), 0);
    }

    #[test]
    fn glow_fades_in_and_breathes_between_floor_and_peak() {
        let mut s = Scene::new();
        s.apply(OverlayCmd::Phase(Phase::Thinking), 1000);
        let st = s.style();
        assert_eq!(s.glow(1000).opacity, 0.0, "starts from nothing");
        let mut lo = f32::MAX;
        let mut hi = 0.0f32;
        for t in (1000 + theme::FADE_IN_MS as u64..1000 + 6000).step_by(7) {
            let o = s.glow(t).opacity;
            lo = lo.min(o);
            hi = hi.max(o);
        }
        assert!((hi - st.peak).abs() < 0.01, "peak {hi}");
        assert!((lo - st.peak * st.floor).abs() < 0.01, "floor {lo}");
        assert_eq!(s.glow(5000).color, st.color);
    }

    #[test]
    fn every_live_phase_has_its_own_colour_word_and_a_glow() {
        let live = [
            Phase::Listening,
            Phase::Thinking,
            Phase::Acting,
            Phase::Paused,
            Phase::Review,
            Phase::Asking,
        ];
        let mut colours = std::collections::HashSet::new();
        let mut words = std::collections::HashSet::new();
        for p in &live {
            let st = theme::phase_style(p);
            assert!(st.peak > 0.0, "{p:?} glows");
            assert_eq!(st.linger_ms, 0, "{p:?} glow stays");
            colours.insert((st.color.0, st.color.1, st.color.2));
            words.insert(st.label);
        }
        assert_eq!(colours.len(), live.len());
        assert_eq!(words.len(), live.len());
        assert_eq!(theme::phase_style(&Phase::Idle).peak, 0.0);
    }

    #[test]
    fn ending_phases_linger_then_fade_out_and_stop_animating() {
        let mut s = Scene::new();
        s.apply(OverlayCmd::Phase(Phase::Acting), 0);
        s.apply(OverlayCmd::Phase(Phase::Done), 10_000);
        let st = s.style();
        assert!((s.glow(10_000 + st.linger_ms as u64).opacity - st.peak).abs() < 1e-3);
        let mid = s
            .glow(10_000 + st.linger_ms as u64 + theme::FADE_OUT_MS as u64 / 2)
            .opacity;
        assert!(mid > 0.0 && mid < st.peak);
        let end = 10_000 + (st.linger_ms + theme::FADE_OUT_MS) as u64;
        assert_eq!(s.glow(end).opacity, 0.0);
        assert!(s.animating(10_100));
        assert!(!s.animating(end + 100));
    }

    #[test]
    fn first_cursor_command_jumps_and_later_ones_glide_with_easing() {
        let mut s = Scene::new();
        s.apply(OverlayCmd::Phase(Phase::Acting), 0);
        s.apply(cursor(100, 100, 400, false), 0);
        assert_eq!(
            s.cursor_pos(0),
            Some(PointF::new(100.0, 100.0)),
            "nowhere to glide from"
        );
        s.apply(cursor(300, 100, 400, false), 1000);
        assert_eq!(s.cursor_pos(1000), Some(PointF::new(100.0, 100.0)));
        assert_eq!(s.cursor_pos(1400), Some(PointF::new(300.0, 100.0)));
        assert_eq!(s.cursor_pos(9999), Some(PointF::new(300.0, 100.0)));
        // Monotonic, and eased: past the half-way point at half time (quick start, soft landing).
        let mut last = 100.0;
        for t in (1000..=1400).step_by(10) {
            let x = s.cursor_pos(t).unwrap().x;
            assert!(x >= last - 1e-3, "monotonic at {t}");
            last = x;
        }
        let half = s.cursor_pos(1200).unwrap().x;
        assert!(half > 200.0 && half < 300.0, "eased, got {half}");
        assert!(s.frame(1200).cursor.unwrap().moving);
        assert!(!s.frame(1400).cursor.unwrap().moving);
    }

    #[test]
    fn zero_ms_is_a_jump() {
        let mut s = Scene::new();
        s.apply(cursor(10, 10, 0, false), 0);
        s.apply(cursor(500, 400, 0, false), 50);
        assert_eq!(s.cursor_pos(50), Some(PointF::new(500.0, 400.0)));
    }

    #[test]
    fn retargeting_mid_glide_starts_from_where_the_cursor_is() {
        let mut s = Scene::new();
        s.apply(cursor(0, 0, 0, false), 0);
        s.apply(cursor(1000, 0, 1000, false), 0);
        let mid = s.cursor_pos(500).unwrap();
        s.apply(cursor(0, 500, 200, false), 500);
        assert_eq!(s.cursor_pos(500), Some(mid), "no jump on retarget");
        assert_eq!(s.cursor_pos(700), Some(PointF::new(0.0, 500.0)));
        assert_eq!(s.focus(), Some(Point::new(0, 500)));
    }

    #[test]
    fn click_ripple_starts_when_the_glide_lands_and_then_expires() {
        let mut s = Scene::new();
        s.apply(OverlayCmd::Phase(Phase::Acting), 0);
        s.apply(cursor(0, 0, 0, false), 0);
        let d = s.apply(cursor(200, 200, 300, true), 1000);
        assert!(d.has(Dirty::RIPPLE));
        assert!(s.ripple_samples(1200).is_empty(), "not before landing");
        let r = s.ripple_samples(1300);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].at, Point::new(200, 200));
        assert!((r[0].radius - theme::RIPPLE_R0).abs() < 0.01);
        assert!((r[0].opacity - 1.0).abs() < 0.01);
        let later = s.ripple_samples(1300 + theme::RIPPLE_MS as u64 / 2)[0];
        assert!(later.radius > r[0].radius && later.opacity < r[0].opacity);
        assert_eq!(s.next_deadline(), Some(1300 + theme::RIPPLE_MS as u64));
        let (d, ev) = s.tick(1300 + theme::RIPPLE_MS as u64);
        assert!(d.has(Dirty::RIPPLE) && ev.is_empty());
        assert!(s.ripples().is_empty());
        assert_eq!(s.next_deadline(), None);
    }

    #[test]
    fn caption_set_trim_clip_and_clear() {
        let mut s = Scene::new();
        assert!(s
            .apply(OverlayCmd::Caption(Some("  Opening Mail  ".into())), 0)
            .has(Dirty::CAPTION));
        assert_eq!(s.caption(), Some("Opening Mail"));
        assert_eq!(
            s.apply(OverlayCmd::Caption(Some("Opening Mail".into())), 1),
            Dirty::NONE
        );
        s.apply(OverlayCmd::Caption(Some("x".repeat(MAX_TEXT * 2))), 2);
        let c = s.caption().unwrap();
        assert_eq!(c.chars().count(), MAX_TEXT);
        assert!(c.ends_with('\u{2026}'));
        assert!(s
            .apply(OverlayCmd::Caption(Some("   ".into())), 3)
            .has(Dirty::CAPTION));
        assert_eq!(s.caption(), None);
        assert_eq!(s.apply(OverlayCmd::Caption(None), 4), Dirty::NONE);
    }

    #[test]
    fn marks_accumulate_are_capped_and_clear() {
        let mut s = Scene::new();
        for i in 0..(MAX_MARKS as i32 + 5) {
            s.apply(
                OverlayCmd::Mark {
                    rect: Rect::new(i, 0, 10, 10),
                    shape: MarkShape::Box,
                    label: Some(format!("m{i}")),
                },
                i as u64,
            );
        }
        assert_eq!(s.marks().len(), MAX_MARKS);
        assert_eq!(s.marks()[0].rect.x, 5, "oldest dropped first");
        assert!(s.apply(OverlayCmd::ClearMarks, 100).has(Dirty::MARKS));
        assert!(s.marks().is_empty());
        assert_eq!(s.apply(OverlayCmd::ClearMarks, 101), Dirty::NONE);
    }

    #[test]
    fn review_countdown_approves_itself_exactly_once() {
        let mut s = Scene::new();
        let d = s.apply(
            OverlayCmd::Review {
                prompt: "Send the email?".into(),
                seconds: 3,
            },
            1000,
        );
        assert!(
            d.has(Dirty::REVIEW) && d.has(Dirty::VISIBILITY),
            "a review is never unseen"
        );
        let r = s.review().unwrap().clone();
        assert_eq!(r.deadline_ms(), Some(4000));
        assert_eq!(r.seconds_left(1000), 3);
        assert_eq!(r.seconds_left(1001), 3);
        assert_eq!(r.seconds_left(2001), 2);
        assert!((r.remaining(2500) - 0.5).abs() < 1e-3);
        assert_eq!(s.next_deadline(), Some(4000));
        assert!(s.animating(2000));
        assert_eq!(s.tick(3999).1, vec![]);
        assert_eq!(s.tick(4000).1, vec![OverlayEvent::ReviewApproved]);
        assert!(s.review().is_none());
        assert_eq!(s.tick(5000).1, vec![]);
        assert_eq!(
            s.press(Button::Approve, 5001).1,
            None,
            "nothing left to approve"
        );
    }

    #[test]
    fn review_without_countdown_waits_for_a_press() {
        let mut s = Scene::new();
        s.apply(OverlayCmd::Phase(Phase::Review), 0);
        s.apply(
            OverlayCmd::Review {
                prompt: "Delete 3 files?".into(),
                seconds: 0,
            },
            0,
        );
        assert_eq!(s.review().unwrap().deadline_ms(), None);
        assert_eq!(s.review().unwrap().remaining(1_000_000), 1.0);
        assert_eq!(s.tick(1_000_000).1, vec![]);
        assert_eq!(
            s.press(Button::Cancel, 1_000_001),
            (Dirty::REVIEW, Some(OverlayEvent::ReviewCancelled))
        );
        assert!(s.review().is_none());

        s.apply(
            OverlayCmd::Review {
                prompt: "Again?".into(),
                seconds: 0,
            },
            2_000_000,
        );
        assert_eq!(
            s.press(Button::Approve, 2_000_001),
            (Dirty::REVIEW, Some(OverlayEvent::ReviewApproved))
        );
    }

    #[test]
    fn review_closed_by_the_app_sends_no_event() {
        let mut s = Scene::new();
        s.apply(
            OverlayCmd::Review {
                prompt: "Pay?".into(),
                seconds: 2,
            },
            0,
        );
        assert!(s.apply(OverlayCmd::ReviewClosed, 500).has(Dirty::REVIEW));
        assert_eq!(s.tick(5000).1, vec![]);
        assert_eq!(s.apply(OverlayCmd::ReviewClosed, 5001), Dirty::NONE);
    }

    #[test]
    fn stop_press_always_delivers_and_shows_stopping_until_the_next_phase() {
        let mut s = Scene::new();
        assert_eq!(s.press(Button::Stop, 0).1, None, "no controls while hidden");
        s.apply(OverlayCmd::Phase(Phase::Acting), 0);
        assert_eq!(
            s.press(Button::Stop, 10),
            (Dirty::PHASE, Some(OverlayEvent::Stop))
        );
        assert_eq!(s.label(), "Stopping");
        assert_eq!(s.press(Button::Stop, 20).1, Some(OverlayEvent::Stop));
        // Even the same phase again clears the "Stopping" word.
        assert!(s
            .apply(OverlayCmd::Phase(Phase::Acting), 30)
            .has(Dirty::PHASE));
        assert_eq!(s.label(), "Acting");
        s.press(Button::Stop, 40);
        s.apply(OverlayCmd::Phase(Phase::Stopped), 50);
        assert_eq!(s.label(), "Stopped");
    }

    #[test]
    fn hide_clears_everything_and_a_new_phase_starts_clean() {
        let mut s = Scene::new();
        s.apply(OverlayCmd::Phase(Phase::Acting), 0);
        s.apply(cursor(5, 5, 0, true), 0);
        s.apply(OverlayCmd::Caption(Some("hi".into())), 0);
        s.apply(
            OverlayCmd::Mark {
                rect: Rect::new(0, 0, 4, 4),
                shape: MarkShape::Circle,
                label: None,
            },
            0,
        );
        s.apply(
            OverlayCmd::Review {
                prompt: "ok?".into(),
                seconds: 5,
            },
            0,
        );
        assert_eq!(s.apply(OverlayCmd::Hide, 100), Dirty::ALL);
        assert!(!s.visible() && s.caption().is_none() && s.marks().is_empty());
        assert!(s.review().is_none() && s.glide().is_none() && s.ripples().is_empty());
        assert_eq!(
            s.tick(60_000).1,
            vec![],
            "a hidden review never approves itself"
        );
        assert!(!s.animating(200));
        assert_eq!(s.apply(OverlayCmd::Hide, 300), Dirty::NONE);
        s.apply(OverlayCmd::Phase(Phase::Listening), 1000);
        assert_eq!(s.glow(1000).opacity, 0.0, "fades in again");
        assert!(s.frame(1000).cursor.is_none());
    }

    #[test]
    fn frames_are_deterministic() {
        let run = || {
            let mut s = Scene::new();
            s.apply(OverlayCmd::Phase(Phase::Thinking), 5);
            s.apply(cursor(1, 2, 0, false), 6);
            s.apply(cursor(640, 480, 333, true), 40);
            s.apply(
                OverlayCmd::Caption(Some("Looking for the Send button".into())),
                41,
            );
            s.tick(200);
            (0..2000)
                .step_by(37)
                .map(|t| s.frame(t))
                .collect::<Vec<_>>()
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn mark_sample_follows_the_phase() {
        let mut s = Scene::new();
        s.apply(OverlayCmd::Phase(Phase::Thinking), 0);
        let a = s.mark_sample(0);
        let b = s.mark_sample(theme::ORBIT_MS as u64 / 2);
        assert_eq!(a.motion, MarkMotion::Orbit);
        assert!(a.turn.abs() < 1e-3 && (b.turn - 0.5).abs() < 1e-2);
        s.apply(OverlayCmd::Phase(Phase::Paused), 10);
        assert_eq!(s.mark_sample(20).motion, MarkMotion::Bars);
        assert!(!s.animating(2000), "paused is still");
    }

    #[test]
    fn reduce_motion_stills_the_glow_and_the_mark_but_keeps_colour_and_word() {
        let mut s = Scene::new();
        assert_eq!(
            s.set_reduce_motion(true),
            Dirty::NONE,
            "nothing to redraw while hidden"
        );
        s.apply(OverlayCmd::Phase(Phase::Thinking), 0);
        let peak = theme::phase_style(&Phase::Thinking).peak;
        for t in (1000..4000).step_by(53) {
            assert!((s.glow(t).opacity - peak).abs() < 1e-3, "steady at {t}");
        }
        assert_eq!(s.mark_sample(500).motion, MarkMotion::Rest);
        assert_eq!(s.label(), "Thinking");
        assert_eq!(
            s.glow(1000).color,
            theme::phase_style(&Phase::Thinking).color
        );
        assert!(!s.animating(2000));
        // The cursor still glides.
        s.apply(cursor(0, 0, 0, false), 2000);
        s.apply(cursor(100, 0, 200, false), 2000);
        assert!(s.gliding(2100) && s.animating(2100) && !s.gliding(2200));
        // The setting survives Hide, and turning it off brings the motion back.
        s.apply(OverlayCmd::Hide, 3000);
        assert!(s.reduce_motion());
        s.apply(OverlayCmd::Phase(Phase::Thinking), 4000);
        assert_eq!(s.set_reduce_motion(false), Dirty::PHASE);
        assert_eq!(s.mark_sample(4100).motion, MarkMotion::Orbit);
        assert_eq!(s.set_reduce_motion(false), Dirty::NONE);
    }

    #[test]
    fn bezier_endpoints_monotonic_and_linear_case() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert_eq!(ease(-3.0), 0.0);
        assert_eq!(ease(7.0), 1.0);
        let mut last = 0.0;
        for i in 0..=100 {
            let v = ease(i as f32 / 100.0);
            assert!(v >= last - 1e-4 && (0.0..=1.0).contains(&v));
            last = v;
        }
        for i in 0..=10 {
            let x = i as f32 / 10.0;
            assert!((cubic_bezier([0.25, 0.25, 0.75, 0.75], x) - x).abs() < 1e-3);
        }
    }
}
