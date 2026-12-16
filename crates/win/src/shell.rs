// Displays, the microphone privacy switch, and opening applications and URLs through the shell.
// Invariants: an application is opened by display name only (see `names::is_plain_app_name`),
// never with arguments; launches never show the shell's own error dialogs; the functions that
// launch run on a thread in a single-threaded apartment (the caller arranges that).

use opendive_core::types::Display;
use opendive_core::{Error, Result};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS, HDC, HMONITOR,
};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, ShellExecuteExW,
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SIGDN, SIGDN_NORMALDISPLAY,
    SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow, SW_RESTORE,
    SW_SHOWNORMAL,
};

use crate::names;
use crate::sys;

/// Most Start-menu entries looked at when searching for an application.
const MAX_APPS: usize = 4000;

// ---------------------------------------------------------------------------------------------
// Displays
// ---------------------------------------------------------------------------------------------

/// Every monitor of the desktop. `scale` is the monitor's DPI scale (effective DPI / 96):
/// coordinates are physical pixels already, so this only says how large the system draws.
pub(crate) fn displays() -> Vec<Display> {
    unsafe extern "system" fn each(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        // SAFETY: `lparam` is the address of the Vec below, alive for the whole enumeration,
        // and the callback runs on the calling thread.
        let out = unsafe { &mut *(lparam.0 as *mut Vec<HMONITOR>) };
        out.push(monitor);
        BOOL(1)
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    // SAFETY: `monitors` outlives the call; the callback only runs during it.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(each),
            LPARAM(&mut monitors as *mut Vec<HMONITOR> as isize),
        );
    }
    let mut out = Vec::with_capacity(monitors.len());
    for (index, monitor) in monitors.into_iter().enumerate() {
        let Some(info) = sys::monitor_info(monitor) else {
            continue;
        };
        out.push(Display {
            id: names::display_id(&info.device, index),
            bounds: info.bounds,
            scale: info.scale,
            refresh_hz: refresh_rate(&info.device_w),
            main: info.primary,
        });
    }
    // The main display first, then left to right.
    out.sort_by_key(|d| (!d.main, d.bounds.x, d.bounds.y));
    out
}

/// Refresh rate of a display device in Hz; 60 when the driver does not say.
fn refresh_rate(device: &[u16; 32]) -> f32 {
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `device` is NUL-terminated (it comes from MONITORINFOEXW) and `mode` carries its
    // own size.
    let ok =
        unsafe { EnumDisplaySettingsW(PCWSTR(device.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) };
    // 0 and 1 both mean "the hardware's default rate".
    if ok.as_bool() && mode.dmDisplayFrequency > 1 {
        mode.dmDisplayFrequency as f32
    } else {
        60.0
    }
}

// ---------------------------------------------------------------------------------------------
// Microphone
// ---------------------------------------------------------------------------------------------

/// Whether the privacy settings let desktop applications use the microphone. True when the
/// setting does not exist (older Windows, which has no such switch).
pub(crate) fn microphone_allowed() -> bool {
    let all = consent(w!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone"
    ));
    let desktop = consent(w!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone\\NonPackaged"
    ));
    all != Some(false) && desktop != Some(false)
}

/// The "Value" of a consent-store key: `Some(true)` for Allow, `Some(false)` for Deny.
fn consent(subkey: PCWSTR) -> Option<bool> {
    let mut buf = [0u16; 32];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: the buffer and its byte size are passed together; the strings are literals.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            w!("Value"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let value = sys::from_wide(&buf);
    if value.eq_ignore_ascii_case("Allow") {
        Some(true)
    } else if value.eq_ignore_ascii_case("Deny") {
        Some(false)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Opening things
// ---------------------------------------------------------------------------------------------

/// Hand `target` to the shell's "open" verb without arguments and without error dialogs.
fn shell_open(target: &str) -> Result<()> {
    let file = sys::wide(target);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| sys::os_err("open", e))
}

/// Open a URL with its default handler. The caller has already checked the scheme; this only
/// refuses what the shell would run or open as a file instead of handing to a browser (see
/// `names::is_openable_url`).
pub(crate) fn open_url(url: &str) -> Result<()> {
    let url = url.trim();
    if !names::is_openable_url(url) {
        return Err(Error::Blocked("not a URL that can be opened".to_string()));
    }
    shell_open(url)
}

/// Bring an application forward if it is running, otherwise start it.
pub(crate) fn open_app(name: &str) -> Result<()> {
    let name = name.trim();
    if !names::is_plain_app_name(name) {
        return Err(Error::Blocked(format!("not an application name: {name:?}")));
    }
    if let Some(hwnd) = running_window(name) {
        bring_forward(hwnd);
        return Ok(());
    }
    // A name the shell resolves by itself: an App Paths entry or something on the path
    // ("notepad", "chrome", "winword").
    if shell_open(name).is_ok() {
        return Ok(());
    }
    // Otherwise look the display name up among the Start menu's applications.
    match find_start_app(name) {
        Some(parsing_name) => shell_open(&format!("shell:AppsFolder\\{parsing_name}")),
        None => Err(Error::NotFound(format!("no application named {name:?}"))),
    }
}

/// A visible top-level window that belongs to the application `name`: its process is called
/// that, or its title ends with the name the way application titles do.
fn running_window(name: &str) -> Option<HWND> {
    struct Ctx<'a> {
        name: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the address of the `Ctx` below, alive for the whole enumeration,
        // and the callback runs on the calling thread.
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx<'_>) };
        // SAFETY: a plain query on a window handle the system just handed us.
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        let title = sys::window_title(hwnd);
        // A suspended Store app keeps a "visible" window that the compositor hides; bringing
        // that forward shows nothing, so it has to be started the normal way.
        if title.is_empty() || sys::is_cloaked(hwnd) {
            return BOOL(1);
        }
        let (pid, _) = sys::window_pid_tid(hwnd);
        if sys::process_name(pid).eq_ignore_ascii_case(ctx.name)
            || names::title_is_app(&title, ctx.name)
        {
            ctx.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut ctx = Ctx { name, found: None };
    // SAFETY: `ctx` outlives the call. Stopping early makes EnumWindows report an error,
    // which is not one.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut ctx as *mut Ctx<'_> as isize)) };
    ctx.found
}

/// Make a window the foreground window, restoring it first when it is minimised.
fn bring_forward(hwnd: HWND) {
    // SAFETY: plain window calls on a handle that was valid a moment ago; a window that has
    // closed since makes them fail harmlessly.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        if !SetForegroundWindow(hwnd).as_bool() {
            // Windows only lets a process take the foreground right after it produced input.
            crate::inject::tap_alt();
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// The parsing name (application user model id) of the Start-menu application whose display
/// name matches `name` best.
fn find_start_app(name: &str) -> Option<String> {
    // SAFETY: COM calls on shell objects created here, on a thread with COM initialised.
    // Strings the shell allocates are copied and freed in `take_string`.
    unsafe {
        let folder: IShellItem =
            SHCreateItemFromParsingName(w!("shell:AppsFolder"), None::<&IBindCtx>).ok()?;
        let items: IEnumShellItems = folder
            .BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)
            .ok()?;
        let mut best: Option<(u8, usize, String)> = None;
        for _ in 0..MAX_APPS {
            let mut slot: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if items.Next(&mut slot, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = slot[0].take() else {
                break;
            };
            let Some(display) = take_string(&item, SIGDN_NORMALDISPLAY) else {
                continue;
            };
            let Some(score) = names::match_score(&display, name) else {
                continue;
            };
            // Among equal scores the shortest name is the closest to what was asked for.
            let better = match &best {
                None => true,
                Some((s, len, _)) => score > *s || (score == *s && display.len() < *len),
            };
            if better {
                if let Some(parsing) = take_string(&item, SIGDN_PARENTRELATIVEPARSING) {
                    best = Some((score, display.len(), parsing));
                }
            }
            if score == 3 {
                break;
            }
        }
        best.map(|(_, _, parsing)| parsing)
    }
}

/// One of a shell item's names, copied into a `String`.
unsafe fn take_string(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: GetDisplayName returns a NUL-terminated string allocated with CoTaskMemAlloc,
    // which is copied and then freed exactly once.
    unsafe {
        let raw = item.GetDisplayName(kind).ok()?;
        if raw.is_null() {
            return None;
        }
        let text = String::from_utf16_lossy(raw.as_wide());
        CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
        Some(text)
    }
}
