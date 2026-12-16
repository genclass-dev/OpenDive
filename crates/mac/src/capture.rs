// The ScreenCaptureKit side of the backend: the screen-change watch and one-shot screenshots.
// Invariants: nothing here shows a permission prompt (access is checked first and a missing
// grant becomes `Error::Permission`); this process's own windows are left out of both the watch
// and the screenshots whenever the system lists this process; the watch stream is as small and
// cheap as the system allows and only its frame metadata is read, never its pixels; the watch
// follows the displays (it restarts when one is added, removed or rearranged, or when the
// system ends a stream) but stays stopped once the person stops the capture from the system's
// own controls; for a second or two after a watch starts, the system's own capture indicator
// appearing in the menu bar is reported as changes in the top right corner (measured), so a
// watch is meant to be started once and kept; no call waits on the system for longer than
// `WAIT`.

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass, Message};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGImage;
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCRunningApplication, SCScreenshotManager, SCShareableContent,
    SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamFrameInfoContentRect,
    SCStreamFrameInfoDirtyRects, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
    SCWindow,
};
use opendive_core::clock;
use opendive_core::platform::Guard;
use opendive_core::types::{PermissionKind, Rect, ScreenChange, Shot, ShotOpts};
use opendive_core::{Error, Result};

use crate::ffi::{self, CFTypeRef, Cf};
use crate::sys;

/// Longest wait for the system to answer a capture request.
const WAIT: Duration = Duration::from_secs(4);
/// The watch stream's output is the display size in desktop units divided by this. The stream
/// exists for its change notifications, so its pixels only need to be cheap.
const WATCH_DIVISOR: f64 = 4.0;
/// How long a fetched list of displays and applications is reused.
const CONTENT_TTL: Duration = Duration::from_secs(10);
/// The same, while the system does not list this process yet (it has no windows so far).
const CONTENT_TTL_NO_SELF: Duration = Duration::from_secs(1);
/// `SCFrameStatusComplete`: a frame with new content.
const FRAME_COMPLETE: i64 = 0;
/// `SCFrameStatusIdle`: nothing changed.
const FRAME_IDLE: i64 = 1;
/// `SCStreamErrorUserDeclined`.
const SC_ERROR_USER_DECLINED: isize = -3801;
/// `SCStreamErrorUserStopped`: the person ended the capture from the system's controls.
const SC_ERROR_USER_STOPPED: isize = -3817;
/// How often a running watch compares the displays with the ones it was started for.
const LAYOUT_POLL: Duration = Duration::from_secs(2);
/// `kCVPixelFormatType_32BGRA`
const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");
/// A watch that started before this process had any window on screen cannot leave this
/// process out yet. Until it can, look this often for the first `SELF_FAST_WINDOW`, then at
/// every `LAYOUT_POLL`. An overlay drawn by this process would otherwise count as the screen
/// changing for as long as it animates.
const SELF_POLL: Duration = Duration::from_millis(120);
const SELF_FAST_WINDOW: Duration = Duration::from_secs(6);

/// The streams of a watch are running.
const RUNNING: u8 = 0;
/// The system ended a stream (its display went away, or the capture service restarted).
const ENDED_BY_SYSTEM: u8 = 1;
/// The person ended the capture; the watch does not start it again.
const ENDED_BY_USER: u8 = 2;

/// What a stream's error code means for the watch.
pub fn ended_state(code: isize) -> u8 {
    if code == SC_ERROR_USER_STOPPED {
        ENDED_BY_USER
    } else {
        ENDED_BY_SYSTEM
    }
}

/// Whether a watch in state `ended`, started for the displays `was`, has to start its streams
/// again now that the displays are `now`.
pub fn needs_restart(ended: u8, was: &[(u32, Rect)], now: &[(u32, Rect)]) -> bool {
    match ended {
        ENDED_BY_USER => false,
        ENDED_BY_SYSTEM => !now.is_empty(),
        _ => was != now && !now.is_empty(),
    }
}

/// An Objective-C object shared across threads.
struct Shared<T: Message>(Retained<T>);
// SAFETY: used only for ScreenCaptureKit objects (shareable content, streams, stream outputs)
// and dispatch queues, which the framework documents as usable from any thread.
unsafe impl<T: Message> Send for Shared<T> {}
unsafe impl<T: Message> Sync for Shared<T> {}

/// Counters of a running screen watch.
#[derive(Default)]
pub struct WatchStats {
    /// Frames delivered by the system, of any status.
    pub frames: AtomicU64,
    /// Frames that said nothing changed.
    pub idle: AtomicU64,
    /// Changes reported to the sink.
    pub changes: AtomicU64,
    /// Frames the system called changed whose pixels were the same as the frame before:
    /// something this process draws itself (its overlay) moved, and nothing else.
    pub same: AtomicU64,
}

/// How the last screenshot spent its time, in microseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct ShotStats {
    /// Fetching the list of displays and applications (zero when it was cached).
    pub content_us: u32,
    /// The capture itself.
    pub capture_us: u32,
    /// JPEG encoding.
    pub encode_us: u32,
}

struct OutputIvars {
    sink: Arc<dyn Fn(ScreenChange) + Send + Sync>,
    /// The display's rectangle in desktop units.
    display: Rect,
    /// The stream's output size in pixels.
    out: (f64, f64),
    stats: Arc<WatchStats>,
    /// Set once the stream has delivered its opening frame.
    started: AtomicBool,
    /// Where the stream reports that it ended, and the generation of streams it belongs to:
    /// a stream of an earlier generation no longer has a say.
    ended: Arc<EndState>,
    generation: u64,
    debug: bool,
    /// The pixels of the last frame, rows packed without padding.
    last: Mutex<Vec<u8>>,
}

/// How a frame's pixels compare with the frame before it.
#[derive(Debug, PartialEq)]
enum FrameDiff {
    /// The pixels could not be read; trust what the system said.
    Unknown,
    /// The first frame, or a frame of another size: nothing to compare with.
    First,
    Same,
    /// The box around every changed pixel, in output pixels.
    Changed(ffi::CGRect),
}

/// Compare `rows` (each `stride` bytes, of which the first `row_len` are pixels) with `last`,
/// and leave the new pixels in `last`.
fn diff_rows(
    last: &mut Vec<u8>,
    rows: &[u8],
    stride: usize,
    row_len: usize,
    height: usize,
) -> FrameDiff {
    if row_len == 0
        || height == 0
        || stride < row_len
        || rows.len() < stride * (height - 1) + row_len
    {
        return FrameDiff::Unknown;
    }
    if last.len() != row_len * height {
        last.clear();
        last.reserve(row_len * height);
        for y in 0..height {
            last.extend_from_slice(&rows[y * stride..y * stride + row_len]);
        }
        return FrameDiff::First;
    }
    let (mut y0, mut y1, mut x0, mut x1) = (usize::MAX, 0usize, usize::MAX, 0usize);
    for y in 0..height {
        let new = &rows[y * stride..y * stride + row_len];
        let old = &mut last[y * row_len..(y + 1) * row_len];
        if new == old {
            continue;
        }
        let first = new
            .iter()
            .zip(old.iter())
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        let last_diff = new
            .iter()
            .zip(old.iter())
            .rposition(|(a, b)| a != b)
            .unwrap_or(row_len - 1);
        x0 = x0.min(first / 4);
        x1 = x1.max(last_diff / 4);
        y0 = y0.min(y);
        y1 = y1.max(y);
        old.copy_from_slice(new);
    }
    if y0 == usize::MAX {
        return FrameDiff::Same;
    }
    FrameDiff::Changed(ffi::CGRect {
        origin: ffi::CGPoint {
            x: x0 as f64,
            y: y0 as f64,
        },
        size: ffi::CGSize {
            width: (x1 - x0 + 1) as f64,
            height: (y1 - y0 + 1) as f64,
        },
    })
}

/// Compare the pixels of `sample` with the frame before it.
///
/// # Safety
/// `sample` must be a live sample buffer of a screen stream (32-bit pixels).
unsafe fn diff_frame(sample: &CMSampleBuffer, last: &Mutex<Vec<u8>>) -> FrameDiff {
    let buffer =
        ffi::CMSampleBufferGetImageBuffer(sample as *const CMSampleBuffer as *const c_void);
    if buffer.is_null() || ffi::CVPixelBufferLockBaseAddress(buffer, ffi::CV_LOCK_READ_ONLY) != 0 {
        return FrameDiff::Unknown;
    }
    let base = ffi::CVPixelBufferGetBaseAddress(buffer) as *const u8;
    let stride = ffi::CVPixelBufferGetBytesPerRow(buffer);
    let width = ffi::CVPixelBufferGetWidth(buffer);
    let height = ffi::CVPixelBufferGetHeight(buffer);
    let out = if base.is_null() || height == 0 || stride < width * 4 {
        if std::env::var_os("OPENDIVE_CAPTURE_DEBUG").is_some() {
            eprintln!(
                "[screen-watch] unreadable frame: base null {}, {width}x{height}, stride {stride}",
                base.is_null()
            );
        }
        FrameDiff::Unknown
    } else {
        // The buffer holds `height` rows of `stride` bytes; the last row is read up to the
        // end of its pixels only.
        let rows = std::slice::from_raw_parts(base, stride * (height - 1) + width * 4);
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        diff_rows(&mut last, rows, stride, width * 4, height)
    };
    ffi::CVPixelBufferUnlockBaseAddress(buffer, ffi::CV_LOCK_READ_ONLY);
    out
}

/// How the current generation of a watch's streams is doing.
#[derive(Default)]
struct EndState {
    generation: AtomicU64,
    ended: AtomicU8,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this class does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = AllocAnyThread]
    #[name = "OpenDiveScreenWatchOutput"]
    #[ivars = OutputIvars]
    struct WatchOutput;

    unsafe impl NSObjectProtocol for WatchOutput {}

    unsafe impl SCStreamOutput for WatchOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn stream_did_output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            if kind != SCStreamOutputType::Screen {
                return;
            }
            // A panic must not cross into the framework's queue.
            let _ = catch_unwind(AssertUnwindSafe(|| self.on_frame(sample)));
        }
    }

    unsafe impl SCStreamDelegate for WatchOutput {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn stream_did_stop(&self, _stream: &SCStream, error: &NSError) {
            let iv = self.ivars();
            if iv.ended.generation.load(Ordering::Relaxed) == iv.generation {
                // The person's stop wins over a system stop reported by another stream.
                iv.ended
                    .ended
                    .fetch_max(ended_state(error.code()), Ordering::Relaxed);
            }
            if iv.debug {
                eprintln!("[screen-watch] stream ended: {}", error.code());
            }
        }
    }
);

impl WatchOutput {
    fn new(ivars: OutputIvars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        // SAFETY: plain NSObject initialisation of a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }

    fn on_frame(&self, sample: &CMSampleBuffer) {
        let iv = self.ivars();
        iv.stats.frames.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the attachments array belongs to the sample buffer, which outlives this call.
        let Some(attachments) = (unsafe { sample.sample_attachments_array(false) }) else {
            return;
        };
        let attachments = &*attachments as *const _ as CFTypeRef;
        // SAFETY: `attachments` is a CFArray of CFDictionary; keys are constant NSStrings, which
        // are toll-free bridged to CFString; values are checked by type before use.
        unsafe {
            if ffi::CFArrayGetCount(attachments) < 1 {
                return;
            }
            let info = ffi::CFArrayGetValueAtIndex(attachments, 0);
            if info.is_null() || ffi::CFGetTypeID(info) != ffi::CFDictionaryGetTypeID() {
                return;
            }
            let status = cf_i64(ffi::CFDictionaryGetValue(
                info,
                key(SCStreamFrameInfoStatus),
            ));
            if status != Some(FRAME_COMPLETE) {
                if status == Some(FRAME_IDLE) {
                    iv.stats.idle.fetch_add(1, Ordering::Relaxed);
                }
                return;
            }
            let rects = ffi::CFDictionaryGetValue(info, key(SCStreamFrameInfoDirtyRects));
            let mut union: Option<ffi::CGRect> = None;
            if !rects.is_null() && ffi::CFGetTypeID(rects) == ffi::CFArrayGetTypeID() {
                for i in 0..ffi::CFArrayGetCount(rects) {
                    if let Some(r) = cf_rect(ffi::CFArrayGetValueAtIndex(rects, i)) {
                        union = Some(match union {
                            Some(u) => union_cg(u, r),
                            None => r,
                        });
                    }
                }
            }
            // The system reports a frame as changed even when the only thing that moved is a
            // window this stream leaves out (this process's own overlay). The pixels decide.
            let diff = diff_frame(sample, &iv.last);
            if iv.debug {
                let content = cf_rect(ffi::CFDictionaryGetValue(
                    info,
                    key(SCStreamFrameInfoContentRect),
                ));
                eprintln!(
                    "[screen-watch] dirty(raw)={union:?} content={content:?} out={:?} pixels={diff:?}",
                    iv.out
                );
            }
            match diff {
                FrameDiff::Same => {
                    iv.started.store(true, Ordering::Relaxed);
                    iv.stats.same.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                FrameDiff::Changed(area) => union = Some(area),
                FrameDiff::First | FrameDiff::Unknown => {}
            }
            let dirty = union
                .filter(|u| u.size.width > 0.0 && u.size.height > 0.0)
                .map(|u| dirty_to_desktop(u, iv.out, iv.display));
            // A stream opens with one complete frame that names no changed area: that is the
            // picture at the start, not a change. A later frame without an area is reported
            // with the area unknown.
            let opening = !iv.started.swap(true, Ordering::Relaxed);
            if opening && dirty.is_none() {
                return;
            }
            iv.stats.changes.fetch_add(1, Ordering::Relaxed);
            (iv.sink)(ScreenChange {
                ts_ms: clock::now_ms(),
                dirty,
            });
        }
    }
}

fn key(k: &'static NSString) -> CFTypeRef {
    k as *const NSString as CFTypeRef
}

/// Read a CFNumber as an integer.
///
/// # Safety
/// `v` must be null or a live CF object.
unsafe fn cf_i64(v: CFTypeRef) -> Option<i64> {
    if v.is_null() || ffi::CFGetTypeID(v) != ffi::CFNumberGetTypeID() {
        return None;
    }
    let mut out = 0i64;
    (ffi::CFNumberGetValue(
        v,
        ffi::kCFNumberSInt64Type,
        &mut out as *mut i64 as *mut c_void,
    ) != 0)
        .then_some(out)
}

/// Read the dictionary form of a CGRect.
///
/// # Safety
/// `v` must be null or a live CF object.
unsafe fn cf_rect(v: CFTypeRef) -> Option<ffi::CGRect> {
    if v.is_null() || ffi::CFGetTypeID(v) != ffi::CFDictionaryGetTypeID() {
        return None;
    }
    let mut r = ffi::CGRect::default();
    ffi::CGRectMakeWithDictionaryRepresentation(v, &mut r).then_some(r)
}

fn union_cg(a: ffi::CGRect, b: ffi::CGRect) -> ffi::CGRect {
    let x0 = a.origin.x.min(b.origin.x);
    let y0 = a.origin.y.min(b.origin.y);
    let x1 = (a.origin.x + a.size.width).max(b.origin.x + b.size.width);
    let y1 = (a.origin.y + a.size.height).max(b.origin.y + b.size.height);
    ffi::CGRect {
        origin: ffi::CGPoint { x: x0, y: y0 },
        size: ffi::CGSize {
            width: x1 - x0,
            height: y1 - y0,
        },
    }
}

/// Convert a dirty rectangle from the watch stream's output pixels to desktop units, clipped
/// to the display.
pub fn dirty_to_desktop(dirty: ffi::CGRect, out: (f64, f64), display: Rect) -> Rect {
    let sx = display.w as f64 / out.0.max(1.0);
    let sy = display.h as f64 / out.1.max(1.0);
    let r = ffi::rect_from_cg(ffi::CGRect {
        origin: ffi::CGPoint {
            x: display.x as f64 + dirty.origin.x * sx,
            y: display.y as f64 + dirty.origin.y * sy,
        },
        size: ffi::CGSize {
            width: dirty.size.width * sx,
            height: dirty.size.height * sy,
        },
    });
    let x0 = r.x.max(display.x);
    let y0 = r.y.max(display.y);
    let x1 = (r.x + r.w).min(display.x + display.w);
    let y1 = (r.y + r.h).min(display.y + display.h);
    Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

/// The output size of the watch stream for a display of the given size in desktop units.
pub fn watch_output_size(display: Rect) -> (usize, usize) {
    let w = (display.w as f64 / WATCH_DIVISOR).round().max(2.0) as usize;
    let h = (display.h as f64 / WATCH_DIVISOR).round().max(2.0) as usize;
    (w, h)
}

/// The size of a screenshot of `region`: one pixel per desktop unit when that fits under
/// `max_side`, otherwise scaled down so the longer side is `max_side`.
pub fn shot_size(region: Rect, max_side: u32) -> (usize, usize) {
    let max_side = max_side.max(16) as f64;
    let longest = region.w.max(region.h).max(1) as f64;
    let scale = (max_side / longest).min(1.0);
    let w = (region.w as f64 * scale).round().max(1.0) as usize;
    let h = (region.h as f64 * scale).round().max(1.0) as usize;
    (w, h)
}

fn describe(error: *mut NSError) -> (isize, String) {
    if error.is_null() {
        return (0, "no error given".into());
    }
    // SAFETY: a non-null NSError passed to a completion handler is live for the call.
    let e = unsafe { &*error };
    (e.code(), e.localizedDescription().to_string())
}

fn capture_error(what: &str, (code, text): (isize, String)) -> Error {
    if code == SC_ERROR_USER_DECLINED {
        sys::forget_screen_capture_grant();
        Error::Permission(PermissionKind::ScreenCapture)
    } else {
        Error::Os(format!("{what}: {text} ({code})"))
    }
}

struct ContentCache {
    content: Shared<SCShareableContent>,
    at: Instant,
    has_self: bool,
}

/// One display's stream and the object that receives its frames.
struct Running {
    stream: Shared<SCStream>,
    _output: Shared<WatchOutput>,
    display_id: u32,
}

/// What a watch shares between its guard, its streams and the thread that follows the displays.
struct WatchShared {
    sink: Arc<dyn Fn(ScreenChange) + Send + Sync>,
    stats: Arc<WatchStats>,
    queue: DispatchRetained<DispatchQueue>,
    running: Mutex<Vec<Running>>,
    /// The displays the running streams were started for.
    layout: Mutex<Vec<(u32, Rect)>>,
    ended: Arc<EndState>,
    stop: AtomicBool,
    debug: bool,
    /// True once the running streams leave this process's windows out.
    excludes_self: AtomicBool,
    since: Instant,
}

// SAFETY: the dispatch queue handle is thread-safe; the rest is `Shared`, locks and atomics.
unsafe impl Send for WatchShared {}
unsafe impl Sync for WatchShared {}

impl WatchShared {
    /// Start one stream per display of `content` and wait until each has started.
    fn start(&self, content: &SCShareableContent) -> Result<Vec<Running>> {
        // SAFETY: reading the display list of a live content object.
        let displays = unsafe { content.displays() };
        if displays.is_empty() {
            return Err(Error::NotFound("no display to watch".into()));
        }
        let generation = self.ended.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.ended.ended.store(RUNNING, Ordering::Relaxed);
        self.excludes_self
            .store(own_application(content).is_some(), Ordering::Relaxed);
        if self.debug {
            debug_self(content, "start");
        }
        let mut running = Vec::new();
        let mut pending = Vec::new();
        for display in displays.iter() {
            // SAFETY: plain property reads and setters on live ScreenCaptureKit objects.
            let (filter, config, bounds, out) = unsafe {
                let frame = display.frame();
                let bounds = ffi::rect_from_cg(ffi::CGRect {
                    origin: ffi::CGPoint {
                        x: frame.origin.x,
                        y: frame.origin.y,
                    },
                    size: ffi::CGSize {
                        width: frame.size.width,
                        height: frame.size.height,
                    },
                });
                let out = watch_output_size(bounds);
                let config = SCStreamConfiguration::new();
                config.setWidth(out.0);
                config.setHeight(out.1);
                // Report a change as soon as it happens, up to 120 times a second.
                config.setMinimumFrameInterval(CMTime {
                    value: 1,
                    timescale: 120,
                    flags: CMTimeFlags::Valid,
                    epoch: 0,
                });
                config.setShowsCursor(false);
                config.setCapturesAudio(false);
                config.setQueueDepth(3);
                // 32-bit BGRA, so a frame's pixels can be compared with the one before.
                config.setPixelFormat(PIXEL_FORMAT_BGRA);
                (display_filter(content, &display), config, bounds, out)
            };
            let output = WatchOutput::new(OutputIvars {
                sink: self.sink.clone(),
                display: bounds,
                out: (out.0 as f64, out.1 as f64),
                stats: self.stats.clone(),
                started: AtomicBool::new(false),
                ended: self.ended.clone(),
                generation,
                debug: self.debug,
                last: Mutex::new(Vec::new()),
            });
            // SAFETY: the stream is created from a live filter and configuration; the output
            // object (also its delegate) and the queue are kept alive for as long as the
            // stream runs.
            let stream = unsafe {
                let stream = SCStream::initWithFilter_configuration_delegate(
                    SCStream::alloc(),
                    &filter,
                    &config,
                    Some(ProtocolObject::from_ref(&*output)),
                );
                stream
                    .addStreamOutput_type_sampleHandlerQueue_error(
                        ProtocolObject::from_ref(&*output),
                        SCStreamOutputType::Screen,
                        Some(&self.queue),
                    )
                    .map_err(|e| {
                        capture_error(
                            "could not attach to the screen stream",
                            (e.code(), e.localizedDescription().to_string()),
                        )
                    })?;
                stream
            };
            let (tx, rx) = mpsc::channel::<Option<(isize, String)>>();
            let started = RcBlock::new(move |error: *mut NSError| {
                let _ = tx.send(if error.is_null() {
                    None
                } else {
                    Some(describe(error))
                });
            });
            // SAFETY: the handler is copied by the framework and called once.
            unsafe { stream.startCaptureWithCompletionHandler(Some(&started)) };
            running.push(Running {
                stream: Shared(stream),
                _output: Shared(output),
                // SAFETY: a property read on a live display object.
                display_id: unsafe { display.displayID() },
            });
            pending.push(rx);
        }
        let mut failure = None;
        for rx in pending {
            match rx.recv_timeout(WAIT) {
                Ok(None) => {}
                Ok(Some(e)) => {
                    failure = Some(capture_error("could not start watching the screen", e))
                }
                Err(_) => failure = Some(Error::Timeout("starting the screen watch".into())),
            }
        }
        match failure {
            Some(e) => {
                stop_streams(running);
                Err(e)
            }
            None => Ok(running),
        }
    }

    /// Runs on the watch's own thread: every `LAYOUT_POLL`, start the streams again when the
    /// displays changed or the system ended a stream, and tell the sink that the screen did.
    fn follow_displays(&self) {
        let mut last_layout_check = Instant::now();
        loop {
            let hurry = !self.excludes_self.load(Ordering::Relaxed)
                && self.since.elapsed() < SELF_FAST_WINDOW;
            std::thread::park_timeout(if hurry { SELF_POLL } else { LAYOUT_POLL });
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            if !self.excludes_self.load(Ordering::Relaxed) {
                self.exclude_self_when_listed();
            }
            if last_layout_check.elapsed() < LAYOUT_POLL {
                continue;
            }
            last_layout_check = Instant::now();
            let now = sys::display_layout();
            let was = self
                .layout
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !needs_restart(self.ended.ended.load(Ordering::Relaxed), &was, &now) {
                continue;
            }
            let old = std::mem::take(&mut *self.running.lock().unwrap_or_else(|e| e.into_inner()));
            stop_streams(old);
            match fetch_content().and_then(|c| self.start(&c.0)) {
                Ok(list) => {
                    *self.running.lock().unwrap_or_else(|e| e.into_inner()) = list;
                    *self.layout.lock().unwrap_or_else(|e| e.into_inner()) = now;
                    (self.sink)(ScreenChange {
                        ts_ms: clock::now_ms(),
                        dirty: None,
                    });
                }
                // Not possible right now (the display list is in flux): try at the next poll.
                Err(_) => self.ended.ended.store(ENDED_BY_SYSTEM, Ordering::Relaxed),
            }
        }
    }
}

impl WatchShared {
    /// If this process has windows on screen by now, switch the running streams to a filter
    /// that leaves them out. Until then its own overlay would be reported as screen changes.
    fn exclude_self_when_listed(&self) {
        if !sys::has_own_windows() {
            return;
        }
        let Ok(content) = fetch_content() else {
            return;
        };
        if self.debug {
            debug_self(&content.0, "recheck");
        }
        if own_application(&content.0).is_none() {
            return;
        }
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        for r in running.iter() {
            // SAFETY: reading the display list of a live content object, then replacing the
            // filter of a live stream; no completion handler is needed.
            unsafe {
                let displays = content.0.displays();
                let Some(display) = displays.iter().find(|d| d.displayID() == r.display_id) else {
                    continue;
                };
                let filter = display_filter(&content.0, &display);
                r.stream
                    .0
                    .updateContentFilter_completionHandler(&filter, None);
            }
        }
        self.excludes_self.store(true, Ordering::Relaxed);
    }
}

fn stop_streams(list: Vec<Running>) {
    for r in &list {
        // SAFETY: stopping a stream is allowed from any thread; no completion handler.
        unsafe { r.stream.0.stopCaptureWithCompletionHandler(None) };
    }
}

/// Ask the system for its current list of displays and applications.
fn fetch_content() -> Result<Shared<SCShareableContent>> {
    let (tx, rx) =
        mpsc::channel::<std::result::Result<Shared<SCShareableContent>, (isize, String)>>();
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: a non-null content object is live for the call; retaining keeps it.
            let result = match unsafe { Retained::retain(content) } {
                Some(c) => Ok(Shared(c)),
                None => Err(describe(error)),
            };
            let _ = tx.send(result);
        },
    );
    // SAFETY: the handler is copied by the framework and called once on its own queue.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &handler,
        );
    }
    match rx.recv_timeout(WAIT) {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(e)) => Err(capture_error("could not list the displays", e)),
        Err(_) => Err(Error::Timeout("listing the displays for capture".into())),
    }
}

/// Keeps a watch alive; dropping it stops the streams and the thread that follows the displays.
struct WatchGuard {
    shared: Arc<WatchShared>,
    follower: Option<JoinHandle<()>>,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.follower.take() {
            t.thread().unpark();
            let _ = t.join();
        }
        let list = std::mem::take(
            &mut *self
                .shared
                .running
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        stop_streams(list);
    }
}

/// Screen capture state shared by the watch and the screenshots.
pub struct Capture {
    cache: Mutex<Option<ContentCache>>,
    last_shot: Mutex<ShotStats>,
    last_watch: Mutex<Option<Arc<WatchStats>>>,
}

impl Default for Capture {
    fn default() -> Self {
        Self::new()
    }
}

impl Capture {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(None),
            last_shot: Mutex::new(ShotStats::default()),
            last_watch: Mutex::new(None),
        }
    }

    /// Timings of the most recent screenshot.
    pub fn last_shot_stats(&self) -> ShotStats {
        *self.last_shot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Counters of the most recently started screen watch.
    pub fn watch_stats(&self) -> Option<Arc<WatchStats>> {
        self.last_watch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn permitted() -> Result<()> {
        // Never prompts. A grant is remembered, because asking costs about 6 ms each time.
        if sys::screen_capture_granted() {
            Ok(())
        } else {
            Err(Error::Permission(PermissionKind::ScreenCapture))
        }
    }

    /// The system's list of displays and applications, cached for a short while.
    fn content(&self, fresh: bool) -> Result<(Retained<SCShareableContent>, bool)> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if !fresh {
            if let Some(c) = cache.as_ref() {
                let ttl = if c.has_self {
                    CONTENT_TTL
                } else {
                    CONTENT_TTL_NO_SELF
                };
                if c.at.elapsed() < ttl {
                    return Ok((c.content.0.clone(), true));
                }
            }
        }
        let content = fetch_content()?;
        let has_self = own_application(&content.0).is_some();
        let out = content.0.clone();
        *cache = Some(ContentCache {
            content,
            at: Instant::now(),
            has_self,
        });
        Ok((out, false))
    }

    fn forget_content(&self) {
        *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Call `sink` whenever the content of any display changes.
    pub fn watch_screen(&self, sink: Arc<dyn Fn(ScreenChange) + Send + Sync>) -> Result<Guard> {
        Self::permitted()?;
        let layout = sys::display_layout();
        let (content, _) = self.content(true)?;
        let stats = Arc::new(WatchStats::default());
        let shared = Arc::new(WatchShared {
            sink,
            stats: stats.clone(),
            queue: DispatchQueue::new("dev.opendive.screen-watch", DispatchQueueAttr::SERIAL),
            running: Mutex::new(Vec::new()),
            layout: Mutex::new(layout),
            ended: Arc::new(EndState::default()),
            stop: AtomicBool::new(false),
            debug: std::env::var_os("OPENDIVE_CAPTURE_DEBUG").is_some(),
            excludes_self: AtomicBool::new(false),
            since: Instant::now(),
        });
        let running = shared.start(&content)?;
        *shared.running.lock().unwrap_or_else(|e| e.into_inner()) = running;
        let follower = {
            let shared = shared.clone();
            // Without this thread the watch still works; it just does not follow the displays.
            std::thread::Builder::new()
                .name("opendive-screen-watch".into())
                .spawn(move || shared.follow_displays())
                .ok()
        };
        *self.last_watch.lock().unwrap_or_else(|e| e.into_inner()) = Some(stats);
        Ok(Box::new(WatchGuard { shared, follower }))
    }

    /// Capture `opts.region`, or the display holding `front_window` when no region is given.
    pub fn screenshot(&self, opts: &ShotOpts, front_window: Option<Rect>) -> Result<Shot> {
        Self::permitted()?;
        let displays = sys::displays();
        let wanted = match opts.region {
            Some(r) => r,
            None => sys::display_for(&displays, &front_window.unwrap_or_default())
                .map(|d| d.bounds)
                .ok_or_else(|| Error::NotFound("no display to capture".into()))?,
        };
        let display = sys::display_for(&displays, &wanted)
            .ok_or_else(|| Error::NotFound("no display to capture".into()))?;
        let b = display.bounds;
        let x0 = wanted.x.max(b.x);
        let y0 = wanted.y.max(b.y);
        let x1 = (wanted.x + wanted.w).min(b.x + b.w);
        let y1 = (wanted.y + wanted.h).min(b.y + b.h);
        let region = Rect::new(x0, y0, x1 - x0, y1 - y0);
        if region.is_empty() {
            return Err(Error::NotFound(
                "the region is outside every display".into(),
            ));
        }
        let (out_w, out_h) = shot_size(region, opts.max_side);

        let mut stats = ShotStats::default();
        let mut last_err = Error::Os("screenshot failed".into());
        // A cached display list can go stale (a display was unplugged): retry once with a fresh one.
        for attempt in 0..2 {
            let t0 = Instant::now();
            let (content, cached) = self.content(attempt > 0)?;
            stats.content_us = if cached {
                0
            } else {
                t0.elapsed().as_micros() as u32
            };
            // SAFETY: reading the display list and ids of a live content object.
            let sc_display = unsafe {
                content
                    .displays()
                    .iter()
                    .find(|d| d.displayID() == display.id)
            };
            let Some(sc_display) = sc_display else {
                last_err = Error::NotFound("the display is not available for capture".into());
                self.forget_content();
                continue;
            };
            let t1 = Instant::now();
            // SAFETY: property setters on a fresh configuration; the filter comes from live objects.
            let (filter, config) = unsafe {
                let config = SCStreamConfiguration::new();
                config.setWidth(out_w);
                config.setHeight(out_h);
                config.setSourceRect(CGRect::new(
                    CGPoint::new((region.x - b.x) as f64, (region.y - b.y) as f64),
                    CGSize::new(region.w as f64, region.h as f64),
                ));
                config.setShowsCursor(false);
                config.setCapturesAudio(false);
                (display_filter(&content, &sc_display), config)
            };
            let (tx, rx) = mpsc::channel::<std::result::Result<Cf, (isize, String)>>();
            let handler = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
                let result = match Cf::from_borrowed(image as CFTypeRef) {
                    Some(img) => Ok(img),
                    None => Err(describe(error)),
                };
                let _ = tx.send(result);
            });
            // SAFETY: the handler is copied by the framework and called once on its own queue.
            unsafe {
                SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                    &filter,
                    &config,
                    Some(&handler),
                );
            }
            let image = match rx.recv_timeout(WAIT) {
                Ok(Ok(img)) => img,
                Ok(Err(e)) => {
                    last_err = capture_error("the screenshot failed", e);
                    if matches!(last_err, Error::Permission(_)) {
                        return Err(last_err);
                    }
                    self.forget_content();
                    continue;
                }
                Err(_) => return Err(Error::Timeout("taking a screenshot".into())),
            };
            stats.capture_us = t1.elapsed().as_micros() as u32;
            let t2 = Instant::now();
            let jpeg = encode_jpeg(&image, opts.quality)?;
            stats.encode_us = t2.elapsed().as_micros() as u32;
            // SAFETY: `image` is a live CGImage.
            let (width, height) = unsafe {
                (
                    ffi::CGImageGetWidth(image.as_ptr()),
                    ffi::CGImageGetHeight(image.as_ptr()),
                )
            };
            *self.last_shot.lock().unwrap_or_else(|e| e.into_inner()) = stats;
            return Ok(Shot {
                jpeg,
                width: width as u32,
                height: height as u32,
                region,
            });
        }
        Err(last_err)
    }
}

/// Debug aid: how ScreenCaptureKit lists this process and its windows.
fn debug_self(content: &SCShareableContent, when: &str) {
    let pid = std::process::id() as i32;
    // SAFETY: property reads on live content objects.
    unsafe {
        let apps = content.applications();
        let listed = apps.iter().any(|a| a.processID() == pid);
        let windows = content.windows();
        let mut own = Vec::new();
        for w in windows.iter() {
            if let Some(app) = w.owningApplication() {
                if app.processID() == pid {
                    own.push((w.windowID(), w.windowLayer(), w.isOnScreen()));
                }
            }
        }
        eprintln!(
            "[screen-watch] {when}: pid {pid}, {} apps, self listed: {listed}, {} windows, own: {own:?}",
            apps.len(),
            windows.len()
        );
    }
}

/// This process as ScreenCaptureKit lists it, if it does.
fn own_application(content: &SCShareableContent) -> Option<Retained<SCRunningApplication>> {
    let pid = std::process::id() as i32;
    // SAFETY: reading the application list and process ids of a live content object.
    unsafe { content.applications().iter().find(|a| a.processID() == pid) }
}

/// A filter for everything on `display` except this process's windows.
///
/// # Safety
/// `content` and `display` must be live objects from the same shareable content.
unsafe fn display_filter(
    content: &SCShareableContent,
    display: &SCDisplay,
) -> Retained<SCContentFilter> {
    match own_application(content) {
        Some(me) => {
            let apps = NSArray::from_retained_slice(&[me]);
            let none = NSArray::<SCWindow>::new();
            SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                display,
                &apps,
                &none,
            )
        }
        None => {
            let none = NSArray::<SCWindow>::new();
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                display,
                &none,
            )
        }
    }
}

/// Encode a CGImage as JPEG with ImageIO.
pub fn encode_jpeg(image: &Cf, quality: u8) -> Result<Vec<u8>> {
    let q = (quality.clamp(1, 100) as f64) / 100.0;
    // SAFETY: every object is created here and owned by a `Cf`; the destination writes into the
    // mutable data object, whose bytes are copied out before it is released.
    unsafe {
        let data = Cf::from_owned(ffi::CFDataCreateMutable(std::ptr::null(), 0))
            .ok_or_else(|| Error::Os("could not allocate the image buffer".into()))?;
        let uti = ffi::cfstr("public.jpeg");
        let dest = Cf::from_owned(ffi::CGImageDestinationCreateWithData(
            data.as_ptr(),
            uti.as_ptr(),
            1,
            std::ptr::null(),
        ))
        .ok_or_else(|| Error::Os("could not create the JPEG encoder".into()))?;
        let number = Cf::from_owned(ffi::CFNumberCreate(
            std::ptr::null(),
            ffi::kCFNumberFloat64Type,
            &q as *const f64 as *const c_void,
        ))
        .ok_or_else(|| Error::Os("could not create the quality setting".into()))?;
        let keys = [ffi::kCGImageDestinationLossyCompressionQuality];
        let values = [number.as_ptr()];
        let props = Cf::from_owned(ffi::CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &ffi::kCFTypeDictionaryKeyCallBacks,
            &ffi::kCFTypeDictionaryValueCallBacks,
        ))
        .ok_or_else(|| Error::Os("could not create the encoder settings".into()))?;
        ffi::CGImageDestinationAddImage(dest.as_ptr(), image.as_ptr(), props.as_ptr());
        if !ffi::CGImageDestinationFinalize(dest.as_ptr()) {
            return Err(Error::Os("JPEG encoding failed".into()));
        }
        let len = ffi::CFDataGetLength(data.as_ptr()).max(0) as usize;
        let ptr = ffi::CFDataGetBytePtr(data.as_ptr());
        if ptr.is_null() || len == 0 {
            return Err(Error::Os("JPEG encoding produced no data".into()));
        }
        Ok(std::slice::from_raw_parts(ptr, len).to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cg(x: f64, y: f64, w: f64, h: f64) -> ffi::CGRect {
        ffi::CGRect {
            origin: ffi::CGPoint { x, y },
            size: ffi::CGSize {
                width: w,
                height: h,
            },
        }
    }

    #[test]
    fn a_watch_restarts_for_the_system_but_not_against_the_person() {
        let one = vec![(1u32, Rect::new(0, 0, 1512, 982))];
        let two = vec![
            (1u32, Rect::new(0, 0, 1512, 982)),
            (2u32, Rect::new(1512, 0, 1920, 1080)),
        ];
        let moved = vec![
            (1u32, Rect::new(0, 0, 1512, 982)),
            (2u32, Rect::new(-1920, 0, 1920, 1080)),
        ];
        // Running: only a change of the displays restarts it.
        assert!(!needs_restart(RUNNING, &two, &two));
        assert!(needs_restart(RUNNING, &two, &one));
        assert!(needs_restart(RUNNING, &one, &two));
        assert!(needs_restart(RUNNING, &two, &moved));
        // No display at all (lid closed, nothing attached): wait for one.
        assert!(!needs_restart(RUNNING, &one, &[]));
        assert!(!needs_restart(ENDED_BY_SYSTEM, &one, &[]));
        // Ended by the system: start again even when the displays look the same.
        assert!(needs_restart(ENDED_BY_SYSTEM, &one, &one));
        // Ended by the person: stay stopped whatever happens.
        assert!(!needs_restart(ENDED_BY_USER, &one, &two));
        assert!(!needs_restart(ENDED_BY_USER, &one, &one));
        assert_eq!(ended_state(SC_ERROR_USER_STOPPED), ENDED_BY_USER);
        assert_eq!(ended_state(-3815), ENDED_BY_SYSTEM);
        assert_eq!(ended_state(-3821), ENDED_BY_SYSTEM);
        // The person's stop is the larger state, so it wins when two streams report.
        const { assert!(ENDED_BY_USER > ENDED_BY_SYSTEM && ENDED_BY_SYSTEM > RUNNING) };
    }

    #[test]
    fn screenshot_sizes() {
        // Fits: one pixel per desktop unit.
        assert_eq!(shot_size(Rect::new(0, 0, 1512, 982), 1568), (1512, 982));
        assert_eq!(shot_size(Rect::new(10, 10, 400, 300), 1568), (400, 300));
        // Too large: the longer side becomes max_side, the aspect ratio is kept.
        assert_eq!(shot_size(Rect::new(0, 0, 3136, 1764), 1568), (1568, 882));
        assert_eq!(shot_size(Rect::new(0, 0, 1000, 4000), 1000), (250, 1000));
        // Degenerate input never yields a zero side.
        assert_eq!(shot_size(Rect::new(0, 0, 5000, 1), 1000), (1000, 1));
    }

    #[test]
    fn watch_stream_is_small() {
        assert_eq!(watch_output_size(Rect::new(0, 0, 1512, 982)), (378, 246));
        assert_eq!(watch_output_size(Rect::new(0, 0, 4, 4)), (2, 2));
    }

    #[test]
    fn a_frame_is_a_change_only_when_its_pixels_differ() {
        // 3 pixels wide, 2 rows, 4 bytes of padding per row.
        let (w, h, stride) = (3usize, 2usize, 16usize);
        let frame = |fill: u8, special: Option<(usize, usize)>| {
            let mut v = vec![0xEEu8; stride * (h - 1) + w * 4];
            for y in 0..h {
                for x in 0..w * 4 {
                    v[y * stride + x] = fill;
                }
            }
            if let Some((x, y)) = special {
                v[y * stride + x * 4 + 1] = fill.wrapping_add(9);
            }
            v
        };
        let mut last = Vec::new();
        assert_eq!(
            diff_rows(&mut last, &frame(10, None), stride, w * 4, h),
            FrameDiff::First
        );
        // Same pixels, different padding: not a change.
        let mut padded = frame(10, None);
        padded[w * 4] = 0x11;
        assert_eq!(
            diff_rows(&mut last, &padded, stride, w * 4, h),
            FrameDiff::Same
        );
        // One pixel differs: the box is that pixel.
        match diff_rows(&mut last, &frame(10, Some((2, 1))), stride, w * 4, h) {
            FrameDiff::Changed(r) => {
                assert_eq!(
                    (r.origin.x, r.origin.y, r.size.width, r.size.height),
                    (2.0, 1.0, 1.0, 1.0)
                );
            }
            other => panic!("{other:?}"),
        }
        // The frame before is remembered, so the same frame again is no change.
        assert_eq!(
            diff_rows(&mut last, &frame(10, Some((2, 1))), stride, w * 4, h),
            FrameDiff::Same
        );
        // A frame of another size starts over; a short buffer is not read.
        assert_eq!(
            diff_rows(&mut last, &frame(10, None)[..w * 4], stride, w * 4, 1),
            FrameDiff::First
        );
        assert_eq!(
            diff_rows(&mut last, &[0u8; 4], stride, w * 4, h),
            FrameDiff::Unknown
        );
    }

    #[test]
    fn dirty_rects_map_back_to_the_desktop() {
        let display = Rect::new(0, 0, 1512, 982);
        let out = (378.0, 246.0);
        // The whole frame is the whole display.
        assert_eq!(
            dirty_to_desktop(cg(0.0, 0.0, 378.0, 246.0), out, display),
            display
        );
        // A pixel block maps to the block of desktop units it covers.
        let r = dirty_to_desktop(cg(100.0, 50.0, 10.0, 5.0), out, display);
        assert_eq!((r.x, r.w), (400, 40));
        assert!(
            (199..=200).contains(&r.y) && (20..=21).contains(&r.h),
            "{r:?}"
        );
        // A second display's origin is added, and the result is clipped to it.
        let second = Rect::new(1512, -100, 1920, 1080);
        let r = dirty_to_desktop(cg(0.0, 0.0, 480.0, 270.0), (480.0, 270.0), second);
        assert_eq!(r, second);
        let r = dirty_to_desktop(cg(470.0, 260.0, 50.0, 50.0), (480.0, 270.0), second);
        assert_eq!((r.x + r.w, r.y + r.h), (1512 + 1920, -100 + 1080));
    }

    #[test]
    fn rect_union() {
        let u = union_cg(cg(0.0, 0.0, 10.0, 10.0), cg(20.0, 5.0, 10.0, 10.0));
        assert_eq!(u, cg(0.0, 0.0, 30.0, 15.0));
    }

    #[test]
    fn declined_capture_is_a_permission_error() {
        assert!(matches!(
            capture_error("x", (SC_ERROR_USER_DECLINED, "declined".into())),
            Error::Permission(PermissionKind::ScreenCapture)
        ));
        assert!(matches!(
            capture_error("x", (-3802, "other".into())),
            Error::Os(_)
        ));
    }
}
