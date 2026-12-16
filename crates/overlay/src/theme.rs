// OpenDive's own look: colours, sizes and timings shared by every presenter.
// Invariants: sizes are in "dp" (points on macOS, 96-dpi pixels on Windows) and are multiplied by
// the display scale by the presenter; nothing here depends on an OS. The palette is a warm signal
// amber on graphite with one colour per phase, and every phase also differs by word and motion,
// never by colour alone.

use opendive_core::overlay::Phase;

/// An sRGB colour, 0..=255 per channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// Channels as 0.0..=1.0.
    pub fn f32(self) -> [f32; 3] {
        [
            self.0 as f32 / 255.0,
            self.1 as f32 / 255.0,
            self.2 as f32 / 255.0,
        ]
    }
}

/// The accent: warm signal amber.
pub const ACCENT: Rgb = Rgb(0xFF, 0xB0, 0x20);
/// Plates, outlines and the pill background.
pub const GRAPHITE: Rgb = Rgb(0x16, 0x18, 0x1D);
/// Hairlines on graphite.
pub const GRAPHITE_EDGE: Rgb = Rgb(0x3A, 0x3F, 0x49);
/// Raised controls on graphite (the Cancel button, the Stop button's rest state).
pub const GRAPHITE_RAISED: Rgb = Rgb(0x2B, 0x2F, 0x37);
/// Text on graphite.
pub const INK: Rgb = Rgb(0xF4, 0xF1, 0xEA);
/// Secondary text on graphite.
pub const INK_DIM: Rgb = Rgb(0xA9, 0xAD, 0xB6);
/// The Stop control.
pub const STOP: Rgb = Rgb(0xFF, 0x5A, 0x4F);

/// How the small ring mark in the pill moves in a phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkMotion {
    /// Open ring, dot at rest.
    Rest,
    /// Open ring whose dot fades in and out.
    Breathe,
    /// The dot travels around the ring.
    Orbit,
    /// Closed ring, dot in the centre.
    Solid,
    /// Two upright bars (paused).
    Bars,
}

/// How one phase looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhaseStyle {
    /// The word shown in the pill.
    pub label: &'static str,
    /// Glow and mark colour.
    pub color: Rgb,
    /// Peak glow opacity, 0 = no glow in this phase.
    pub peak: f32,
    /// Lowest glow opacity as a fraction of the peak (1 = steady).
    pub floor: f32,
    /// Length of one glow cycle in milliseconds; 0 = steady.
    pub period_ms: u32,
    /// For phases that end a session: hold the glow this long, then fade it out. 0 = stays.
    pub linger_ms: u32,
    /// Motion of the ring mark in the pill.
    pub mark: MarkMotion,
}

/// The style of a phase.
pub fn phase_style(phase: &Phase) -> PhaseStyle {
    let s = |label, color, peak, floor, period_ms, linger_ms, mark| PhaseStyle {
        label,
        color,
        peak,
        floor,
        period_ms,
        linger_ms,
        mark,
    };
    match phase {
        Phase::Idle => s("Ready", INK_DIM, 0.0, 1.0, 0, 0, MarkMotion::Rest),
        Phase::Listening => s(
            "Listening",
            Rgb(0x4F, 0xD6, 0xBE),
            0.55,
            0.45,
            2600,
            0,
            MarkMotion::Breathe,
        ),
        Phase::Thinking => s("Thinking", ACCENT, 0.75, 0.35, 1500, 0, MarkMotion::Orbit),
        Phase::Acting => s(
            "Acting",
            Rgb(0xFF, 0x7A, 0x1A),
            0.95,
            0.80,
            900,
            0,
            MarkMotion::Solid,
        ),
        Phase::Paused => s(
            "Paused",
            Rgb(0xA9, 0xAD, 0xB6),
            0.40,
            1.0,
            0,
            0,
            MarkMotion::Bars,
        ),
        Phase::Review => s(
            "Needs your OK",
            Rgb(0xB9, 0x8C, 0xFF),
            0.90,
            0.30,
            1900,
            0,
            MarkMotion::Breathe,
        ),
        Phase::Asking => s(
            "Asking you",
            Rgb(0xFF, 0x6F, 0xA8),
            0.85,
            0.40,
            1200,
            0,
            MarkMotion::Breathe,
        ),
        Phase::Done => s(
            "Done",
            Rgb(0x52, 0xD9, 0x8F),
            0.80,
            1.0,
            0,
            700,
            MarkMotion::Solid,
        ),
        Phase::Stopped => s(
            "Stopped",
            Rgb(0xA9, 0xAD, 0xB6),
            0.50,
            1.0,
            0,
            500,
            MarkMotion::Bars,
        ),
        Phase::Failed => s(
            "Failed",
            Rgb(0xFF, 0x5A, 0x4F),
            0.90,
            1.0,
            0,
            900,
            MarkMotion::Rest,
        ),
    }
}

// ---- timings (milliseconds) ----

/// Fade-in of the whole overlay when a session starts.
pub const FADE_IN_MS: u32 = 280;
/// Fade-out of the glow after a session-ending phase has lingered.
pub const FADE_OUT_MS: u32 = 600;
/// Length of the click ripple.
pub const RIPPLE_MS: u32 = 460;
/// One turn of the orbiting dot in the pill mark.
pub const ORBIT_MS: u32 = 1100;
/// Draw-on time of an annotation.
pub const MARK_DRAW_MS: u32 = 240;
/// The cursor's glide curve as cubic-bezier control points (x1, y1, x2, y2): quick start, soft
/// landing. Both presenters use exactly this curve.
pub const GLIDE_CURVE: [f32; 4] = [0.4, 0.0, 0.2, 1.0];

// ---- sizes (dp) ----

/// Depth of the edge glow.
pub const GLOW_DEPTH: f32 = 34.0;
/// Width of the solid hairline at the very edge of the screen.
pub const GLOW_LINE: f32 = 2.0;
/// Radius of the agent cursor's ring.
pub const CURSOR_R: f32 = 9.0;
/// Stroke of the cursor ring.
pub const CURSOR_STROKE: f32 = 2.6;
/// Extra dark outline on each side of the cursor ring.
pub const CURSOR_OUTLINE: f32 = 1.5;
/// Length of the cursor's direction tick.
pub const CURSOR_TICK: f32 = 7.0;
/// Ripple radius at its start and at its end.
pub const RIPPLE_R0: f32 = 8.0;
pub const RIPPLE_R1: f32 = 34.0;
/// Half the side of the square sprite that holds the cursor and its ripple.
pub const CURSOR_SPRITE_HALF: f32 = 40.0;
/// Annotation stroke and its dark outline.
pub const MARK_STROKE: f32 = 3.0;
pub const MARK_OUTLINE: f32 = 1.5;
/// Space between an annotated rectangle and the shape around it.
pub const MARK_PAD: f32 = 6.0;
/// Corner radius of plates, cards and boxes.
pub const CORNER: f32 = 12.0;
/// Caption text size and the widest a caption line may be.
pub const CAPTION_FONT: f32 = 16.0;
pub const CAPTION_MAX_W: f32 = 720.0;
/// Distance of the caption plate from the bottom of the display.
pub const CAPTION_BOTTOM: f32 = 96.0;
/// Label text size (annotations) and pill text size.
pub const LABEL_FONT: f32 = 13.0;
pub const PILL_FONT: f32 = 13.0;
/// Distance of the pill from the top of the display's usable area.
pub const PILL_TOP: f32 = 10.0;
