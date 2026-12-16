// The few operating-system calls Tauri does not offer: who had the keyboard before the bar
// took it, giving it back, and showing a window without taking it at all.
// Invariants: nothing here injects input or changes another app's state beyond bringing the
// app the user was in back to the front; the functions marked "main thread" must be called
// there (use `AppHandle::run_on_main_thread`).

/// The app (macOS: process id) or window (Windows: handle) that was in front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrontApp(pub isize);

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    use objc2::runtime::AnyObject;
    use objc2::{msg_send, MainThreadMarker};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationOptions, NSRunningApplication, NSWorkspace,
    };

    use super::FrontApp;

    // NSWindowCollectionBehavior bits (AppKit's NSWindow.h).
    const CAN_JOIN_ALL_SPACES: usize = 1 << 0;
    const STATIONARY: usize = 1 << 4;
    const IGNORES_CYCLE: usize = 1 << 6;
    const FULL_SCREEN_AUXILIARY: usize = 1 << 8;

    pub fn frontmost() -> Option<FrontApp> {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        let pid = app.processIdentifier();
        (pid > 0 && pid as u32 != std::process::id()).then_some(FrontApp(pid as isize))
    }

    pub fn activate(app: FrontApp) {
        if let Some(running) =
            NSRunningApplication::runningApplicationWithProcessIdentifier(app.0 as i32)
        {
            running.activateWithOptions(NSApplicationActivationOptions::empty());
        }
    }

    /// Main thread.
    pub fn is_active() -> bool {
        MainThreadMarker::new().is_some_and(|mtm| NSApplication::sharedApplication(mtm).isActive())
    }

    /// Main thread. Lets the bar follow the user to every Space, including another app's
    /// full-screen Space, and keeps it out of the window cycle.
    pub fn tune_bar(ns_window: *mut c_void) {
        if ns_window.is_null() || MainThreadMarker::new().is_none() {
            return;
        }
        let window = ns_window as *mut AnyObject;
        // SAFETY: `ns_window` is the live NSWindow Tauri handed out, used on the main thread.
        // Both selectors exist on every NSWindow; the argument and return types match AppKit's
        // declarations (NSUInteger options, BOOL flag).
        unsafe {
            let behavior: usize = msg_send![window, collectionBehavior];
            let _: () = msg_send![window, setCollectionBehavior: behavior | CAN_JOIN_ALL_SPACES | STATIONARY | IGNORES_CYCLE | FULL_SCREEN_AUXILIARY];
            let _: () = msg_send![window, setHidesOnDeactivate: false];
        }
    }

    /// Main thread. Put the window on screen without making the app active.
    pub fn show_inactive(ns_window: *mut c_void) {
        if ns_window.is_null() || MainThreadMarker::new().is_none() {
            return;
        }
        let window = ns_window as *mut AnyObject;
        // SAFETY: as in `tune_bar`; -orderFrontRegardless takes no arguments.
        unsafe {
            let _: () = msg_send![window, orderFrontRegardless];
        }
    }

    /// Main thread. The window's number in the window server, for the developer screenshots.
    pub fn window_number(ns_window: *mut c_void) -> isize {
        if ns_window.is_null() || MainThreadMarker::new().is_none() {
            return 0;
        }
        let window = ns_window as *mut AnyObject;
        // SAFETY: as in `tune_bar`; -windowNumber returns an NSInteger.
        unsafe { msg_send![window, windowNumber] }
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, IsWindow, SetForegroundWindow, ShowWindow,
        SW_SHOWNOACTIVATE,
    };

    use super::FrontApp;

    pub fn frontmost() -> Option<FrontApp> {
        // SAFETY: plain queries; a null or stale handle is handled by the callee.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            (pid != 0 && pid != std::process::id()).then_some(FrontApp(hwnd as isize))
        }
    }

    pub fn activate(app: FrontApp) {
        let hwnd = app.0 as HWND;
        // SAFETY: the handle is checked with IsWindow first; SetForegroundWindow fails
        // harmlessly when the system does not allow the change.
        unsafe {
            if IsWindow(hwnd) != 0 {
                SetForegroundWindow(hwnd);
            }
        }
    }

    pub fn is_active() -> bool {
        // SAFETY: plain queries.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            pid == std::process::id()
        }
    }

    pub fn tune_bar(_window: *mut c_void) {}

    pub fn show_inactive(hwnd: *mut c_void) {
        if hwnd.is_null() {
            return;
        }
        // SAFETY: `hwnd` is the live window handle Tauri handed out.
        unsafe {
            ShowWindow(hwnd as HWND, SW_SHOWNOACTIVATE);
        }
    }

    pub fn window_number(_window: *mut c_void) -> isize {
        0
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use std::ffi::c_void;

    use super::FrontApp;

    pub fn frontmost() -> Option<FrontApp> {
        None
    }
    pub fn activate(_app: FrontApp) {}
    pub fn is_active() -> bool {
        false
    }
    pub fn tune_bar(_window: *mut c_void) {}
    pub fn show_inactive(_window: *mut c_void) {}
    pub fn window_number(_window: *mut c_void) -> isize {
        0
    }
}

pub use imp::{activate, frontmost, is_active, show_inactive, tune_bar, window_number};

/// The native handle of a Tauri window as the functions above take it: the NSWindow on macOS,
/// the HWND on Windows.
pub fn handle(window: &tauri::WebviewWindow) -> *mut std::ffi::c_void {
    #[cfg(target_os = "macos")]
    {
        window.ns_window().unwrap_or(std::ptr::null_mut())
    }
    #[cfg(windows)]
    {
        window.hwnd().map(|h| h.0).unwrap_or(std::ptr::null_mut())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = window;
        std::ptr::null_mut()
    }
}
