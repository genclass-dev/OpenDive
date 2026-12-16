// The macOS presenter: AppKit panels with Core Animation layers.
// Invariants: every AppKit and Core Animation call happens on the main thread (commands arrive
// through the main dispatch queue); the canvas panels ignore the mouse, never become key or main
// and never activate the app; only the pill panel takes clicks, and it does so without taking
// focus; motion (glide, glow, ripple, countdown) is handed to the compositor as animations, the
// main thread only wakes for commands and for the scene's deadlines; nothing here panics on an
// OS failure. Layer geometry is computed with y up by hand (no flipped layers), so text and
// gradients have one well-defined orientation.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::{null, NonNull};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy,
    NSApplicationDidChangeScreenParametersNotification, NSBackingStoreType, NSColor, NSEvent,
    NSFont, NSFontAttributeName, NSFontWeight, NSFontWeightMedium, NSFontWeightRegular,
    NSFontWeightSemibold, NSPanel, NSScreen, NSScreenSaverWindowLevel, NSStringDrawingOptions,
    NSStringNSExtendedStringDrawing, NSView, NSWindowAnimationBehavior, NSWindowCollectionBehavior,
    NSWindowSharingType, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CFType, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGColor, CGMutablePath, CGPath};
use objc2_foundation::{
    ns_string, NSArray, NSDictionary, NSNotification, NSNotificationCenter, NSNumber, NSRect,
    NSSize, NSString, NSValue,
};
use objc2_quartz_core::{
    kCAAlignmentCenter, kCAAlignmentLeft, kCAFillModeBackwards, kCALineCapRound, kCALineJoinRound,
    kCAMediaTimingFunctionEaseInEaseOut, kCAMediaTimingFunctionEaseOut,
    kCAMediaTimingFunctionLinear, kCATruncationEnd, CABasicAnimation, CACurrentMediaTime,
    CAGradientLayer, CALayer, CAMediaTiming, CAMediaTimingFunction, CAShapeLayer, CATextLayer,
    CATransaction,
};
use opendive_core::clock::now_ms;
use opendive_core::overlay::MarkShape;
use opendive_core::types::Rect;
use opendive_core::Result;

use crate::layout::{self, PillLayout, RectF, ReviewMetrics};
use crate::scene::{Button, Dirty, OverlayEvent, PointF, Scene};
use crate::theme::{self, MarkMotion, Rgb};
use crate::{Msg, Shared};

thread_local! {
    /// The presenters of this process, by overlay id. Main thread only.
    static PRESENTERS: RefCell<HashMap<u64, Presenter>> = RefCell::new(HashMap::new());
    /// Keeps the display-change observer registered for the life of the process.
    static SCREEN_OBSERVER: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>> = const { RefCell::new(None) };
}

/// Rebuild the panels as soon as displays are added, removed, rearranged or change resolution.
/// (Every batch of commands also checks, so this only matters while the overlay is idle.)
fn watch_screens() {
    SCREEN_OBSERVER.with(|slot| {
        if slot.borrow().is_some() {
            return;
        }
        let block = RcBlock::new(|_note: NonNull<NSNotification>| {
            PRESENTERS.with(|cell| {
                if let Ok(mut map) = cell.try_borrow_mut() {
                    let now = now_ms();
                    for p in map.values_mut() {
                        p.sync_screens(now);
                        p.arm(now);
                    }
                }
            });
        });
        // SAFETY: the name is AppKit's own constant; with no queue the block runs on the posting
        // thread, which for this notification is the main thread; the block is copied by the
        // centre and the token keeps the registration alive.
        let token = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSApplicationDidChangeScreenParametersNotification),
                None,
                None,
                &block,
            )
        };
        *slot.borrow_mut() = Some(token);
    });
}

pub(crate) fn start(shared: &Arc<Shared>) -> Result<()> {
    // Build the windows ahead of the first command so the first Phase shows without delay.
    wake(shared);
    Ok(())
}

pub(crate) fn wake(shared: &Arc<Shared>) {
    if shared.wake_pending.swap(true, Ordering::AcqRel) {
        return;
    }
    let shared = shared.clone();
    DispatchQueue::main().exec_async(move || drain(&shared));
}

fn drain(shared: &Arc<Shared>) {
    shared.wake_pending.store(false, Ordering::Release);
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    PRESENTERS.with(|cell| {
        let Ok(mut map) = cell.try_borrow_mut() else {
            // Re-entered from inside a presenter call; try again on the next loop turn.
            wake(shared);
            return;
        };
        let msgs = shared.take();
        watch_screens();
        let presenter = map
            .entry(shared.id)
            .or_insert_with(|| Presenter::new(mtm, shared.clone(), false));
        if presenter.handle(msgs) {
            if let Some(p) = map.remove(&shared.id) {
                p.close();
            }
        }
    });
}

fn with_presenter(id: u64, f: impl FnOnce(&mut Presenter)) {
    PRESENTERS.with(|cell| {
        if let Ok(mut map) = cell.try_borrow_mut() {
            if let Some(p) = map.get_mut(&id) {
                f(p);
            }
        }
    });
}

pub(crate) fn run_app<F: FnOnce() + Send + 'static>(f: F) -> ! {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("opendive-overlay: run_app must be called on the main thread");
        std::process::exit(1);
    };
    let app = NSApplication::sharedApplication(mtm);
    // An accessory app: no Dock icon, no menu bar, never activated by showing a panel.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    if let Err(e) = std::thread::Builder::new()
        .name("opendive-app".into())
        .spawn(f)
    {
        eprintln!("opendive-overlay: could not start the worker thread: {e}");
        std::process::exit(1);
    }
    app.run();
    std::process::exit(0)
}

pub(crate) fn quit() {
    DispatchQueue::main().exec_async(|| {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        PRESENTERS.with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut() {
                for (_, p) in map.drain() {
                    p.close();
                }
            }
        });
        NSApplication::sharedApplication(mtm).terminate(None);
    });
}

// ---- small helpers ----

fn cg(c: Rgb, alpha: f32) -> CFRetained<CGColor> {
    let [r, g, b] = c.f32();
    CGColor::new_srgb(r as CGFloat, g as CGFloat, b as CGFloat, alpha as CGFloat)
}

fn cg_obj(c: &CGColor) -> &AnyObject {
    let t: &CFType = c;
    t.as_ref()
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(w.max(0.0), h.max(0.0)))
}

/// Run `f` with implicit layer animations off.
fn no_anim<R>(f: impl FnOnce() -> R) -> R {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    let r = f();
    CATransaction::commit();
    r
}

fn circle_path(cx: f64, cy: f64, r: f64) -> CFRetained<CGPath> {
    // SAFETY: a null transform means identity; the rectangle is finite.
    unsafe { CGPath::with_ellipse_in_rect(rect(cx - r, cy - r, 2.0 * r, 2.0 * r), null()) }
}

fn ellipse_path(r: CGRect) -> CFRetained<CGPath> {
    // SAFETY: as in `circle_path`.
    unsafe { CGPath::with_ellipse_in_rect(r, null()) }
}

fn round_rect_path(r: CGRect, radius: f64) -> CFRetained<CGPath> {
    // CoreGraphics asserts when a corner is larger than half a side.
    let rad = radius
        .min(r.size.width / 2.0)
        .min(r.size.height / 2.0)
        .max(0.0);
    // SAFETY: a null transform means identity; the radius was clamped to what the call accepts.
    unsafe { CGPath::with_rounded_rect(r, rad, rad, null()) }
}

fn polyline_path(parts: &[&[(f64, f64)]]) -> CFRetained<CGMutablePath> {
    let p = CGMutablePath::new();
    for line in parts {
        for (i, (x, y)) in line.iter().enumerate() {
            // SAFETY: `p` is a live mutable path; a null transform means identity.
            unsafe {
                if i == 0 {
                    CGMutablePath::move_to_point(Some(&p), null(), *x, *y);
                } else {
                    CGMutablePath::add_line_to_point(Some(&p), null(), *x, *y);
                }
            }
        }
    }
    p
}

/// An arc around (cx, cy), angles in radians with y up, drawn clockwise from `a0` to `a1`.
fn arc_path(cx: f64, cy: f64, r: f64, a0: f64, a1: f64) -> CFRetained<CGMutablePath> {
    let p = CGMutablePath::new();
    // SAFETY: `p` is a live mutable path; a null transform means identity.
    unsafe { CGMutablePath::add_arc(Some(&p), null(), cx, cy, r, a0, a1, true) };
    p
}

fn shape(
    path: &CGPath,
    stroke: Option<&CGColor>,
    fill: Option<&CGColor>,
    width: f64,
    scale: f64,
) -> Retained<CAShapeLayer> {
    let s = CAShapeLayer::new();
    s.setPath(Some(path));
    s.setStrokeColor(stroke);
    s.setFillColor(fill);
    s.setLineWidth(width);
    // SAFETY: reading framework constants.
    unsafe {
        s.setLineCap(kCALineCapRound);
        s.setLineJoin(kCALineJoinRound);
    }
    s.setContentsScale(scale);
    s
}

fn plate(frame: CGRect, bg: &CGColor, radius: f64, border: Option<&CGColor>) -> Retained<CALayer> {
    let l = CALayer::new();
    l.setFrame(frame);
    l.setBackgroundColor(Some(bg));
    l.setCornerRadius(radius);
    if let Some(b) = border {
        l.setBorderWidth(1.0);
        l.setBorderColor(Some(b));
    }
    l
}

fn basic(
    key: &NSString,
    from: &AnyObject,
    to: &AnyObject,
    secs: f64,
) -> Retained<CABasicAnimation> {
    let a = CABasicAnimation::animationWithKeyPath(Some(key));
    // SAFETY: the values are NSNumber or NSValue objects of the type the key path animates.
    unsafe {
        a.setFromValue(Some(from));
        a.setToValue(Some(to));
    }
    a.setDuration(secs);
    a
}

fn num(v: f64) -> Retained<NSNumber> {
    NSNumber::numberWithDouble(v)
}

fn point_value(p: CGPoint) -> Retained<NSValue> {
    // SAFETY: wraps a plain point by value.
    unsafe { NSValue::valueWithPoint(p) }
}

fn weight(w: &'static NSFontWeight) -> NSFontWeight {
    *w
}

/// The fonts the overlay uses, made once.
struct Fonts {
    caption: Retained<NSFont>,
    strong: Retained<NSFont>,
    body: Retained<NSFont>,
    small: Retained<NSFont>,
}

impl Fonts {
    fn new() -> Self {
        // SAFETY: reading AppKit's font-weight constants.
        let (regular, medium, semibold) = unsafe {
            (
                weight(&NSFontWeightRegular),
                weight(&NSFontWeightMedium),
                weight(&NSFontWeightSemibold),
            )
        };
        Self {
            caption: NSFont::systemFontOfSize_weight(theme::CAPTION_FONT as CGFloat, medium),
            strong: NSFont::systemFontOfSize_weight(theme::PILL_FONT as CGFloat, semibold),
            body: NSFont::systemFontOfSize_weight(theme::PILL_FONT as CGFloat, regular),
            small: NSFont::systemFontOfSize_weight(10.5, semibold),
        }
    }
}

/// Size of `text` in `font`, wrapped at `max_w`.
fn measure(text: &str, font: &NSFont, max_w: f64) -> (f64, f64) {
    let ns = NSString::from_str(text);
    let font_obj: &AnyObject = font;
    // SAFETY: reading a framework constant; the dictionary maps the font key to an NSFont, which
    // is the type that key requires.
    let r = unsafe {
        let attrs = NSDictionary::from_slices(&[NSFontAttributeName], &[font_obj]);
        ns.boundingRectWithSize_options_attributes_context(
            NSSize::new(max_w, 100_000.0),
            NSStringDrawingOptions::UsesLineFragmentOrigin
                | NSStringDrawingOptions::UsesFontLeading,
            Some(&attrs),
            None,
        )
    };
    (r.size.width.ceil() + 2.0, r.size.height.ceil() + 2.0)
}

fn text_layer(
    text: &str,
    font: &NSFont,
    color: &CGColor,
    scale: f64,
    center: bool,
    wrap: bool,
) -> Retained<CATextLayer> {
    let t = CATextLayer::new();
    let ns = NSString::from_str(text);
    let obj: &AnyObject = &ns;
    // SAFETY: `string` accepts an NSString; `font` accepts a CTFont, and NSFont is toll-free
    // bridged to it, so the pointer cast names the same object.
    unsafe {
        t.setString(Some(obj));
        t.setFont(Some(&*(font as *const NSFont as *const CFType)));
        t.setAlignmentMode(if center {
            kCAAlignmentCenter
        } else {
            kCAAlignmentLeft
        });
        t.setTruncationMode(kCATruncationEnd);
    }
    t.setFontSize(font.pointSize());
    t.setForegroundColor(Some(color));
    t.setContentsScale(scale);
    t.setWrapped(wrap);
    t
}

// ---- screens ----

#[derive(Clone, Debug, PartialEq)]
struct ScreenInfo {
    /// AppKit coordinates (origin bottom-left of the primary display, y up).
    frame: NSRect,
    /// Desktop units (origin top-left of the primary display, y down).
    bounds: Rect,
    /// The part not covered by the menu bar and the Dock, in desktop units.
    usable: Rect,
    scale: f64,
}

fn read_screens(mtm: MainThreadMarker) -> Vec<ScreenInfo> {
    let screens = NSScreen::screens(mtm);
    let n = screens.count();
    if n == 0 {
        return Vec::new();
    }
    // The first screen is the primary one: its top edge is desktop y = 0.
    let primary_h = screens.objectAtIndex(0).frame().size.height;
    let to_desktop = |r: NSRect| {
        Rect::new(
            r.origin.x.round() as i32,
            (primary_h - (r.origin.y + r.size.height)).round() as i32,
            r.size.width.round() as i32,
            r.size.height.round() as i32,
        )
    };
    (0..n)
        .map(|i| {
            let s = screens.objectAtIndex(i);
            let frame = s.frame();
            ScreenInfo {
                frame,
                bounds: to_desktop(frame),
                usable: to_desktop(s.visibleFrame()),
                scale: s.backingScaleFactor(),
            }
        })
        .collect()
}

fn make_panel(
    mtm: MainThreadMarker,
    frame: NSRect,
    takes_clicks: bool,
    level: isize,
) -> Retained<NSPanel> {
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        mtm.alloc(),
        frame,
        style,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: we keep the only strong reference and close the panel ourselves; without this,
    // AppKit would release it a second time on close.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setIgnoresMouseEvents(!takes_clicks);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    // Never in screenshots or screen recordings, so the model does not see its own overlay.
    // OPENDIVE_OVERLAY_RECORDABLE=1 lets a screen recorder see it, for making demo videos;
    // the model still does not, because the backend leaves this process out of what it reads.
    if std::env::var_os("OPENDIVE_OVERLAY_RECORDABLE").is_none() {
        panel.setSharingType(NSWindowSharingType::None);
    }
    panel.setHidesOnDeactivate(false);
    panel.setFloatingPanel(true);
    panel.setBecomesKeyOnlyIfNeeded(true);
    panel.setWorksWhenModal(true);
    panel.setCanHide(false);
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    // Last: making a panel floating resets its level to the floating level.
    panel.setLevel(level);
    panel
}

/// Give `view` a layer we own as its root and return it.
fn host_layer(view: &NSView) -> Retained<CALayer> {
    let root = CALayer::new();
    // Layer-hosting: set the layer first, then ask for layer backing.
    view.setLayer(Some(&root));
    view.setWantsLayer(true);
    root
}

// ---- the canvas: one click-through panel per display ----

struct Canvas {
    info: ScreenInfo,
    panel: Retained<NSPanel>,
    root: Retained<CALayer>,
    glow: Retained<CALayer>,
    grads: Vec<Retained<CAGradientLayer>>,
    line: Retained<CALayer>,
    marks: Retained<CALayer>,
    mark_layers: Vec<Retained<CALayer>>,
    caption: Retained<CALayer>,
    cursor: Retained<CALayer>,
    ripples: Vec<(u64, Retained<CAShapeLayer>)>,
}

impl Canvas {
    fn new(mtm: MainThreadMarker, info: ScreenInfo) -> Self {
        let panel = make_panel(mtm, info.frame, false, NSScreenSaverWindowLevel);
        let (w, h) = (info.frame.size.width, info.frame.size.height);
        let view = NSView::initWithFrame(mtm.alloc(), rect(0.0, 0.0, w, h));
        let root = host_layer(&view);
        panel.setContentView(Some(&view));
        root.setFrame(rect(0.0, 0.0, w, h));

        // The edge glow: four gradient strips and a hairline, pulsed together through `glow`.
        let glow = CALayer::new();
        glow.setFrame(rect(0.0, 0.0, w, h));
        glow.setOpacity(0.0);
        let d = theme::GLOW_DEPTH as f64;
        let strips = [
            (rect(0.0, h - d, w, d), (0.5, 1.0), (0.5, 0.0)), // top
            (rect(0.0, 0.0, w, d), (0.5, 0.0), (0.5, 1.0)),   // bottom
            (rect(0.0, 0.0, d, h), (0.0, 0.5), (1.0, 0.5)),   // left
            (rect(w - d, 0.0, d, h), (1.0, 0.5), (0.0, 0.5)), // right
        ];
        let mut grads = Vec::with_capacity(4);
        for (frame, start, end) in strips {
            let g = CAGradientLayer::new();
            g.setFrame(frame);
            g.setStartPoint(CGPoint::new(start.0, start.1));
            g.setEndPoint(CGPoint::new(end.0, end.1));
            let stops = [num(0.0), num(0.3), num(1.0)];
            g.setLocations(Some(&NSArray::from_retained_slice(&stops)));
            glow.addSublayer(&g);
            grads.push(g);
        }
        let line = CALayer::new();
        line.setFrame(rect(0.0, 0.0, w, h));
        line.setBorderWidth(theme::GLOW_LINE as f64);
        glow.addSublayer(&line);
        root.addSublayer(&glow);

        let marks = CALayer::new();
        marks.setFrame(rect(0.0, 0.0, w, h));
        root.addSublayer(&marks);

        let caption = CALayer::new();
        caption.setHidden(true);
        root.addSublayer(&caption);

        let cursor = build_cursor(info.scale);
        cursor.setHidden(true);
        root.addSublayer(&cursor);

        Canvas {
            info,
            panel,
            root,
            glow,
            grads,
            line,
            marks,
            mark_layers: Vec::new(),
            caption,
            cursor,
            ripples: Vec::new(),
        }
    }

    /// A desktop point in this canvas's layer coordinates (y up).
    fn pt(&self, p: PointF) -> CGPoint {
        CGPoint::new(
            (p.x - self.info.bounds.x as f32) as f64,
            self.info.frame.size.height - (p.y - self.info.bounds.y as f32) as f64,
        )
    }

    /// A desktop rectangle in this canvas's layer coordinates (y up).
    fn rc(&self, r: RectF) -> CGRect {
        let top_left = self.pt(PointF::new(r.x, r.y));
        rect(top_left.x, top_left.y - r.h as f64, r.w as f64, r.h as f64)
    }
}

/// The agent's cursor: a hollow ring with a short tick toward the upper left and a centre dot.
/// Its hot spot is the centre of the ring, which sits at the layer's position.
fn build_cursor(scale: f64) -> Retained<CALayer> {
    let holder = CALayer::new();
    holder.setBounds(rect(0.0, 0.0, 0.0, 0.0));
    let r = theme::CURSOR_R as f64;
    let k = std::f64::consts::FRAC_1_SQRT_2;
    let (t0, t1) = (r + 1.0, r + theme::CURSOR_TICK as f64);
    let tick = polyline_path(&[&[(-t0 * k, t0 * k), (-t1 * k, t1 * k)]]);
    let ring = circle_path(0.0, 0.0, r);
    let dark = cg(theme::GRAPHITE, 0.92);
    let accent = cg(theme::ACCENT, 1.0);
    let outline_w = (theme::CURSOR_STROKE + 2.0 * theme::CURSOR_OUTLINE) as f64;
    holder.addSublayer(&shape(&ring, Some(&dark), None, outline_w, scale));
    holder.addSublayer(&shape(&tick, Some(&dark), None, outline_w, scale));
    holder.addSublayer(&shape(
        &ring,
        Some(&accent),
        None,
        theme::CURSOR_STROKE as f64,
        scale,
    ));
    holder.addSublayer(&shape(
        &tick,
        Some(&accent),
        None,
        theme::CURSOR_STROKE as f64,
        scale,
    ));
    let dot = shape(
        &circle_path(0.0, 0.0, 2.4),
        Some(&dark),
        Some(&accent),
        1.0,
        scale,
    );
    holder.addSublayer(&dot);
    holder
}

// ---- the pill: the one panel that takes clicks ----

struct PillIvars {
    overlay_id: u64,
}

define_class!(
    // SAFETY: NSView allows subclassing; the class is main-thread-only like its superclass and
    // does not implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OpenDivePillView"]
    #[ivars = PillIvars]
    struct PillView;

    impl PillView {
        // A click on the pill acts at once, without first bringing the app forward.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.pointer(event, true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.pointer(event, false);
        }
    }
);

impl PillView {
    fn new(mtm: MainThreadMarker, overlay_id: u64, frame: NSRect) -> Retained<Self> {
        let this = mtm.alloc::<PillView>().set_ivars(PillIvars { overlay_id });
        // SAFETY: NSView's designated initialiser, called once on a fresh allocation.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn pointer(&self, event: &NSEvent, down: bool) {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let h = self.bounds().size.height;
        let local = PointF::new(p.x as f32, (h - p.y) as f32);
        with_presenter(self.ivars().overlay_id, |pr| pr.pointer(local, down));
    }
}

struct Pill {
    panel: Retained<NSPanel>,
    root: Retained<CALayer>,
    layout: PillLayout,
    parts: Vec<Retained<CALayer>>,
    buttons: Vec<(Button, Retained<CALayer>)>,
}

// ---- the presenter ----

struct Presenter {
    mtm: MainThreadMarker,
    shared: Arc<Shared>,
    scene: Scene,
    fonts: Fonts,
    canvases: Vec<Canvas>,
    pill: Option<Pill>,
    /// The button the mouse went down on.
    pressed: Option<Button>,
    /// When the pending deadline timer fires, if one is pending.
    armed: Option<u64>,
    /// How many of the scene's marks are on screen (for adding only the new ones).
    marks_shown: usize,
    /// The canvas the caption is on, so a cursor move only redraws it when the display changes.
    caption_on: Option<usize>,
    /// True in the self-check: everything is built and laid out but no panel is ever shown.
    headless: bool,
}

impl Presenter {
    fn new(mtm: MainThreadMarker, shared: Arc<Shared>, headless: bool) -> Self {
        // Panels need the application object; creating it is harmless when a host already has.
        let _ = NSApplication::sharedApplication(mtm);
        let mut p = Presenter {
            mtm,
            shared,
            scene: Scene::new(),
            fonts: Fonts::new(),
            canvases: Vec::new(),
            pill: None,
            pressed: None,
            armed: None,
            marks_shown: 0,
            caption_on: None,
            headless,
        };
        p.sync_screens(now_ms());
        p
    }

    /// Apply queued messages. Returns true when the overlay was dropped.
    fn handle(&mut self, msgs: Vec<Msg>) -> bool {
        let now = now_ms();
        self.sync_screens(now);
        let calm = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        let dirty = self.scene.set_reduce_motion(calm);
        self.present(dirty, now, false);
        for msg in msgs {
            match msg {
                Msg::Cmd(cmd) => {
                    let dirty = self.scene.apply(cmd, now);
                    self.present(dirty, now, true);
                }
                Msg::Shutdown => return true,
            }
        }
        self.arm(now);
        false
    }

    fn close(self) {
        for c in &self.canvases {
            c.panel.orderOut(None);
            c.panel.close();
        }
        if let Some(p) = &self.pill {
            p.panel.orderOut(None);
            p.panel.close();
        }
    }

    /// Rebuild the panels when the display arrangement changed.
    fn sync_screens(&mut self, now: u64) {
        let infos = read_screens(self.mtm);
        if infos.len() == self.canvases.len()
            && infos.iter().zip(&self.canvases).all(|(a, c)| *a == c.info)
        {
            return;
        }
        for c in self.canvases.drain(..) {
            c.panel.orderOut(None);
            c.panel.close();
        }
        if let Some(p) = self.pill.take() {
            p.panel.orderOut(None);
            p.panel.close();
        }
        self.canvases = infos
            .into_iter()
            .map(|i| Canvas::new(self.mtm, i))
            .collect();
        self.marks_shown = 0;
        self.caption_on = None;
        if self.scene.visible() {
            self.present(Dirty::ALL, now, false);
        }
    }

    fn displays(&self) -> Vec<Rect> {
        self.canvases.iter().map(|c| c.info.bounds).collect()
    }

    /// Bring the windows in line with the scene after `dirty` changed. `fresh` is true when the
    /// change comes from a command that just arrived (so a new ripple belongs to it).
    fn present(&mut self, dirty: Dirty, now: u64, fresh: bool) {
        if dirty.is_empty() {
            return;
        }
        if dirty.has(Dirty::VISIBILITY) {
            if self.scene.visible() {
                self.show();
            } else {
                self.hide();
                return;
            }
        }
        if !self.scene.visible() {
            return;
        }
        if dirty.has(Dirty::PHASE) {
            self.update_glow(now);
        }
        if dirty.has(Dirty::PHASE) || dirty.has(Dirty::REVIEW) {
            self.rebuild_pill(now);
        }
        if dirty.has(Dirty::CURSOR) {
            self.update_cursor(now);
        }
        if dirty.has(Dirty::RIPPLE) && fresh {
            self.add_ripple();
        }
        if dirty.has(Dirty::CAPTION)
            || (dirty.has(Dirty::CURSOR) && self.caption_target() != self.caption_on)
        {
            self.update_caption();
        }
        if dirty.has(Dirty::MARKS) {
            self.update_marks();
        }
    }

    fn show(&mut self) {
        let fade = theme::FADE_IN_MS as f64 / 1000.0;
        for c in &self.canvases {
            c.root.addAnimation_forKey(
                &basic(ns_string!("opacity"), &num(0.0), &num(1.0), fade),
                Some(ns_string!("fadein")),
            );
            if !self.headless {
                // Shows the panel without activating the app or making the panel key.
                c.panel.orderFrontRegardless();
            }
        }
    }

    fn hide(&mut self) {
        for c in &mut self.canvases {
            c.panel.orderOut(None);
            for (_, l) in c.ripples.drain(..) {
                l.removeFromSuperlayer();
            }
            for l in c.mark_layers.drain(..) {
                l.removeFromSuperlayer();
            }
            no_anim(|| {
                c.cursor.setHidden(true);
                c.caption.setHidden(true);
                c.glow.removeAllAnimations();
                c.glow.setOpacity(0.0);
            });
        }
        self.marks_shown = 0;
        self.caption_on = None;
        self.pressed = None;
        if let Some(p) = &self.pill {
            p.panel.orderOut(None);
        }
    }

    // ---- glow ----

    fn update_glow(&mut self, _now: u64) {
        let st = self.scene.style();
        let (peak, low) = (st.peak as f64, (st.peak * st.floor) as f64);
        let colors = [cg(st.color, 0.85), cg(st.color, 0.26), cg(st.color, 0.0)];
        let objs: Vec<&AnyObject> = colors.iter().map(|c| cg_obj(c)).collect();
        let array = NSArray::from_slice(&objs);
        let edge = cg(st.color, 0.95);
        for c in &self.canvases {
            // The colour change cross-fades on the compositor.
            CATransaction::begin();
            CATransaction::setAnimationDuration(0.25);
            for g in &c.grads {
                // SAFETY: an array of CGColor objects is what `colors` takes.
                unsafe { g.setColors(Some(&array)) };
            }
            c.line.setBorderColor(Some(&edge));
            CATransaction::commit();

            c.glow.removeAnimationForKey(ns_string!("motion"));
            if st.peak <= 0.0 {
                c.glow.setOpacity(0.0);
            } else if st.period_ms > 0 {
                no_anim(|| c.glow.setOpacity(st.peak));
                let a = basic(
                    ns_string!("opacity"),
                    &num(low),
                    &num(peak),
                    st.period_ms as f64 / 2000.0,
                );
                a.setAutoreverses(true);
                a.setRepeatCount(f32::INFINITY);
                // SAFETY: reading a framework constant.
                a.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(unsafe {
                    kCAMediaTimingFunctionEaseInEaseOut
                })));
                c.glow.addAnimation_forKey(&a, Some(ns_string!("motion")));
            } else if st.linger_ms > 0 {
                // Hold, then fade out for good: the model value is the end state.
                no_anim(|| c.glow.setOpacity(0.0));
                let a = basic(
                    ns_string!("opacity"),
                    &num(peak),
                    &num(0.0),
                    theme::FADE_OUT_MS as f64 / 1000.0,
                );
                a.setBeginTime(CACurrentMediaTime() + st.linger_ms as f64 / 1000.0);
                // SAFETY: reading a framework constant.
                a.setFillMode(unsafe { kCAFillModeBackwards });
                c.glow.addAnimation_forKey(&a, Some(ns_string!("motion")));
            } else {
                c.glow.setOpacity(st.peak);
            }
        }
    }

    // ---- cursor and ripples ----

    fn update_cursor(&mut self, now: u64) {
        let Some(mut g) = self.scene.glide().copied() else {
            return;
        };
        if now.saturating_sub(g.start_ms) > 40 {
            // Not a command that just arrived (the overlay was shown or rebuilt after it): put
            // the cursor where it is now instead of replaying the glide.
            g.dur_ms = 0;
            if let Some(at) = self.scene.cursor_pos(now) {
                g.to = at;
            }
        }
        let [x1, y1, x2, y2] = theme::GLIDE_CURVE;
        let curve = CAMediaTimingFunction::functionWithControlPoints(x1, y1, x2, y2);
        for c in &self.canvases {
            let (from, to) = (c.pt(g.from), c.pt(g.to));
            no_anim(|| {
                c.cursor.setHidden(false);
                c.cursor.setPosition(to);
            });
            c.cursor.removeAnimationForKey(ns_string!("glide"));
            if g.dur_ms > 0 {
                let a = basic(
                    ns_string!("position"),
                    &point_value(from),
                    &point_value(to),
                    g.dur_ms as f64 / 1000.0,
                );
                a.setTimingFunction(Some(&curve));
                c.cursor.addAnimation_forKey(&a, Some(ns_string!("glide")));
            }
        }
    }

    /// Put the newest ripple on the compositor; it starts by itself when its glide lands.
    fn add_ripple(&mut self) {
        let Some(r) = self.scene.ripples().last().copied() else {
            return;
        };
        let now = now_ms();
        let delay = r.start_ms.saturating_sub(now) as f64 / 1000.0;
        let dur = theme::RIPPLE_MS as f64 / 1000.0;
        let (r0, r1) = (theme::RIPPLE_R0 as f64, theme::RIPPLE_R1 as f64);
        let ring = circle_path(0.0, 0.0, r1);
        let color = cg(theme::ACCENT, 1.0);
        let begin = CACurrentMediaTime() + delay;
        for c in &mut self.canvases {
            let l = shape(&ring, Some(&color), None, 3.0, c.info.scale);
            l.setBounds(rect(0.0, 0.0, 0.0, 0.0));
            l.setPosition(c.pt(PointF::from(r.at)));
            // Invisible outside the animation: before it begins and after it ends.
            l.setOpacity(0.0);
            // SAFETY: reading a framework constant.
            let ease_out =
                CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseOut });
            let grow = basic(ns_string!("transform.scale"), &num(r0 / r1), &num(1.0), dur);
            grow.setBeginTime(begin);
            grow.setTimingFunction(Some(&ease_out));
            let fade = basic(ns_string!("opacity"), &num(1.0), &num(0.0), dur);
            fade.setBeginTime(begin);
            // SAFETY: reading a framework constant.
            fade.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(unsafe {
                kCAMediaTimingFunctionLinear
            })));
            l.addAnimation_forKey(&grow, Some(ns_string!("grow")));
            l.addAnimation_forKey(&fade, Some(ns_string!("fade")));
            c.root.addSublayer(&l);
            c.ripples.push((r.start_ms + theme::RIPPLE_MS as u64, l));
        }
    }

    fn prune_ripples(&mut self, now: u64) {
        for c in &mut self.canvases {
            c.ripples.retain(|(end, l)| {
                if *end <= now {
                    l.removeFromSuperlayer();
                    false
                } else {
                    true
                }
            });
        }
    }

    // ---- caption ----

    /// The canvas the caption belongs on: the display the agent is working on, else the first.
    fn caption_target(&self) -> Option<usize> {
        self.scene.caption()?;
        let displays = self.displays();
        match self.scene.focus() {
            Some(p) => layout::display_for(&displays, p),
            None => (!displays.is_empty()).then_some(0),
        }
    }

    fn update_caption(&mut self) {
        let target = self.caption_target();
        self.caption_on = target;
        let text = self.scene.caption().map(str::to_string);
        for (i, c) in self.canvases.iter().enumerate() {
            let show = text.as_deref().filter(|_| Some(i) == target);
            let Some(text) = show else {
                c.caption.setHidden(true);
                continue;
            };
            let max_w = layout::caption_text_width(c.info.bounds, 1.0) as f64;
            let (tw, th) = measure(text, &self.fonts.caption, max_w);
            let plate_d = layout::caption_plate(c.info.bounds, tw as f32, th as f32, 1.0);
            let frame = c.rc(plate_d);
            no_anim(|| {
                c.caption.setFrame(frame);
                c.caption
                    .setBackgroundColor(Some(&cg(theme::GRAPHITE, 0.90)));
                c.caption.setCornerRadius(theme::CORNER as f64);
                c.caption.setBorderWidth(1.0);
                c.caption
                    .setBorderColor(Some(&cg(theme::GRAPHITE_EDGE, 0.95)));
                // SAFETY: replacing the sublayers with none; the old text layer is released.
                unsafe { c.caption.setSublayers(None) };
                let t = text_layer(
                    text,
                    &self.fonts.caption,
                    &cg(theme::INK, 1.0),
                    c.info.scale,
                    true,
                    true,
                );
                let (px, py) = (layout::CAPTION_PAD.0 as f64, layout::CAPTION_PAD.1 as f64);
                t.setFrame(rect(
                    px,
                    py,
                    frame.size.width - 2.0 * px,
                    frame.size.height - 2.0 * py,
                ));
                c.caption.addSublayer(&t);
                c.caption.setHidden(false);
            });
        }
    }

    // ---- annotations ----

    fn update_marks(&mut self) {
        let marks = self.scene.marks().to_vec();
        let displays = self.displays();
        // Only additions animate; anything else (clear, oldest dropped) redraws the set.
        let append = marks.len() > self.marks_shown && self.marks_shown > 0;
        if !append {
            for c in &mut self.canvases {
                for l in c.mark_layers.drain(..) {
                    l.removeFromSuperlayer();
                }
            }
            self.marks_shown = 0;
        }
        let first_new = self.marks_shown;
        for m in &marks[first_new..] {
            let Some(i) = layout::display_for(&displays, m.rect.center()) else {
                continue;
            };
            let layer = self.build_mark(i, m.rect, m.shape, m.label.as_deref());
            let c = &mut self.canvases[i];
            c.marks.addSublayer(&layer);
            c.mark_layers.push(layer);
        }
        self.marks_shown = marks.len();
    }

    fn build_mark(
        &self,
        canvas: usize,
        target: Rect,
        shape_kind: MarkShape,
        label: Option<&str>,
    ) -> Retained<CALayer> {
        let c = &self.canvases[canvas];
        let g = layout::mark_geom(target, shape_kind, c.info.bounds, 1.0);
        let holder = CALayer::new();
        holder.setFrame(rect(
            0.0,
            0.0,
            c.info.frame.size.width,
            c.info.frame.size.height,
        ));
        let path: CFRetained<CGPath> = match (shape_kind, g.arrow) {
            (MarkShape::Circle, _) => ellipse_path(c.rc(g.outline)),
            (MarkShape::Box, _) => round_rect_path(c.rc(g.outline), g.corner as f64),
            (MarkShape::Arrow, Some(a)) => {
                let p = |q: PointF| {
                    let v = c.pt(q);
                    (v.x, v.y)
                };
                let m = polyline_path(&[
                    &[p(a.tail), p(a.tip)],
                    &[p(a.head[0]), p(a.tip), p(a.head[1])],
                ]);
                // SAFETY: CGMutablePath is a CGPath; the retained pointer is passed on unchanged.
                unsafe { CFRetained::cast_unchecked(m) }
            }
            (MarkShape::Arrow, None) => ellipse_path(c.rc(g.outline)),
        };
        let dark = cg(theme::GRAPHITE, 0.85);
        let accent = cg(theme::ACCENT, 1.0);
        let under = shape(
            &path,
            Some(&dark),
            None,
            (theme::MARK_STROKE + 2.0 * theme::MARK_OUTLINE) as f64,
            c.info.scale,
        );
        let over = shape(
            &path,
            Some(&accent),
            None,
            theme::MARK_STROKE as f64,
            c.info.scale,
        );
        // Drawn on like a pen stroke.
        let draw = theme::MARK_DRAW_MS as f64 / 1000.0;
        for s in [&under, &over] {
            s.addAnimation_forKey(
                &basic(ns_string!("strokeEnd"), &num(0.0), &num(1.0), draw),
                Some(ns_string!("draw")),
            );
            holder.addSublayer(s);
        }
        if let Some(text) = label {
            let (tw, th) = measure(text, &self.fonts.strong, 360.0);
            let plate_d = layout::label_plate(g.label, tw as f32, th as f32, c.info.bounds, 1.0);
            let frame = c.rc(plate_d);
            let pl = plate(
                frame,
                &cg(theme::GRAPHITE, 0.92),
                7.0,
                Some(&cg(theme::ACCENT, 0.9)),
            );
            let t = text_layer(
                text,
                &self.fonts.strong,
                &cg(theme::INK, 1.0),
                c.info.scale,
                true,
                true,
            );
            let (px, py) = (layout::LABEL_PAD.0 as f64, layout::LABEL_PAD.1 as f64);
            t.setFrame(rect(
                px,
                py,
                frame.size.width - 2.0 * px,
                frame.size.height - 2.0 * py,
            ));
            pl.addSublayer(&t);
            pl.addAnimation_forKey(
                &basic(ns_string!("opacity"), &num(0.0), &num(1.0), draw),
                Some(ns_string!("draw")),
            );
            holder.addSublayer(&pl);
        }
        holder
    }

    // ---- pill and review card ----

    fn rebuild_pill(&mut self, now: u64) {
        let Some(main) = self.canvases.first().map(|c| c.info.clone()) else {
            return;
        };
        let scene = &self.scene;
        let label = scene.label();
        let (label_w, label_h) = measure(label, &self.fonts.strong, 400.0);
        let review = scene.review().cloned();
        let prompt_size = review.as_ref().map(|r| {
            measure(
                &r.prompt,
                &self.fonts.body,
                layout::review_text_width(1.0) as f64,
            )
        });
        let metrics = review
            .as_ref()
            .zip(prompt_size)
            .map(|(r, (_, h))| ReviewMetrics {
                prompt_h: h as f32,
                countdown: r.seconds > 0,
            });
        let lay = layout::pill_layout(1.0, label_w as f32, metrics);
        let origin = lay.origin_on(main.usable, 1.0);
        // Desktop (top-left, y down) to AppKit (bottom-left, y up), through the primary display.
        let primary_top = main.frame.origin.y + main.frame.size.height + main.bounds.y as f64;
        let frame = rect(
            origin.x as f64,
            primary_top - (origin.y + lay.h) as f64,
            lay.w as f64,
            lay.h as f64,
        );
        let (w, h) = (lay.w as f64, lay.h as f64);
        // Layout rectangles are y down; layers are y up.
        let fl = |r: RectF| rect(r.x as f64, h - (r.y + r.h) as f64, r.w as f64, r.h as f64);
        let scale = main.scale;

        if self.pill.is_none() {
            let panel = make_panel(self.mtm, frame, true, NSScreenSaverWindowLevel + 1);
            let view = PillView::new(self.mtm, self.shared.id, rect(0.0, 0.0, w, h));
            let root = host_layer(&view);
            panel.setContentView(Some(&view));
            self.pill = Some(Pill {
                panel,
                root,
                layout: lay,
                parts: Vec::new(),
                buttons: Vec::new(),
            });
        }
        let fonts = &self.fonts;
        let Some(pill) = self.pill.as_mut() else {
            return;
        };
        pill.layout = lay;
        pill.panel.setFrame_display(frame, true);
        for l in pill.parts.drain(..) {
            l.removeFromSuperlayer();
        }
        pill.buttons.clear();
        let mut parts: Vec<Retained<CALayer>> = Vec::new();
        let mut buttons: Vec<(Button, Retained<CALayer>)> = Vec::new();

        let ink = cg(theme::INK, 1.0);
        let edge = cg(theme::GRAPHITE_EDGE, 1.0);
        parts.push(plate(
            rect(0.0, 0.0, w, h),
            &cg(theme::GRAPHITE, 0.95),
            theme::CORNER as f64,
            Some(&edge),
        ));

        // The ring mark.
        let st = scene.style();
        let mc = CGPoint::new(lay.mark_center.x as f64, h - lay.mark_center.y as f64);
        let mr = lay.mark_r as f64;
        let mark_color = cg(st.color, 1.0);
        let mark = CALayer::new();
        mark.setBounds(rect(0.0, 0.0, 0.0, 0.0));
        mark.setPosition(mc);
        let tau = std::f64::consts::TAU;
        let top = std::f64::consts::FRAC_PI_2;
        match st.mark {
            MarkMotion::Bars => {
                for x in [-mr * 0.5, mr * 0.5] {
                    let bar = polyline_path(&[&[(x, -mr * 0.7), (x, mr * 0.7)]]);
                    mark.addSublayer(&shape(&bar, Some(&mark_color), None, 3.2, scale));
                }
            }
            MarkMotion::Solid => {
                mark.addSublayer(&shape(
                    &circle_path(0.0, 0.0, mr),
                    Some(&mark_color),
                    None,
                    2.4,
                    scale,
                ));
                mark.addSublayer(&shape(
                    &circle_path(0.0, 0.0, 2.6),
                    None,
                    Some(&mark_color),
                    0.0,
                    scale,
                ));
            }
            MarkMotion::Rest | MarkMotion::Breathe | MarkMotion::Orbit => {
                // An open ring: the gap is at the top, and the dot rides in it.
                let gap = 0.9;
                let ring = arc_path(0.0, 0.0, mr, top - gap / 2.0, top + gap / 2.0 - tau);
                mark.addSublayer(&shape(&ring, Some(&mark_color), None, 2.4, scale));
                let rider = CALayer::new();
                rider.setBounds(rect(0.0, 0.0, 0.0, 0.0));
                rider.addSublayer(&shape(
                    &circle_path(0.0, mr, 2.7),
                    None,
                    Some(&mark_color),
                    0.0,
                    scale,
                ));
                match st.mark {
                    MarkMotion::Orbit => {
                        let a = basic(
                            ns_string!("transform.rotation.z"),
                            &num(0.0),
                            &num(-tau),
                            theme::ORBIT_MS as f64 / 1000.0,
                        );
                        a.setRepeatCount(f32::INFINITY);
                        rider.addAnimation_forKey(&a, Some(ns_string!("orbit")));
                    }
                    MarkMotion::Breathe if st.period_ms > 0 => {
                        let a = basic(
                            ns_string!("opacity"),
                            &num(0.35),
                            &num(1.0),
                            st.period_ms as f64 / 2000.0,
                        );
                        a.setAutoreverses(true);
                        a.setRepeatCount(f32::INFINITY);
                        rider.addAnimation_forKey(&a, Some(ns_string!("breathe")));
                    }
                    _ => {}
                }
                mark.addSublayer(&rider);
            }
        }
        parts.push(mark);

        // The phase word.
        let word = text_layer(label, &fonts.strong, &ink, scale, false, false);
        let lr = fl(lay.label);
        word.setFrame(rect(
            lr.origin.x,
            lr.origin.y + (lr.size.height - label_h) / 2.0,
            lr.size.width,
            label_h,
        ));
        parts.push(Retained::into_super(word));

        // Stop: a red rounded square with a square glyph.
        let sr = fl(lay.stop);
        let stop = plate(sr, &cg(theme::STOP, 1.0), 8.0, None);
        let side = sr.size.width * 0.36;
        let glyph = plate(
            rect(
                (sr.size.width - side) / 2.0,
                (sr.size.height - side) / 2.0,
                side,
                side,
            ),
            &ink,
            2.0,
            None,
        );
        stop.addSublayer(&glyph);
        buttons.push((Button::Stop, stop.clone()));
        parts.push(stop);

        if let (Some(r), Some(rl)) = (review.as_ref(), lay.review) {
            parts.push(plate(
                rect(0.0, h - rl.rule_y as f64, w, 1.0),
                &edge,
                0.0,
                None,
            ));
            let prompt = text_layer(&r.prompt, &fonts.body, &ink, scale, false, true);
            prompt.setFrame(fl(rl.prompt));
            parts.push(Retained::into_super(prompt));

            let mut button =
                |b: Button, r: RectF, title: &str, bg: Rgb, fg: Rgb, border: Option<Rgb>| {
                    let fr = fl(r);
                    let border = border.map(|c| cg(c, 1.0));
                    let l = plate(fr, &cg(bg, 1.0), 8.0, border.as_deref());
                    let (_, th) = measure(title, &fonts.strong, 200.0);
                    let t = text_layer(title, &fonts.strong, &cg(fg, 1.0), scale, true, false);
                    t.setFrame(rect(0.0, (fr.size.height - th) / 2.0, fr.size.width, th));
                    l.addSublayer(&t);
                    buttons.push((b, l.clone()));
                    parts.push(l);
                };
            button(
                Button::Cancel,
                rl.cancel,
                "Cancel",
                theme::GRAPHITE_RAISED,
                theme::INK,
                Some(theme::GRAPHITE_EDGE),
            );
            button(
                Button::Approve,
                rl.approve,
                "Approve",
                theme::ACCENT,
                theme::GRAPHITE,
                None,
            );

            if let Some((center, radius)) = rl.ring {
                let (cx, cy, rr) = (center.x as f64, h - center.y as f64, radius as f64);
                let ring = CALayer::new();
                ring.setBounds(rect(0.0, 0.0, 0.0, 0.0));
                ring.setPosition(CGPoint::new(cx, cy));
                ring.addSublayer(&shape(
                    &circle_path(0.0, 0.0, rr),
                    Some(&edge),
                    None,
                    2.6,
                    scale,
                ));
                // Starts at twelve o'clock and drains clockwise as the time runs out.
                let sweep = arc_path(0.0, 0.0, rr, top, top - tau);
                let fill = shape(&sweep, Some(&cg(theme::ACCENT, 1.0)), None, 2.6, scale);
                let left = r.remaining(now) as f64;
                let left_secs =
                    r.deadline_ms().map(|d| d.saturating_sub(now)).unwrap_or(0) as f64 / 1000.0;
                fill.setStrokeEnd(0.0);
                if left_secs > 0.0 {
                    let a = basic(ns_string!("strokeEnd"), &num(left), &num(0.0), left_secs);
                    fill.addAnimation_forKey(&a, Some(ns_string!("drain")));
                }
                ring.addSublayer(&fill);
                let n = r.seconds_left(now).to_string();
                let (_, nh) = measure(&n, &fonts.small, 100.0);
                let t = text_layer(&n, &fonts.small, &ink, scale, true, false);
                t.setFrame(rect(-rr, -nh / 2.0, 2.0 * rr, nh));
                ring.addSublayer(&t);
                parts.push(ring);
            }
        }

        no_anim(|| {
            pill.root.setFrame(rect(0.0, 0.0, w, h));
            for l in &parts {
                pill.root.addSublayer(l);
            }
        });
        pill.parts = parts;
        pill.buttons = buttons;
        if !self.headless {
            pill.panel.orderFrontRegardless();
        }
    }

    /// The mouse went down or up at `p` (pill coordinates, y down).
    fn pointer(&mut self, p: PointF, down: bool) {
        let now = now_ms();
        let hit = self.pill.as_ref().and_then(|pl| pl.layout.hit(p));
        let fire = if down {
            self.pressed = hit;
            self.set_pressed_look(hit, true);
            // Stop acts on the way down: it must be the fastest control on the screen.
            hit.filter(|b| *b == Button::Stop)
        } else {
            let was = self.pressed.take();
            self.set_pressed_look(was, false);
            was.filter(|b| *b != Button::Stop && hit == Some(*b))
        };
        if let Some(button) = fire {
            let (dirty, event) = self.scene.press(button, now);
            if let Some(ev) = event {
                self.shared.emit(ev);
            }
            self.present(dirty, now, false);
            self.arm(now);
        }
    }

    fn set_pressed_look(&self, button: Option<Button>, pressed: bool) {
        let (Some(b), Some(pill)) = (button, self.pill.as_ref()) else {
            return;
        };
        for (which, layer) in &pill.buttons {
            if *which == b {
                no_anim(|| layer.setOpacity(if pressed { 0.6 } else { 1.0 }));
            }
        }
    }

    // ---- deadlines ----

    /// Arm one main-queue timer for the next thing the scene has to do by itself.
    fn arm(&mut self, now: u64) {
        let mut next = self.scene.next_deadline();
        if let Some(r) = self.scene.review().filter(|r| r.seconds > 0) {
            // Also wake on each whole second to update the number in the ring.
            let second = r.start_ms + (now.saturating_sub(r.start_ms) / 1000 + 1) * 1000;
            next = Some(next.map_or(second, |n| n.min(second)));
        }
        let Some(at) = next else {
            return;
        };
        if self.armed.is_some_and(|a| a > now && a <= at) {
            return;
        }
        self.armed = Some(at);
        let id = self.shared.id;
        let delay = Duration::from_millis(at.saturating_sub(now) + 1);
        let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
        let _ = DispatchQueue::main().after(when, move || with_presenter(id, Presenter::on_timer));
    }

    fn on_timer(&mut self) {
        let now = now_ms();
        self.armed = None;
        let (dirty, events) = self.scene.tick(now);
        let approved = events.contains(&OverlayEvent::ReviewApproved);
        for ev in events {
            self.shared.emit(ev);
        }
        self.prune_ripples(now);
        if self.scene.visible()
            && (dirty.has(Dirty::REVIEW)
                || approved
                || self.scene.review().is_some_and(|r| r.seconds > 0))
        {
            self.rebuild_pill(now);
        }
        self.arm(now);
    }
}

// ---- self-check ----

/// A layer tree drawn into memory: premultiplied RGBA, first row at the top.
struct Render {
    w: usize,
    h: usize,
    data: Vec<u8>,
}

impl Render {
    fn of(layer: &CALayer, w: f64, h: f64) -> Option<Render> {
        let (pw, ph) = (w.ceil() as usize, h.ceil() as usize);
        if pw == 0 || ph == 0 {
            return None;
        }
        let space = objc2_core_graphics::CGColorSpace::new_device_rgb()?;
        // SAFETY: a null data pointer asks CoreGraphics to allocate the buffer itself; the
        // sizes describe 8-bit RGBA rows.
        let ctx = unsafe {
            objc2_core_graphics::CGBitmapContextCreate(
                std::ptr::null_mut(),
                pw,
                ph,
                8,
                pw * 4,
                Some(&space),
                objc2_core_graphics::CGImageAlphaInfo::PremultipliedLast.0,
            )
        }?;
        layer.renderInContext(&ctx);
        let p = objc2_core_graphics::CGBitmapContextGetData(Some(&ctx)) as *const u8;
        if p.is_null() {
            return None;
        }
        // SAFETY: the context owns pw * ph * 4 bytes at `p` and is alive until the end of this
        // function; the bytes are copied out before it is released.
        let data = unsafe { std::slice::from_raw_parts(p, pw * ph * 4) }.to_vec();
        Some(Render { w: pw, h: ph, data })
    }

    /// The pixel at (x, y) with y down from the top, as [r, g, b, a].
    fn at(&self, x: f32, y: f32) -> [u8; 4] {
        let (x, y) = (x.round() as i64, y.round() as i64);
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return [0; 4];
        }
        let i = (y as usize * self.w + x as usize) * 4;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }
}

/// Build the presenter without showing any window, play commands into it, draw its layer trees
/// into memory and check where things landed, then check the panels' properties and the pill's
/// hit areas. Must run on the main thread. Returns one line per passed check.
pub(crate) fn selfcheck() -> std::result::Result<Vec<String>, String> {
    let mtm = MainThreadMarker::new().ok_or("the self-check must run on the main thread")?;
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let (tx, rx) = std::sync::mpsc::channel::<OverlayEvent>();
    let shared = Arc::new(Shared {
        id: u64::MAX,
        inbox: parking_lot::Mutex::new(std::collections::VecDeque::new()),
        wake_pending: std::sync::atomic::AtomicBool::new(false),
        events: parking_lot::Mutex::new(tx),
    });
    let mut p = Presenter::new(mtm, shared, true);
    let result = selfcheck_on(&mut p, &rx);
    p.close();
    result
}

fn selfcheck_on(
    p: &mut Presenter,
    rx: &std::sync::mpsc::Receiver<OverlayEvent>,
) -> std::result::Result<Vec<String>, String> {
    use opendive_core::overlay::{OverlayCmd, Phase};
    use opendive_core::types::Point;

    let mut ok: Vec<String> = Vec::new();
    macro_rules! check {
        ($cond:expr, $($msg:tt)*) => {{
            let line = format!($($msg)*);
            if $cond {
                ok.push(line);
            } else {
                return Err(line);
            }
        }};
    }
    check!(
        !p.canvases.is_empty(),
        "one canvas per display ({} found)",
        p.canvases.len()
    );
    let b = p.canvases[0].info.bounds;
    let (w, h) = (b.w as f32, b.h as f32);
    let now = now_ms();
    let target = Rect::new(b.x + 640, b.y + 405, 120, 50);
    let cmds = [
        OverlayCmd::Phase(Phase::Acting),
        OverlayCmd::Cursor {
            to: Point::new(b.x + 300, b.y + 320),
            ms: 0,
            click: true,
        },
        OverlayCmd::Caption(Some("_ _ _ _ _ _ _ _".into())),
        OverlayCmd::Mark {
            rect: target,
            shape: MarkShape::Box,
            label: Some("Send".into()),
        },
        OverlayCmd::Review {
            prompt: "Send this email to the whole team?".into(),
            seconds: 30,
        },
    ];
    for cmd in cmds {
        let dirty = p.scene.apply(cmd, now);
        p.present(dirty, now, true);
    }

    // Panels: the canvas ignores the mouse and can never be key; the pill takes clicks but
    // cannot be key or main either; both sit above everything and stay out of captures.
    let behaviour = NSWindowCollectionBehavior::CanJoinAllSpaces
        | NSWindowCollectionBehavior::Stationary
        | NSWindowCollectionBehavior::FullScreenAuxiliary
        | NSWindowCollectionBehavior::IgnoresCycle;
    for (i, c) in p.canvases.iter().enumerate() {
        let win = &c.panel;
        let facts = win.ignoresMouseEvents()
            && !win.canBecomeKeyWindow()
            && !win.canBecomeMainWindow()
            && win.level() == NSScreenSaverWindowLevel
            && win.sharingType() == NSWindowSharingType::None
            && !win.hidesOnDeactivate()
            && win.collectionBehavior().contains(behaviour)
            && win
                .styleMask()
                .contains(NSWindowStyleMask::NonactivatingPanel)
            && !win.isOpaque()
            && !win.isVisible();
        check!(
            facts,
            "canvas {i}: click-through, never key or main, level {}, not shared, on all Spaces",
            win.level()
        );
    }
    let pill_facts = p.pill.as_ref().is_some_and(|pl| {
        let win = &pl.panel;
        !win.ignoresMouseEvents()
            && !win.canBecomeKeyWindow()
            && !win.canBecomeMainWindow()
            && win.level() == NSScreenSaverWindowLevel + 1
            && win.sharingType() == NSWindowSharingType::None
            && !win.hidesOnDeactivate()
            && win.collectionBehavior().contains(behaviour)
            && win
                .styleMask()
                .contains(NSWindowStyleMask::NonactivatingPanel)
            && !win.isVisible()
    });
    check!(
        pill_facts,
        "pill: takes clicks, never key or main, one level above the canvas, not shared"
    );

    // The canvas of the first display, drawn into memory at one pixel per point.
    let Some(shot) = Render::of(&p.canvases[0].root, w as f64, h as f64) else {
        return Err("could not draw the canvas into memory".into());
    };
    let amber = |c: [u8; 4]| c[3] > 200 && c[0] > 200 && c[1] > 110 && c[2] < 110;
    let dark = |c: [u8; 4]| c[3] > 200 && c[0] < 90 && c[1] < 90 && c[2] < 100;
    let d = theme::GLOW_DEPTH;
    let edges = [
        (
            "top",
            shot.at(w / 2.0, 3.0),
            shot.at(w / 2.0, d * 0.5),
            shot.at(w / 2.0, d + 8.0),
        ),
        (
            "bottom",
            shot.at(w / 2.0, h - 4.0),
            shot.at(w / 2.0, h - d * 0.5),
            shot.at(w / 2.0, h - d - 9.0),
        ),
        (
            "left",
            shot.at(3.0, h / 2.0),
            shot.at(d * 0.5, h / 2.0),
            shot.at(d + 8.0, h / 2.0),
        ),
        (
            "right",
            shot.at(w - 4.0, h / 2.0),
            shot.at(w - d * 0.5, h / 2.0),
            shot.at(w - d - 9.0, h / 2.0),
        ),
    ];
    for (name, outer, mid, inside) in edges {
        check!(
            outer[3] > mid[3] && mid[3] > 0 && inside[3] == 0 && outer[0] > outer[2],
            "glow {name}: strongest at the edge and gone inside (alpha {} > {} > {})",
            outer[3],
            mid[3],
            inside[3]
        );
    }
    let (cx, cy) = (300.0, 320.0);
    let k = std::f32::consts::FRAC_1_SQRT_2 * (theme::CURSOR_R + theme::CURSOR_TICK * 0.6);
    check!(
        amber(shot.at(cx, cy)),
        "cursor: dot on its hot spot {:?}",
        shot.at(cx, cy)
    );
    check!(
        amber(shot.at(cx + theme::CURSOR_R, cy)),
        "cursor: ring around the hot spot"
    );
    check!(
        shot.at(cx + theme::CURSOR_R * 0.55, cy)[3] == 0,
        "cursor: hollow between dot and ring"
    );
    check!(
        shot.at(cx - k, cy - k)[3] > 200 && shot.at(cx + k, cy + k)[3] == 0,
        "cursor: tick points to the upper left only"
    );
    let g = layout::mark_geom(target, MarkShape::Box, b, 1.0);
    let o = g.outline.offset(-(b.x as f32), -(b.y as f32));
    check!(
        amber(shot.at(o.center().x, o.y)),
        "box: top edge where the layout puts it"
    );
    check!(
        amber(shot.at(o.x, o.center().y)),
        "box: left edge where the layout puts it"
    );
    check!(
        shot.at(o.center().x, o.center().y)[3] == 0,
        "box: the target stays clear"
    );
    let (lw, lh) = measure("Send", &p.fonts.strong, 360.0);
    let lp = layout::label_plate(g.label, lw as f32, lh as f32, b, 1.0)
        .offset(-(b.x as f32), -(b.y as f32));
    check!(
        dark(shot.at(lp.x + 3.0, lp.center().y)),
        "label: dark plate above the box"
    );
    let mut label_ink = 0;
    for x in (lp.x as i32)..(lp.right() as i32) {
        for y in (lp.y as i32)..(lp.bottom() as i32) {
            if shot.at(x as f32, y as f32)[0] > 180 && shot.at(x as f32, y as f32)[2] > 150 {
                label_ink += 1;
            }
        }
    }
    check!(
        label_ink > 20,
        "label: light text on the plate ({label_ink} light pixels)"
    );
    let caption = "_ _ _ _ _ _ _ _";
    let (tw, th) = measure(
        caption,
        &p.fonts.caption,
        layout::caption_text_width(b, 1.0) as f64,
    );
    let cp =
        layout::caption_plate(b, tw as f32, th as f32, 1.0).offset(-(b.x as f32), -(b.y as f32));
    check!(
        dark(shot.at(cp.x + 5.0, cp.center().y)),
        "caption: dark plate at the bottom centre"
    );
    check!(
        (cp.center().x - w / 2.0).abs() <= 1.0 && cp.bottom() < h - 40.0 && cp.y > h * 0.6,
        "caption: centred, in the lower part of the display"
    );
    // Underscores sit on the baseline: light pixels belong in the lower half of the line.
    let (mut upper, mut lower) = (0, 0);
    for x in (cp.x as i32 + 8)..(cp.right() as i32 - 8) {
        for y in (cp.y as i32 + 4)..(cp.bottom() as i32 - 4) {
            if shot.at(x as f32, y as f32)[0] > 180 {
                if (y as f32) < cp.center().y {
                    upper += 1;
                } else {
                    lower += 1;
                }
            }
        }
    }
    check!(
        lower > 10 && lower > upper * 4,
        "caption: text is upright ({lower} light pixels below the middle, {upper} above)"
    );

    // The pill with the review card.
    let Some((lay, pill_shot)) = p.pill.as_ref().and_then(|pl| {
        Render::of(&pl.root, pl.layout.w as f64, pl.layout.h as f64).map(|r| (pl.layout, r))
    }) else {
        return Err("could not draw the pill into memory".into());
    };
    let Some(rl) = lay.review else {
        return Err("the pill has no review card".into());
    };
    check!(
        pill_shot.at(0.0, 0.0)[3] == 0,
        "pill: rounded corner is clear"
    );
    check!(dark(pill_shot.at(lay.w / 2.0, 4.0)), "pill: graphite body");
    let red = pill_shot.at(lay.stop.x + 3.0, lay.stop.center().y);
    check!(
        red[0] > 200 && red[1] < 130 && red[2] < 120,
        "pill: red Stop where the hit area is {red:?}"
    );
    check!(
        amber(pill_shot.at(rl.approve.x + 5.0, rl.approve.y + 5.0)),
        "review: amber Approve where the hit area is"
    );
    check!(
        dark(pill_shot.at(rl.cancel.x + 6.0, rl.cancel.y + 6.0)),
        "review: Cancel where the hit area is"
    );
    let ring = rl
        .ring
        .map(|(c, r)| pill_shot.at(c.x + r, c.y)[3])
        .unwrap_or(0);
    check!(ring > 100, "review: countdown ring drawn");
    let mut prompt_ink = 0;
    for x in (rl.prompt.x as i32)..(rl.prompt.right() as i32) {
        for y in (rl.prompt.y as i32)..(rl.prompt.bottom() as i32) {
            if pill_shot.at(x as f32, y as f32)[0] > 180 {
                prompt_ink += 1;
            }
        }
    }
    check!(
        prompt_ink > 100,
        "review: prompt text drawn in its box ({prompt_ink} light pixels)"
    );

    // Presses: Stop acts on the way down, Approve on release inside the button.
    p.pointer(lay.stop.center(), true);
    p.pointer(lay.stop.center(), false);
    check!(
        rx.try_recv() == Ok(OverlayEvent::Stop),
        "press on Stop delivers Stop"
    );
    p.pointer(rl.approve.center(), true);
    check!(
        rx.try_recv().is_err(),
        "Approve does nothing on the way down"
    );
    p.pointer(rl.cancel.center(), false);
    check!(
        rx.try_recv().is_err() && p.scene.review().is_some(),
        "releasing on another button does nothing"
    );
    p.pointer(rl.approve.center(), true);
    p.pointer(rl.approve.center(), false);
    check!(
        rx.try_recv() == Ok(OverlayEvent::ReviewApproved),
        "press and release on Approve delivers ReviewApproved"
    );
    check!(
        p.scene.review().is_none() && p.pill.as_ref().is_some_and(|pl| pl.layout.review.is_none()),
        "the card closes after the answer"
    );

    // What a command costs on the main thread (building layers and animations; the compositor
    // does the rest). Reported, not judged: the numbers depend on the machine.
    let mut time = |name: &str, n: u32, p: &mut Presenter, make: &dyn Fn(u32) -> OverlayCmd| {
        let start = std::time::Instant::now();
        for i in 0..n {
            let t = now_ms();
            let dirty = p.scene.apply(make(i), t);
            p.present(dirty, t, true);
        }
        let build = start.elapsed().as_micros() as f64 / n as f64;
        let start = std::time::Instant::now();
        CATransaction::flush();
        let commit = start.elapsed().as_micros() as f64 / n as f64;
        ok.push(format!("timing: {name}: {build:.0} us to build + {commit:.0} us to commit, per command (mean of {n})"));
    };
    time("cursor glide", 200, p, &|i| OverlayCmd::Cursor {
        to: Point::new(
            b.x + 200 + (i as i32 * 37) % 800,
            b.y + 200 + (i as i32 * 53) % 500,
        ),
        ms: 120,
        click: false,
    });
    time("cursor glide with click", 50, p, &|i| OverlayCmd::Cursor {
        to: Point::new(b.x + 300 + (i as i32 * 29) % 600, b.y + 300),
        ms: 120,
        click: true,
    });
    time("caption", 50, p, &|i| {
        OverlayCmd::Caption(Some(format!(
            "Step {i}: opening the next message in the list"
        )))
    });
    time("phase change (glow and pill)", 50, p, &|i| {
        OverlayCmd::Phase(if i % 2 == 0 {
            Phase::Thinking
        } else {
            Phase::Acting
        })
    });
    time("annotation", 40, p, &|i| OverlayCmd::Mark {
        rect: Rect::new(b.x + 100 + (i as i32 * 20), b.y + 500, 60, 24),
        shape: [MarkShape::Box, MarkShape::Circle, MarkShape::Arrow][(i % 3) as usize],
        label: Some(format!("item {i}")),
    });

    let dirty = p.scene.apply(OverlayCmd::Hide, now_ms());
    p.present(dirty, now_ms(), true);
    check!(
        p.canvases
            .iter()
            .all(|c| c.ripples.is_empty() && c.mark_layers.is_empty()),
        "Hide clears marks and ripples"
    );
    Ok(ok)
}
