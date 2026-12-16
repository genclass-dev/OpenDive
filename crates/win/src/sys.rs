// Small Win32 helpers shared by the Windows backend: error conversion, strings, DPI awareness,
// the foreground window and its process, monitors, integrity levels, and the worker thread
// that owns COM state.
// Invariants: nothing here panics on an OS failure; every rectangle and point is in physical
// virtual-desktop pixels (callers on foreign threads enter `DpiScope` first); handles opened
// here are closed before returning.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use opendive_core::types::{Point, Rect};
use opendive_core::{Error, Result};
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, GetDpiForMonitor, GetThreadDpiAwarenessContext,
    SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindow,
    GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    GWL_STYLE, GW_OWNER, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WS_POPUP,
};

use crate::geom::rect_ltrb;

/// Turn a `windows` error into the shared error type, saying what was being attempted.
pub(crate) fn os_err(what: &str, e: windows::core::Error) -> Error {
    Error::Os(format!(
        "{what}: {} (0x{:08X})",
        e.message(),
        e.code().0 as u32
    ))
}

/// A NUL-terminated UTF-16 copy of `s` for Win32 calls.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The string in a UTF-16 buffer, up to the first NUL.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// A COM interface pointer (or a set of them) allowed to cross to another thread.
pub(crate) struct Agile<T>(pub T);

// SAFETY: only used for UI Automation client objects and window handles. UI Automation client
// objects are free-threaded: they can be used from any thread that has joined the multithreaded
// apartment, which every thread that receives an `Agile` value does before touching it.
unsafe impl<T> Send for Agile<T> {}

// ---------------------------------------------------------------------------------------------
// DPI awareness
// ---------------------------------------------------------------------------------------------

/// True when the process-wide setting could not be made Per-Monitor-V2, so every backend entry
/// point must switch its own thread instead.
static THREAD_DPI_NEEDED: AtomicBool = AtomicBool::new(false);

/// Make the process Per-Monitor-V2 DPI aware so every coordinate is a physical pixel. When the
/// host already fixed another awareness (manifest or an earlier call), fall back to switching
/// each backend thread while it works.
pub(crate) fn init_dpi() {
    // SAFETY: plain calls with constant arguments; failure is reported through the result.
    unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() {
            return;
        }
        let current = GetThreadDpiAwarenessContext();
        let already =
            AreDpiAwarenessContextsEqual(current, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                .as_bool();
        THREAD_DPI_NEEDED.store(!already, Ordering::Relaxed);
    }
}

/// Keeps the current thread Per-Monitor-V2 aware for as long as it lives. Free when the whole
/// process already is.
pub(crate) struct DpiScope {
    previous: Option<DPI_AWARENESS_CONTEXT>,
}

impl DpiScope {
    pub(crate) fn enter() -> Self {
        if !THREAD_DPI_NEEDED.load(Ordering::Relaxed) {
            return Self { previous: None };
        }
        // SAFETY: switches only the calling thread; the previous context is restored on drop.
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        Self {
            previous: if previous.0.is_null() {
                None
            } else {
                Some(previous)
            },
        }
    }
}

impl Drop for DpiScope {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            // SAFETY: restores the context this thread had before `enter`.
            unsafe {
                SetThreadDpiAwarenessContext(previous);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Windows, processes, monitors
// ---------------------------------------------------------------------------------------------

/// The window the user is working in, if there is one.
pub(crate) fn foreground() -> Option<HWND> {
    // SAFETY: no arguments; a null handle means no foreground window.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        None
    } else {
        Some(hwnd)
    }
}

pub(crate) fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: the buffer outlives the call and its length is passed with it.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.clamp(0, buf.len() as i32) as usize])
}

pub(crate) fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: the buffer outlives the call and its length is passed with it.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.clamp(0, buf.len() as i32) as usize])
}

/// Process id and thread id that own a window.
pub(crate) fn window_pid_tid(hwnd: HWND) -> (u32, u32) {
    let mut pid = 0u32;
    // SAFETY: `pid` outlives the call.
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid, tid)
}

/// The visible frame of a window (without the invisible resize borders).
pub(crate) fn window_frame(hwnd: HWND) -> Rect {
    let mut r = RECT::default();
    // SAFETY: `r` is a RECT of the size passed.
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if !ok || r.right <= r.left {
        // SAFETY: `r` outlives the call.
        if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
            return Rect::default();
        }
    }
    rect_ltrb(r.left, r.top, r.right, r.bottom)
}

/// True for a window the compositor hides (another virtual desktop, a suspended app).
pub(crate) fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `cloaked` is a u32 of the size passed.
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok();
    ok && cloaked != 0
}

/// Executable name of a process without its folder and ".exe" (for example "notepad").
pub(crate) fn process_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    // SAFETY: the handle is closed below; the buffer length is passed with the buffer.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(process);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
        exe_stem(&path)
    }
}

fn exe_stem(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let lower = file.to_ascii_lowercase();
    if lower.ends_with(".exe") {
        file[..file.len() - 4].to_string()
    } else {
        file.to_string()
    }
}

/// Bounds of the whole virtual desktop (all monitors).
pub(crate) fn virtual_desktop() -> Rect {
    // SAFETY: reads system metrics only.
    unsafe {
        Rect::new(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

pub(crate) fn cursor_pos() -> Point {
    let mut p = POINT::default();
    // SAFETY: `p` outlives the call.
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return Point::default();
    }
    Point::new(p.x, p.y)
}

/// What is known about one monitor.
#[derive(Clone, Debug)]
pub(crate) struct MonitorInfo {
    pub bounds: Rect,
    /// Effective DPI divided by 96.
    pub scale: f32,
    pub primary: bool,
    /// Device name such as `\\.\DISPLAY1`.
    pub device: String,
    /// Device name as NUL-terminated UTF-16, for calls that take it back.
    pub device_w: [u16; 32],
}

pub(crate) fn monitor_info(monitor: HMONITOR) -> Option<MonitorInfo> {
    if monitor.0.is_null() {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: MONITORINFOEXW starts with MONITORINFO and cbSize says which one this is.
    let ok = unsafe {
        GetMonitorInfoW(
            monitor,
            &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
        )
    };
    if !ok.as_bool() {
        return None;
    }
    let (mut dx, mut dy) = (96u32, 96u32);
    // SAFETY: both out values outlive the call.
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() || dx == 0
    {
        dx = 96;
    }
    let r = info.monitorInfo.rcMonitor;
    Some(MonitorInfo {
        bounds: rect_ltrb(r.left, r.top, r.right, r.bottom),
        scale: dx as f32 / 96.0,
        // MONITORINFOF_PRIMARY
        primary: info.monitorInfo.dwFlags & 1 != 0,
        device: from_wide(&info.szDevice),
        device_w: info.szDevice,
    })
}

/// The monitor a window is on (the nearest one when it straddles several).
pub(crate) fn monitor_of_window(hwnd: HWND) -> Option<MonitorInfo> {
    // SAFETY: returns a monitor handle or null.
    monitor_info(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })
}

pub(crate) fn primary_monitor() -> Option<MonitorInfo> {
    // SAFETY: returns a monitor handle or null.
    monitor_info(unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
}

/// Visible pop-up windows of the foreground window's process that sit in front of it: open
/// menus, drop-down lists and owned dialogs. Front to back, at most `max`. Windows behind the
/// foreground window are never returned, so another window of the same application is not
/// mistaken for a menu.
pub(crate) fn popups_of(foreground: HWND, max: usize) -> Vec<HWND> {
    struct Ctx {
        foreground: HWND,
        pid: u32,
        max: usize,
        out: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the address of the `Ctx` below, alive for the whole enumeration,
        // and EnumWindows calls back on the calling thread.
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        if hwnd == ctx.foreground {
            // EnumWindows goes front to back: everything from here on is behind the window.
            return BOOL(0);
        }
        // SAFETY: plain queries on a window handle the system just handed us.
        let wanted = unsafe {
            IsWindowVisible(hwnd).as_bool()
                && (GetWindowLongW(hwnd, GWL_STYLE) as u32) & WS_POPUP.0 != 0
        };
        if !wanted {
            return BOOL(1);
        }
        let (pid, _) = window_pid_tid(hwnd);
        if pid != ctx.pid || is_cloaked(hwnd) {
            return BOOL(1);
        }
        // Only windows that belong to the foreground window: owned by it, or menu-like
        // (menus and drop-downs are often owned by nothing or by a hidden helper).
        // SAFETY: plain query; an error means there is no owner.
        let owner = unsafe { GetWindow(hwnd, GW_OWNER) }.unwrap_or_default();
        let class = class_name(hwnd);
        let menu_like = class == "#32768"
            || class == "ComboLBox"
            || class == "DropDown"
            || class.contains("Popup")
            || class.contains("Menu")
            || class.starts_with("Chrome_WidgetWin_")
            || class == "MozillaDropShadowWindowClass";
        if owner != ctx.foreground && !menu_like {
            return BOOL(1);
        }
        if class == "tooltips_class32" || window_frame(hwnd).is_empty() {
            return BOOL(1);
        }
        ctx.out.push(hwnd);
        BOOL((ctx.out.len() < ctx.max) as i32)
    }
    let (pid, _) = window_pid_tid(foreground);
    let mut ctx = Ctx {
        foreground,
        pid,
        max,
        out: Vec::new(),
    };
    if max == 0 || pid == 0 {
        return ctx.out;
    }
    // SAFETY: `ctx` outlives the call; the callback only runs during it. Stopping the
    // enumeration early makes EnumWindows report an error, which is not one.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut ctx as *mut Ctx as isize)) };
    ctx.out
}

// ---------------------------------------------------------------------------------------------
// Integrity levels
// ---------------------------------------------------------------------------------------------

/// Integrity level RID of a process token (0x2000 medium, 0x3000 high, 0x4000 system).
fn integrity_of_process(process: HANDLE) -> Option<u32> {
    // SAFETY: the token handle is closed below; the buffer is larger than any integrity label
    // and the SID pointer is only read while the buffer is alive.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_err() {
            return None;
        }
        let mut buf = [0u64; 16];
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            std::mem::size_of_val(&buf) as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let count = GetSidSubAuthorityCount(sid);
        if count.is_null() || *count == 0 {
            return None;
        }
        let rid = GetSidSubAuthority(sid, (*count - 1) as u32);
        if rid.is_null() {
            None
        } else {
            Some(*rid)
        }
    }
}

/// True when `pid` runs at a higher integrity level than this process, so its windows can be
/// neither read nor driven. A process that cannot even be opened counts as higher.
pub(crate) fn higher_integrity(pid: u32) -> bool {
    // SAFETY: the process handle is closed below; the pseudo handle needs no closing.
    unsafe {
        if pid == 0 || pid == GetCurrentProcessId() {
            return false;
        }
        let Some(mine) = integrity_of_process(GetCurrentProcess()) else {
            return false;
        };
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return true;
        };
        let theirs = integrity_of_process(process);
        let _ = CloseHandle(process);
        match theirs {
            Some(theirs) => theirs > mine,
            None => true,
        }
    }
}

/// True when the foreground window belongs to a process this one cannot drive.
pub(crate) fn elevated_foreground() -> bool {
    match foreground() {
        Some(hwnd) => higher_integrity(window_pid_tid(hwnd).0),
        None => false,
    }
}

// ---------------------------------------------------------------------------------------------
// COM and the worker thread
// ---------------------------------------------------------------------------------------------

/// COM initialised on the current thread for as long as this lives.
pub(crate) struct ComScope {
    uninit: bool,
}

impl ComScope {
    /// Join the multithreaded apartment.
    pub(crate) fn mta() -> Self {
        Self::with(COINIT_MULTITHREADED)
    }

    /// Enter a single-threaded apartment, which the shell's launch APIs expect.
    pub(crate) fn sta() -> Self {
        Self::with(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
    }

    pub(crate) fn with(mode: COINIT) -> Self {
        // SAFETY: balanced by CoUninitialize in drop when (and only when) this call succeeded.
        // A thread already in another apartment reports RPC_E_CHANGED_MODE; COM is usable
        // there all the same and must not be uninitialised by us.
        let hr = unsafe { CoInitializeEx(None, mode) };
        Self { uninit: hr.is_ok() }
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: pairs with the successful CoInitializeEx in `with`.
            unsafe { CoUninitialize() };
        }
    }
}

type Job<S> = Box<dyn FnOnce(&mut S) + Send>;

/// A dedicated thread in the multithreaded apartment that owns state `S` (COM objects that must
/// stay on one thread). Work is sent to it as closures and answers come back with a deadline.
pub(crate) struct Worker<S: 'static> {
    tx: mpsc::Sender<Job<S>>,
}

impl<S: 'static> Worker<S> {
    /// Start the thread and build its state there. Fails when `init` fails or does not finish
    /// within five seconds.
    pub(crate) fn spawn(
        name: &'static str,
        init: impl FnOnce() -> Result<S> + Send + 'static,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Job<S>>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let _com = ComScope::mta();
                let _dpi = DpiScope::enter();
                let mut state = match init() {
                    Ok(state) => {
                        let _ = ready_tx.send(Ok(()));
                        state
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                // Ends when every sender is gone, that is when the backend is dropped.
                while let Ok(job) = rx.recv() {
                    job(&mut state);
                }
                drop(state);
            })
            .map_err(|e| Error::Os(format!("could not start the {name} thread: {e}")))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self { tx }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(Error::Timeout(format!("the {name} thread did not start"))),
        }
    }

    /// Run `f` on the worker and wait at most `wait` for its answer. Work that is still queued
    /// when the wait is over is skipped, so a slow call never builds a backlog.
    pub(crate) fn call<R: Send + 'static>(
        &self,
        what: &'static str,
        wait: Duration,
        f: impl FnOnce(&mut S) -> R + Send + 'static,
    ) -> Result<R> {
        let give_up = Instant::now() + wait;
        let (reply_tx, reply_rx) = mpsc::sync_channel::<R>(1);
        let job: Job<S> = Box::new(move |state| {
            if Instant::now() >= give_up {
                return;
            }
            let _ = reply_tx.send(f(state));
        });
        self.tx
            .send(job)
            .map_err(|_| Error::Os(format!("{what}: the worker thread has stopped")))?;
        match reply_rx.recv_timeout(wait) {
            Ok(r) => Ok(r),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::Timeout(what.to_string())),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // The job was skipped (deadline already over) or the thread died.
                Err(Error::Timeout(what.to_string()))
            }
        }
    }
}
