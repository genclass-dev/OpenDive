// The Windows presenter: layered windows on the overlay's own UI thread.
// Invariants: every window is WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
// never activates, never takes focus and is excluded from screen capture; every window except
// the pill is also WS_EX_TRANSPARENT (click-through). Pixels are premultiplied BGRA drawn by the
// pure-Rust rasteriser and handed over with UpdateLayeredWindow. To keep each frame cheap the
// overlay is split into small windows: four glow strips and one ink window per monitor (the ink
// window only covers the area that has ink), one cursor sprite and the pill. The glow pulses by
// changing a strip's constant alpha and the cursor glides by moving its window, so neither needs
// new pixels per frame. The thread is Per-Monitor-V2 DPI aware, so all coordinates are physical
// pixels, the same unit the input backend uses. Nothing here panics on an OS failure.
//
// This file is type-checked from macOS with `cargo check --target *-pc-windows-msvc`; it has not
// been run on Windows yet.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Duration;

use opendive_core::clock::now_ms;
use opendive_core::types::{Point, Rect};
use opendive_core::{Error, Result};
use tiny_skia::Pixmap;
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    EnumDisplayMonitors, GdiFlush, GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_LEFT,
    DT_NOPREFIX, DT_WORDBREAK, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, HMONITOR, MONITORINFO,
    TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, SystemParametersInfoW, TranslateMessage,
    UpdateLayeredWindow, HWND_MESSAGE, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE,
    MONITORINFOF_PRIMARY, MSG, SPI_GETCLIENTAREAANIMATION, SPI_SETWORKAREA, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA,
    WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::layout::{self, PillLayout, ReviewMetrics};
use crate::raster::{self, Edge, PillArt, ReviewArt, SpriteRipple, TextRaster};
use crate::scene::{Button, Dirty, PointF, Scene};
use crate::theme::{MarkMotion, Rgb};
use crate::{Msg, Shared};

/// The controller window of the overlay's UI thread, as an integer so it can cross threads.
/// 0 until the thread is ready and after it has ended.
#[derive(Default)]
pub(crate) struct Handle {
    ctl: AtomicIsize,
}

/// Posted to the controller window when commands are waiting.
const WM_WAKE: u32 = WM_APP + 1;
const FRAME_TIMER: usize = 1;
/// Timer period while something moves every frame, and while only slow motion runs.
const FAST_MS: u32 = 15;
const SLOW_MS: u32 = 33;

thread_local! {
    /// The UI thread's state. Only that thread touches it.
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn quit_signal() -> &'static (Mutex<bool>, Condvar) {
    static QUIT: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
    &QUIT
}

pub(crate) fn start(shared: &Arc<Shared>) -> Result<()> {
    let (tx, rx) = mpsc::channel::<Result<()>>();
    let for_thread = shared.clone();
    std::thread::Builder::new()
        .name("opendive-overlay-ui".into())
        .spawn(move || ui_thread(for_thread, tx))
        .map_err(|e| Error::Os(format!("overlay UI thread: {e}")))?;
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(result) => result,
        Err(_) => Err(Error::Timeout("the overlay UI thread did not start".into())),
    }
}

pub(crate) fn wake(shared: &Arc<Shared>) {
    if shared.wake_pending.swap(true, Ordering::AcqRel) {
        return;
    }
    let ctl = shared.sys.ctl.load(Ordering::Acquire);
    // SAFETY: PostMessageW accepts any window handle value and fails cleanly for a dead one.
    let posted = ctl != 0 && unsafe { PostMessageW(ctl as HWND, WM_WAKE, 0, 0) } != 0;
    if !posted {
        // The thread is gone (or its queue is full): let a later send try again.
        shared.wake_pending.store(false, Ordering::Release);
    }
}

pub(crate) fn run_app<F: FnOnce() + Send + 'static>(f: F) -> ! {
    if let Err(e) = std::thread::Builder::new()
        .name("opendive-app".into())
        .spawn(f)
    {
        eprintln!("opendive-overlay: could not start the worker thread: {e}");
        std::process::exit(1);
    }
    // The overlay has its own UI thread; the main thread only waits for quit().
    let (lock, cv) = quit_signal();
    let mut done = lock.lock().unwrap_or_else(|p| p.into_inner());
    while !*done {
        done = cv.wait(done).unwrap_or_else(|p| p.into_inner());
    }
    std::process::exit(0)
}

pub(crate) fn quit() {
    let (lock, cv) = quit_signal();
    *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
    cv.notify_all();
}

fn ui_thread(shared: Arc<Shared>, ready: mpsc::Sender<Result<()>>) {
    // SAFETY: affects only this thread; an older Windows that lacks the context returns null and
    // the thread stays at the process default.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let ui = match Ui::create(shared.clone()) {
        Ok(ui) => ui,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    shared.sys.ctl.store(ui.ctl as isize, Ordering::Release);
    UI.with(|cell| *cell.borrow_mut() = Some(ui));
    let _ = ready.send(Ok(()));

    // SAFETY: a standard message loop on the thread that owns the windows; MSG is plain data.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    shared.sys.ctl.store(0, Ordering::Release);
    // Dropping the state destroys the windows.
    let ui = UI.with(|cell| cell.borrow_mut().take());
    drop(ui);
}

fn with_ui(f: impl FnOnce(&mut Ui)) {
    UI.with(|cell| {
        // A message that arrives while the state is already in use is skipped, never re-entered.
        if let Ok(mut slot) = cell.try_borrow_mut() {
            if let Some(ui) = slot.as_mut() {
                f(ui);
            }
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_WAKE => {
            with_ui(Ui::drain);
            0
        }
        WM_TIMER => {
            with_ui(|ui| ui.frame(now_ms()));
            0
        }
        // A click on the pill must never activate the overlay's window.
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let x = (lp & 0xFFFF) as u16 as i16 as f32;
            let y = ((lp >> 16) & 0xFFFF) as u16 as i16 as f32;
            with_ui(|ui| {
                if hwnd == ui.pill {
                    ui.pointer(PointF::new(x, y), msg == WM_LBUTTONDOWN);
                }
            });
            0
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            // Of the settings, only a new work area (taskbar moved or resized) matters here.
            let relevant = msg != WM_SETTINGCHANGE || wp == SPI_SETWORKAREA as WPARAM;
            with_ui(|ui| {
                // Top-level windows all get these; act once, for the pill.
                if relevant && hwnd == ui.pill {
                    ui.displays_changed();
                }
            });
            // SAFETY: forwarding the message we were given, unchanged.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        // SAFETY: forwarding the message we were given, unchanged.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// False when the user turned animations off in Windows' accessibility settings.
fn animations_enabled() -> bool {
    let mut on: i32 = 1;
    // SAFETY: this query writes one BOOL through the pointer, which refers to a live local.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut on as *mut i32).cast(),
            0,
        )
    };
    ok == 0 || on != 0
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const CLASS_NAME: &str = "OpenDiveOverlayWindow";

/// Create one overlay window, hidden. `takes_clicks` is true only for the pill.
fn make_window(inst: HINSTANCE, class: &[u16], takes_clicks: bool, message_only: bool) -> HWND {
    let mut ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    if !takes_clicks {
        ex |= WS_EX_TRANSPARENT;
    }
    let (ex, style, parent) = if message_only {
        (0, 0, HWND_MESSAGE)
    } else {
        (ex, WS_POPUP, null_mut())
    };
    // SAFETY: the class was registered by this module and `class` is a NUL-terminated string
    // that outlives the call; the other pointers are null, which the call allows.
    let hwnd = unsafe {
        CreateWindowExW(
            ex,
            class.as_ptr(),
            null(),
            style,
            0,
            0,
            1,
            1,
            parent,
            null_mut(),
            inst,
            null(),
        )
    };
    if !hwnd.is_null() && !message_only {
        // Keeps the overlay out of screenshots and recordings (Windows 10 2004 and later). If
        // the call fails the overlay still works; it is then visible to capture.
        // SAFETY: `hwnd` is a live top-level window of this thread.
        unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
    }
    hwnd
}

fn destroy(hwnd: HWND) {
    if !hwnd.is_null() {
        // SAFETY: the window belongs to this thread; destroying it twice only fails.
        unsafe { DestroyWindow(hwnd) };
    }
}

fn show(hwnd: HWND, visible: bool) {
    if !hwnd.is_null() {
        // SAFETY: a live window of this thread; SW_SHOWNOACTIVATE never takes focus.
        unsafe { ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
    }
}

fn move_to(hwnd: HWND, x: i32, y: i32) {
    if !hwnd.is_null() {
        // SAFETY: a live window of this thread; the flags keep size, order and activation as is.
        unsafe {
            SetWindowPos(
                hwnd,
                null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
}

fn raise(hwnd: HWND) {
    if !hwnd.is_null() {
        // SAFETY: a live window of this thread; only its place in the topmost band changes.
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
    }
}

fn blend(alpha: u8) -> BLENDFUNCTION {
    BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    }
}

/// A 32-bit top-down DIB section selected into a memory DC, released on drop.
struct Dib {
    dc: HDC,
    bitmap: *mut c_void,
    old: *mut c_void,
    bits: *mut u8,
    len: usize,
}

impl Dib {
    fn new(w: u32, h: u32) -> Option<Dib> {
        if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
            return None;
        }
        // SAFETY: plain GDI object creation; every handle is checked and released on failure,
        // and BITMAPINFO is plain data that may be zero-initialised.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w as i32;
            // Negative height: rows run top to bottom, like the rasteriser's.
            info.bmiHeader.biHeight = -(h as i32);
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            Some(Dib {
                dc,
                bitmap,
                old,
                bits: bits.cast(),
                len: (w as usize) * (h as usize) * 4,
            })
        }
    }

    fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: CreateDIBSection gave us `len` writable bytes that live as long as the bitmap,
        // which this struct owns; GDI is flushed before each read by the callers that draw.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.len) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: the handles were created in `new` and are released exactly once, after the
        // bitmap is deselected.
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// Give a layered window new pixels at a new place. Returns false when the OS refused.
fn present(hwnd: HWND, x: i32, y: i32, pm: &Pixmap, alpha: u8) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let Some(mut dib) = Dib::new(pm.width(), pm.height()) else {
        return false;
    };
    let bgra = raster::to_bgra(pm);
    let dst = dib.pixels();
    if dst.len() != bgra.len() {
        return false;
    }
    dst.copy_from_slice(&bgra);
    let size = SIZE {
        cx: pm.width() as i32,
        cy: pm.height() as i32,
    };
    let (at, origin) = (POINT { x, y }, POINT { x: 0, y: 0 });
    let bf = blend(alpha);
    // SAFETY: `hwnd` is a live layered window of this thread; every pointer refers to a local
    // that outlives the call; the system copies the pixels before returning.
    unsafe {
        let screen = GetDC(null_mut());
        let ok =
            UpdateLayeredWindow(hwnd, screen, &at, &size, dib.dc, &origin, 0, &bf, ULW_ALPHA) != 0;
        ReleaseDC(null_mut(), screen);
        ok
    }
}

/// Change only a layered window's overall opacity; its pixels stay.
fn set_alpha(hwnd: HWND, alpha: u8) {
    if hwnd.is_null() {
        return;
    }
    let bf = blend(alpha);
    // SAFETY: null source, position and size mean "unchanged", which the call documents.
    unsafe {
        UpdateLayeredWindow(
            hwnd,
            null_mut(),
            null(),
            null(),
            null_mut(),
            null(),
            0,
            &bf,
            ULW_ALPHA,
        )
    };
}

// ---- text through GDI ----

/// Text measured and drawn by GDI as greyscale coverage, tinted by the rasteriser.
struct GdiText {
    dc: HDC,
    fonts: RefCell<HashMap<(i32, bool), HFONT>>,
    face: Vec<u16>,
}

impl GdiText {
    fn new() -> Self {
        // SAFETY: a memory DC compatible with the screen; null is checked where it is used.
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        GdiText {
            dc,
            fonts: RefCell::new(HashMap::new()),
            face: wide("Segoe UI"),
        }
    }

    fn font(&self, px: f32, bold: bool) -> HFONT {
        let key = (px.round().max(1.0) as i32, bold);
        *self.fonts.borrow_mut().entry(key).or_insert_with(|| {
            // Negative height asks for that character height in pixels. Greyscale antialiasing:
            // ClearType's coloured fringes cannot be used as coverage.
            // SAFETY: `face` is a NUL-terminated string that outlives the call.
            unsafe {
                CreateFontW(
                    -key.0,
                    0,
                    0,
                    0,
                    if bold { FW_SEMIBOLD } else { FW_NORMAL } as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    0,
                    0,
                    ANTIALIASED_QUALITY as u32,
                    0,
                    self.face.as_ptr(),
                )
            }
        })
    }
}

impl Drop for GdiText {
    fn drop(&mut self) {
        // SAFETY: the fonts and the DC were created by this struct and are not selected anywhere.
        unsafe {
            for (_, f) in self.fonts.borrow_mut().drain() {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}

impl TextRaster for GdiText {
    fn measure(&self, text: &str, px: f32, bold: bool, max_w: f32) -> (f32, f32) {
        let fallback = (text.chars().count() as f32 * px * 0.55, px * 1.3);
        if self.dc.is_null() || text.is_empty() {
            return fallback;
        }
        let w: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: max_w.ceil().max(1.0) as i32,
            bottom: 0,
        };
        // SAFETY: the DC and font are live; `w` and `rc` outlive the call; DT_CALCRECT only
        // measures.
        let h = unsafe {
            let old = SelectObject(self.dc, self.font(px, bold));
            let h = DrawTextW(
                self.dc,
                w.as_ptr(),
                w.len() as i32,
                &mut rc,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
            );
            SelectObject(self.dc, old);
            h
        };
        if h <= 0 {
            return fallback;
        }
        (
            (rc.right - rc.left) as f32 + 2.0,
            (rc.bottom - rc.top) as f32 + 1.0,
        )
    }

    fn mask(&self, text: &str, px: f32, bold: bool, w: u32, h: u32, center: bool) -> Vec<u8> {
        let mut out = vec![0u8; (w as usize) * (h as usize)];
        let Some(mut dib) = Dib::new(w, h) else {
            return out;
        };
        let chars: Vec<u16> = text.encode_utf16().collect();
        if chars.is_empty() {
            return out;
        }
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        let align = if center { DT_CENTER } else { DT_LEFT };
        // SAFETY: white text on the zeroed (black) bitmap of a DC we own; all pointers outlive
        // the call; GdiFlush makes the pixels readable before we look at them.
        unsafe {
            let old = SelectObject(dib.dc, self.font(px, bold));
            SetTextColor(dib.dc, 0x00FF_FFFF);
            SetBkMode(dib.dc, TRANSPARENT as i32);
            DrawTextW(
                dib.dc,
                chars.as_ptr(),
                chars.len() as i32,
                &mut rc,
                DT_WORDBREAK | DT_NOPREFIX | align,
            );
            SelectObject(dib.dc, old);
            GdiFlush();
        }
        // White on black: any colour channel is the coverage.
        for (o, p) in out.iter_mut().zip(dib.pixels().as_chunks::<4>().0) {
            *o = p[1];
        }
        out
    }
}

// ---- monitors ----

struct MonitorInfo {
    bounds: Rect,
    work: Rect,
    scale: f32,
    primary: bool,
}

unsafe extern "system" fn monitor_cb(mon: HMONITOR, _dc: HDC, _rc: *mut RECT, data: LPARAM) -> i32 {
    // SAFETY: `data` is the address of the Vec passed to EnumDisplayMonitors below, which is
    // alive for the whole enumeration and used by no one else meanwhile.
    let list = unsafe { &mut *(data as *mut Vec<MonitorInfo>) };
    // SAFETY: MONITORINFO is plain data; the size field is set as the call requires.
    let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    // SAFETY: `mon` comes from the enumeration and `mi` is a valid out-pointer.
    if unsafe { GetMonitorInfoW(mon, &mut mi) } == 0 {
        return 1;
    }
    let (mut dx, mut dy) = (96u32, 96u32);
    // SAFETY: valid out-pointers; on failure the 96-dpi defaults stay.
    unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
    let to_rect = |r: RECT| Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
    list.push(MonitorInfo {
        bounds: to_rect(mi.rcMonitor),
        work: to_rect(mi.rcWork),
        scale: (dx.max(48) as f32 / 96.0).clamp(0.5, 8.0),
        primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0,
    });
    1
}

fn read_monitors() -> Vec<MonitorInfo> {
    let mut list: Vec<MonitorInfo> = Vec::new();
    // SAFETY: the callback only runs during this call and only touches `list`.
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(monitor_cb),
            &mut list as *mut Vec<MonitorInfo> as LPARAM,
        )
    };
    // The primary monitor first: it carries the pill.
    list.sort_by_key(|m| !m.primary);
    list
}

struct Monitor {
    info: MonitorInfo,
    /// Top, bottom, left, right.
    strips: [HWND; 4],
    /// The colour the strips were last drawn in.
    strip_color: Option<Rgb>,
    ink: HWND,
}

const EDGES: [Edge; 4] = [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right];

// ---- the UI thread's state ----

struct Ui {
    shared: Arc<Shared>,
    inst: HINSTANCE,
    class: Vec<u16>,
    /// Message-only window that receives wake-ups and the frame timer.
    ctl: HWND,
    scene: Scene,
    text: GdiText,
    monitors: Vec<Monitor>,
    cursor: HWND,
    cursor_scale: f32,
    cursor_drawn: bool,
    cursor_had_ripples: bool,
    pill: HWND,
    pill_layout: Option<PillLayout>,
    pill_drawn_at: u64,
    pressed: Option<Button>,
    glow_alpha: Option<u8>,
    timer_ms: u32,
    /// The monitor the caption is on, so a cursor move only redraws ink when that changes.
    caption_on: Option<usize>,
}

impl Ui {
    fn create(shared: Arc<Shared>) -> Result<Ui> {
        let class = wide(CLASS_NAME);
        // SAFETY: plain Win32 setup on the thread that will own the windows; WNDCLASSEXW is plain
        // data; the class name outlives the registration because windows keep the atom.
        let inst = unsafe {
            let inst = GetModuleHandleW(null());
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(wndproc);
            wc.hInstance = inst;
            wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
            wc.lpszClassName = class.as_ptr();
            // Fails harmlessly when another overlay in this process already registered it.
            RegisterClassExW(&wc);
            inst
        };
        let ctl = make_window(inst, &class, false, true);
        if ctl.is_null() {
            return Err(Error::Os(
                "could not create the overlay's controller window".into(),
            ));
        }
        let cursor = make_window(inst, &class, false, false);
        let pill = make_window(inst, &class, true, false);
        if cursor.is_null() || pill.is_null() {
            destroy(cursor);
            destroy(pill);
            destroy(ctl);
            return Err(Error::Os("could not create the overlay's windows".into()));
        }
        let mut ui = Ui {
            shared,
            inst,
            class,
            ctl,
            scene: Scene::new(),
            text: GdiText::new(),
            monitors: Vec::new(),
            cursor,
            cursor_scale: 1.0,
            cursor_drawn: false,
            cursor_had_ripples: false,
            pill,
            pill_layout: None,
            pill_drawn_at: 0,
            pressed: None,
            glow_alpha: None,
            timer_ms: 0,
            caption_on: None,
        };
        ui.build_monitors();
        Ok(ui)
    }

    fn build_monitors(&mut self) {
        for m in self.monitors.drain(..) {
            for s in m.strips {
                destroy(s);
            }
            destroy(m.ink);
        }
        for info in read_monitors() {
            let strips = [(); 4].map(|_| make_window(self.inst, &self.class, false, false));
            let ink = make_window(self.inst, &self.class, false, false);
            self.monitors.push(Monitor {
                info,
                strips,
                strip_color: None,
                ink,
            });
        }
        // Newer windows sit above older ones in the topmost band: keep cursor and pill on top.
        raise(self.cursor);
        raise(self.pill);
        self.glow_alpha = None;
        self.cursor_drawn = false;
    }

    fn displays_changed(&mut self) {
        let now = now_ms();
        self.build_monitors();
        if self.scene.visible() {
            self.present(Dirty::ALL, now);
        }
    }

    fn drain(&mut self) {
        self.shared.wake_pending.store(false, Ordering::Release);
        let now = now_ms();
        let dirty = self.scene.set_reduce_motion(!animations_enabled());
        self.present(dirty, now);
        for msg in self.shared.take() {
            match msg {
                Msg::Cmd(cmd) => {
                    let dirty = self.scene.apply(cmd, now);
                    self.present(dirty, now);
                }
                Msg::Shutdown => {
                    // Ends the message loop; the windows go when the state is dropped.
                    // SAFETY: called on the thread whose loop it ends.
                    unsafe { PostQuitMessage(0) };
                    return;
                }
            }
        }
        self.frame(now);
    }

    fn displays(&self) -> Vec<Rect> {
        self.monitors.iter().map(|m| m.info.bounds).collect()
    }

    /// Bring the windows in line with the scene after `dirty` changed.
    fn present(&mut self, dirty: Dirty, now: u64) {
        if dirty.is_empty() {
            return;
        }
        if dirty.has(Dirty::VISIBILITY) && !self.scene.visible() {
            self.hide_all();
            return;
        }
        if !self.scene.visible() {
            return;
        }
        if dirty.has(Dirty::PHASE) {
            self.draw_glow(now);
        }
        if dirty.has(Dirty::PHASE) || dirty.has(Dirty::REVIEW) {
            self.draw_pill(now);
        }
        if dirty.has(Dirty::CURSOR) {
            self.draw_cursor(now);
        }
        let caption_moved = dirty.has(Dirty::CURSOR) && self.caption_target() != self.caption_on;
        if dirty.has(Dirty::CAPTION) || dirty.has(Dirty::MARKS) || caption_moved {
            self.draw_ink();
        }
    }

    fn hide_all(&mut self) {
        for m in &self.monitors {
            for s in m.strips {
                show(s, false);
            }
            show(m.ink, false);
        }
        show(self.cursor, false);
        show(self.pill, false);
        self.pressed = None;
        self.glow_alpha = None;
        self.caption_on = None;
        self.set_timer(0);
    }

    // ---- glow ----

    fn draw_glow(&mut self, now: u64) {
        let glow = self.scene.glow(now);
        let alpha = (glow.opacity * 255.0).round() as u8;
        for m in &mut self.monitors {
            if m.strip_color != Some(glow.color) {
                let b = m.info.bounds;
                let d = raster::glow_depth(m.info.scale) as i32;
                for (i, edge) in EDGES.iter().enumerate() {
                    let (x, y, len) = match edge {
                        Edge::Top => (b.x, b.y, b.w),
                        Edge::Bottom => (b.x, b.y + b.h - d, b.w),
                        Edge::Left => (b.x, b.y, b.h),
                        Edge::Right => (b.x + b.w - d, b.y, b.h),
                    };
                    if let Some(pm) =
                        raster::glow_strip(*edge, len.max(0) as u32, m.info.scale, glow.color)
                    {
                        present(m.strips[i], x, y, &pm, alpha);
                    }
                }
                m.strip_color = Some(glow.color);
            }
            for s in m.strips {
                show(s, true);
            }
        }
        // The pixels are in; the next frame sets the exact opacity.
        self.glow_alpha = None;
    }

    fn pulse_glow(&mut self, now: u64) {
        let alpha = (self.scene.glow(now).opacity * 255.0).round() as u8;
        if self.glow_alpha == Some(alpha) {
            return;
        }
        for m in &self.monitors {
            for s in m.strips {
                set_alpha(s, alpha);
            }
        }
        self.glow_alpha = Some(alpha);
    }

    // ---- cursor ----

    fn monitor_scale_at(&self, p: Point) -> f32 {
        layout::display_for(&self.displays(), p)
            .map(|i| self.monitors[i].info.scale)
            .unwrap_or(1.0)
    }

    fn draw_cursor(&mut self, now: u64) {
        let Some(pos) = self.scene.cursor_pos(now) else {
            return;
        };
        let scale = self
            .scene
            .focus()
            .map(|p| self.monitor_scale_at(p))
            .unwrap_or(1.0);
        if !self.cursor_drawn || (scale - self.cursor_scale).abs() > 0.01 {
            self.cursor_scale = scale;
            self.cursor_drawn = false;
        }
        self.place_cursor(pos, now);
        show(self.cursor, true);
    }

    /// Move the sprite to the cursor, redrawing it only when its ripples changed.
    fn place_cursor(&mut self, pos: PointF, now: u64) {
        let scale = self.cursor_scale;
        let half = raster::cursor_sprite_side(scale) as f32 / 2.0;
        let (x, y) = ((pos.x - half).round() as i32, (pos.y - half).round() as i32);
        let ripples: Vec<SpriteRipple> = self
            .scene
            .ripple_samples(now)
            .iter()
            .map(|r| SpriteRipple {
                dx: r.at.x as f32 - pos.x,
                dy: r.at.y as f32 - pos.y,
                radius: r.radius,
                opacity: r.opacity,
            })
            .collect();
        if !self.cursor_drawn || !ripples.is_empty() || self.cursor_had_ripples {
            if let Some(pm) = raster::cursor_sprite(scale, &ripples) {
                self.cursor_drawn = present(self.cursor, x, y, &pm, 255);
            }
            self.cursor_had_ripples = !ripples.is_empty();
        } else {
            move_to(self.cursor, x, y);
        }
    }

    // ---- annotations and caption ----

    /// The monitor the caption belongs on: the one the agent is working on, else the primary.
    fn caption_target(&self) -> Option<usize> {
        self.scene.caption()?;
        let displays = self.displays();
        match self.scene.focus() {
            Some(p) => layout::display_for(&displays, p),
            None => (!displays.is_empty()).then_some(0),
        }
    }

    fn draw_ink(&mut self) {
        let displays = self.displays();
        let caption_on = self.caption_target();
        self.caption_on = caption_on;
        for (i, m) in self.monitors.iter().enumerate() {
            let marks: Vec<_> = self
                .scene
                .marks()
                .iter()
                .filter(|k| layout::display_for(&displays, k.rect.center()) == Some(i))
                .cloned()
                .collect();
            let caption = self.scene.caption().filter(|_| caption_on == Some(i));
            match raster::ink(m.info.bounds, m.info.scale, &marks, caption, &self.text) {
                Some((area, pm)) => {
                    present(m.ink, area.x, area.y, &pm, 255);
                    show(m.ink, true);
                }
                None => show(m.ink, false),
            }
        }
    }

    // ---- pill and review card ----

    fn draw_pill(&mut self, now: u64) {
        let Some(home) = self.monitors.first() else {
            return;
        };
        let scale = home.info.scale;
        let (px, _) = raster::pill_font_px(scale);
        let label = self.scene.label();
        let (label_w, _) = self.text.measure(label, px, true, 400.0 * scale);
        let review = self.scene.review();
        let metrics = review.map(|r| ReviewMetrics {
            prompt_h: self
                .text
                .measure(&r.prompt, px, false, layout::review_text_width(scale))
                .1,
            countdown: r.seconds > 0,
        });
        let lay = layout::pill_layout(scale, label_w, metrics);
        let origin = lay.origin_on(home.info.work, scale);
        let art = PillArt {
            label,
            mark: self.scene.mark_sample(now),
            review: review.map(|r| ReviewArt {
                prompt: &r.prompt,
                remaining: r.remaining(now),
                seconds_left: r.seconds_left(now),
            }),
            pressed: self.pressed,
        };
        if let Some(pm) = raster::pill(&lay, &art, scale, &self.text) {
            present(self.pill, origin.x as i32, origin.y as i32, &pm, 255);
            show(self.pill, true);
        }
        self.pill_layout = Some(lay);
        self.pill_drawn_at = now;
    }

    /// The mouse went down or up at `p` in the pill window.
    fn pointer(&mut self, p: PointF, down: bool) {
        let now = now_ms();
        let hit = self.pill_layout.as_ref().and_then(|l| l.hit(p));
        let fire = if down {
            self.pressed = hit;
            // Keep getting the button-up even if the mouse leaves the pill.
            // SAFETY: the pill is a live window of this thread.
            unsafe { SetCapture(self.pill) };
            // Stop acts on the way down: it must be the fastest control on the screen.
            hit.filter(|b| *b == Button::Stop)
        } else {
            let was = self.pressed.take();
            // SAFETY: releases the capture taken on button-down, if it is still ours.
            unsafe { ReleaseCapture() };
            was.filter(|b| *b != Button::Stop && hit == Some(*b))
        };
        let mut dirty = Dirty::NONE;
        if let Some(button) = fire {
            let (d, event) = self.scene.press(button, now);
            dirty = d;
            if let Some(ev) = event {
                self.shared.emit(ev);
            }
        }
        self.present(dirty, now);
        // The pressed look changed even when nothing fired.
        self.draw_pill(now);
        self.frame(now);
    }

    // ---- frames ----

    /// One step of everything that moves by itself.
    fn frame(&mut self, now: u64) {
        let (dirty, events) = self.scene.tick(now);
        for ev in events {
            self.shared.emit(ev);
        }
        if !self.scene.visible() {
            self.set_timer(0);
            return;
        }
        if dirty.has(Dirty::REVIEW) {
            self.draw_pill(now);
        }
        self.pulse_glow(now);
        if let Some(pos) = self.scene.cursor_pos(now) {
            self.place_cursor(pos, now);
        }
        // The pill's mark and the countdown ring move slowly: redraw them at half rate.
        let st = self.scene.style();
        let mark_moves = matches!(st.mark, MarkMotion::Orbit)
            || (st.mark == MarkMotion::Breathe && st.period_ms > 0);
        let counting = self.scene.review().is_some_and(|r| r.seconds > 0);
        if (mark_moves || counting) && now.saturating_sub(self.pill_drawn_at) >= SLOW_MS as u64 {
            self.draw_pill(now);
        }
        let fast = self.scene.gliding(now) || !self.scene.ripples().is_empty();
        let period = if !self.scene.animating(now) {
            0
        } else if fast {
            FAST_MS
        } else {
            SLOW_MS
        };
        self.set_timer(period);
    }

    /// Run the frame timer at `period_ms`, or stop it for 0.
    fn set_timer(&mut self, period_ms: u32) {
        if period_ms == self.timer_ms {
            return;
        }
        // SAFETY: the controller window belongs to this thread; setting a timer with the same id
        // replaces it.
        unsafe {
            if period_ms == 0 {
                KillTimer(self.ctl, FRAME_TIMER);
            } else {
                SetTimer(self.ctl, FRAME_TIMER, period_ms, None);
            }
        }
        self.timer_ms = period_ms;
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.set_timer(0);
        for m in self.monitors.drain(..) {
            for s in m.strips {
                destroy(s);
            }
            destroy(m.ink);
        }
        destroy(self.cursor);
        destroy(self.pill);
        destroy(self.ctl);
    }
}
