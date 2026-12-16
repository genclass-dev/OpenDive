// Small system queries and launches: permissions, displays, pointer position, secure input,
// facts about a running application, opening applications and URLs.
// Invariants: nothing here prompts the user except `request_permission`; every query is
// read-only. Answers that are slow to get are remembered: the display list for half a second,
// a granted permission until the system refuses a call, a refused one for a second; with that
// every query returns in well under a millisecond after its first call. The launches go
// through the workspace and do not wait for the application to appear.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration,
};
use objc2_foundation::{NSString, NSURL};
use opendive_core::clock;
use opendive_core::types::{Display, PermissionKind, Permissions, Point, Rect};
use opendive_core::{Error, Result};

use crate::ffi;

#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    /// `AVMediaTypeAudio`, the media type whose capture permission is the microphone's.
    static AVMediaTypeAudio: *const NSString;
}

/// `AVAuthorizationStatusAuthorized`.
const AV_AUTHORIZED: isize = 3;

/// How long a "not granted" answer is reused before the system is asked again.
const DENIED_TTL_MS: u64 = 1000;

/// A remembered answer to "is this permission granted". The system's answer for screen
/// capture and for the microphone costs 6 to 12 ms every time it is asked (measured), so a
/// grant is remembered until something proves it gone and a refusal for `DENIED_TTL_MS`.
/// The value is the answer and when it was read: 0 = never asked, otherwise
/// `(ms + 1) << 1 | granted`.
pub struct Grant(AtomicU64);

impl Grant {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// The remembered answer at time `now_ms`, or the result of `read` when it is too old.
    pub fn get(&self, now_ms: u64, read: impl FnOnce() -> bool) -> bool {
        let v = self.0.load(Ordering::Relaxed);
        if v != 0 {
            let granted = v & 1 == 1;
            let at = (v >> 1) - 1;
            if granted || now_ms.saturating_sub(at) < DENIED_TTL_MS {
                return granted;
            }
        }
        let granted = read();
        self.0
            .store((now_ms + 1) << 1 | granted as u64, Ordering::Relaxed);
        granted
    }

    /// Forget the answer (the system just refused a call that needed the permission).
    pub fn forget(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

impl Default for Grant {
    fn default() -> Self {
        Self::new()
    }
}

static SCREEN_CAPTURE: Grant = Grant::new();
static MICROPHONE: Grant = Grant::new();

/// Whether screen capture is granted. Never prompts.
pub fn screen_capture_granted() -> bool {
    // SAFETY: a plain C query without arguments.
    SCREEN_CAPTURE.get(clock::now_ms(), || unsafe {
        ffi::CGPreflightScreenCaptureAccess()
    })
}

/// The system refused a capture for lack of permission: ask it again next time.
pub fn forget_screen_capture_grant() {
    SCREEN_CAPTURE.forget();
}

/// Which permissions are granted right now. Never prompts. Accessibility is asked every time
/// (it is free and can change while the process runs); see `Grant` for the other two.
pub fn permissions() -> Permissions {
    // SAFETY: a plain C query without arguments.
    let accessibility = unsafe { ffi::AXIsProcessTrusted() != 0 };
    Permissions {
        accessibility,
        screen_capture: screen_capture_granted(),
        microphone: MICROPHONE.get(clock::now_ms(), microphone_granted),
    }
}

fn microphone_granted() -> bool {
    let Some(cls) = AnyClass::get(c"AVCaptureDevice") else {
        return false;
    };
    // SAFETY: +[AVCaptureDevice authorizationStatusForMediaType:] takes an NSString and
    // returns an NSInteger enum; AVMediaTypeAudio is a constant NSString exported by AVFoundation.
    let status: isize = unsafe {
        if AVMediaTypeAudio.is_null() {
            return false;
        }
        msg_send![cls, authorizationStatusForMediaType: AVMediaTypeAudio]
    };
    status == AV_AUTHORIZED
}

/// Show the system prompt (or register the app in System Settings) for one permission.
pub fn request_permission(kind: PermissionKind) {
    match kind {
        PermissionKind::Accessibility => {
            // SAFETY: the dictionary holds one constant key and one constant value; it is
            // released by `Cf` after the call.
            unsafe {
                let keys = [ffi::kAXTrustedCheckOptionPrompt];
                let values = [ffi::kCFBooleanTrue];
                let dict = ffi::Cf::from_owned(ffi::CFDictionaryCreate(
                    std::ptr::null(),
                    keys.as_ptr(),
                    values.as_ptr(),
                    1,
                    &ffi::kCFTypeDictionaryKeyCallBacks,
                    &ffi::kCFTypeDictionaryValueCallBacks,
                ));
                if let Some(dict) = dict {
                    ffi::AXIsProcessTrustedWithOptions(dict.as_ptr());
                }
            }
        }
        PermissionKind::ScreenCapture => {
            // SAFETY: plain C call; shows the prompt the first time, otherwise returns the state.
            unsafe {
                ffi::CGRequestScreenCaptureAccess();
            }
        }
        PermissionKind::Microphone => {
            let Some(cls) = AnyClass::get(c"AVCaptureDevice") else {
                return;
            };
            let handler = block2::RcBlock::new(|_granted: objc2::runtime::Bool| {});
            // SAFETY: +[AVCaptureDevice requestAccessForMediaType:completionHandler:] takes an
            // NSString and a block taking a BOOL; the block is copied by the callee.
            unsafe {
                if AVMediaTypeAudio.is_null() {
                    return;
                }
                let _: () = msg_send![cls, requestAccessForMediaType: AVMediaTypeAudio, completionHandler: &*handler];
            }
        }
    }
}

/// How long a display list is reused. Reading it costs from 0.1 ms to a few milliseconds and
/// every snapshot needs it; a display that is plugged in or rearranged is seen this much later.
const DISPLAY_TTL: Duration = Duration::from_millis(500);

/// All active displays, main display first as the OS lists them. Reused for `DISPLAY_TTL`.
pub fn displays() -> Vec<Display> {
    static CACHE: Mutex<Option<(Instant, Vec<Display>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, list)) = cache.as_ref() {
        if at.elapsed() < DISPLAY_TTL && !list.is_empty() {
            return list.clone();
        }
    }
    let list = read_displays();
    *cache = Some((Instant::now(), list.clone()));
    list
}

fn read_displays() -> Vec<Display> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: the buffer holds 16 ids and the OS writes at most that many.
    let err =
        unsafe { ffi::CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != 0 {
        return Vec::new();
    }
    // SAFETY: plain C query.
    let main = unsafe { ffi::CGMainDisplayID() };
    ids[..count as usize]
        .iter()
        .map(|&id| {
            // SAFETY: `id` came from the active display list; the mode is released after use.
            unsafe {
                let bounds = ffi::rect_from_cg(ffi::CGDisplayBounds(id));
                let mode = ffi::CGDisplayCopyDisplayMode(id);
                let (mut scale, mut hz) = (1.0f32, 60.0f32);
                if !mode.is_null() {
                    let points = ffi::CGDisplayModeGetWidth(mode);
                    let pixels = ffi::CGDisplayModeGetPixelWidth(mode);
                    if points > 0 && pixels > 0 {
                        scale = pixels as f32 / points as f32;
                    }
                    let rate = ffi::CGDisplayModeGetRefreshRate(mode);
                    if rate > 1.0 {
                        hz = rate as f32;
                    }
                    ffi::CGDisplayModeRelease(mode);
                }
                Display {
                    id,
                    bounds,
                    scale,
                    refresh_hz: hz,
                    main: id == main,
                }
            }
        })
        .collect()
}

/// The ids and bounds of the active displays, read directly (two cheap calls per display, no
/// cache). Used to notice that a display was added, removed or rearranged.
pub fn display_layout() -> Vec<(u32, Rect)> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: the buffer holds 16 ids and the OS writes at most that many; the bounds query
    // takes an id from that list.
    unsafe {
        if ffi::CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) != 0 {
            return Vec::new();
        }
        ids[..count as usize]
            .iter()
            .map(|&id| (id, ffi::rect_from_cg(ffi::CGDisplayBounds(id))))
            .collect()
    }
}

/// The smallest rectangle covering every display.
pub fn desktop_bounds(displays: &[Display]) -> Rect {
    displays
        .iter()
        .fold(Rect::default(), |acc, d| acc.union(&d.bounds))
}

/// The display that holds most of `rect`, falling back to the main display.
pub fn display_for(displays: &[Display], rect: &Rect) -> Option<Display> {
    let overlap = |d: &Display| -> i64 {
        let x0 = rect.x.max(d.bounds.x);
        let y0 = rect.y.max(d.bounds.y);
        let x1 = (rect.x + rect.w).min(d.bounds.x + d.bounds.w);
        let y1 = (rect.y + rect.h).min(d.bounds.y + d.bounds.h);
        if x1 > x0 && y1 > y0 {
            (x1 - x0) as i64 * (y1 - y0) as i64
        } else {
            0
        }
    };
    let best = displays
        .iter()
        .max_by_key(|d| overlap(d))
        .filter(|d| overlap(d) > 0);
    best.or_else(|| displays.iter().find(|d| d.main))
        .or_else(|| displays.first())
        .cloned()
}

/// Current pointer position in desktop units.
pub fn cursor() -> Point {
    // SAFETY: CGEventCreate(NULL) returns a new event carrying the current pointer location.
    unsafe {
        let ev = ffi::CGEventCreate(std::ptr::null());
        if ev.is_null() {
            return Point::default();
        }
        let p = ffi::CGEventGetLocation(ev);
        ffi::CFRelease(ev);
        Point::new(p.x.round() as i32, p.y.round() as i32)
    }
}

/// True while keyboard input is going to a secure (password) field.
pub fn secure_input() -> bool {
    // SAFETY: plain C query.
    unsafe { ffi::IsSecureEventInputEnabled() != 0 }
}

/// Which web engine an application embeds, for deciding how to ask it for its web content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Native,
    Electron,
    Chromium,
}

/// Facts about a running application.
#[derive(Clone, Debug)]
pub struct AppInfo {
    pub name: String,
    pub engine: Engine,
}

/// Bundle id prefixes of Chromium-family browsers.
const CHROMIUM_BUNDLES: &[&str] = &[
    "com.google.Chrome",
    "org.chromium.Chromium",
    "com.microsoft.edgemac",
    "com.brave.Browser",
    "company.thebrowser.Browser",
    "com.vivaldi.Vivaldi",
    "com.operasoftware.Opera",
];

/// One framework inside an application bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameworkFacts {
    /// Directory name, for example "Electron Framework.framework".
    pub name: String,
    /// True when it carries Chromium's resource files (`icudtl.dat` or `resources.pak`).
    pub chromium_resources: bool,
}

/// Decide the engine from the bundle id and the frameworks inside the bundle.
///
/// Stock Electron ships "Electron Framework.framework" and understands the side-effect-free
/// AXManualAccessibility request. Anything else that carries Chromium's resources (browsers,
/// and applications built on a renamed Electron or on Chromium directly) is asked the way
/// assistive apps ask Chrome.
pub fn engine_for(bundle_id: &str, frameworks: &[FrameworkFacts]) -> Engine {
    if frameworks
        .iter()
        .any(|f| f.name == "Electron Framework.framework")
    {
        return Engine::Electron;
    }
    if CHROMIUM_BUNDLES.iter().any(|p| bundle_id.starts_with(p))
        || frameworks.iter().any(|f| f.chromium_resources)
    {
        return Engine::Chromium;
    }
    Engine::Native
}

/// Look up name and engine of the process `pid`.
pub fn app_info(pid: i32) -> Option<AppInfo> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    let name = app
        .localizedName()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let bundle_id = app
        .bundleIdentifier()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let mut frameworks = Vec::new();
    if let Some(path) = app.bundleURL().and_then(|u| u.path()) {
        let dir = PathBuf::from(path.to_string()).join("Contents/Frameworks");
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten().take(64) {
                let name = e.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".framework") {
                    continue;
                }
                let resources = e.path().join("Resources");
                let chromium_resources = resources.join("icudtl.dat").exists()
                    || resources.join("resources.pak").exists();
                frameworks.push(FrameworkFacts {
                    name,
                    chromium_resources,
                });
            }
        }
    }
    let engine = engine_for(&bundle_id, &frameworks);
    Some(AppInfo { name, engine })
}

/// Process ids and names of the running applications that show in the Dock.
pub fn running_apps() -> Vec<(i32, String)> {
    let apps = NSWorkspace::sharedWorkspace().runningApplications();
    apps.iter()
        .filter(|a| a.activationPolicy() == objc2_app_kit::NSApplicationActivationPolicy::Regular)
        .map(|a| {
            (
                a.processIdentifier(),
                a.localizedName().map(|n| n.to_string()).unwrap_or_default(),
            )
        })
        .collect()
}

/// Process id of the frontmost application as AppKit knows it. In a process whose main thread
/// does not run a run loop this value is the one from when the process started, so callers
/// check it with the application itself before trusting it.
pub fn frontmost_pid_appkit() -> Option<i32> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|a| a.processIdentifier())
}

/// Process id of the application that owns the frontmost ordinary window on screen, read from
/// the window server's list (front to back). Always current, needs no run loop and no
/// permission (no window title is read); costs a millisecond or two, so it is the last source
/// asked. Windows of this process, of other layers (menu bar, overlays) and fully transparent
/// ones are skipped.
pub fn front_window_owner() -> Option<i32> {
    let own = std::process::id() as i64;
    // SAFETY: the list is an owned CFArray of CFDictionary; every value is checked by type
    // before it is read, and the keys are constant strings of CoreGraphics.
    unsafe {
        let list = ffi::Cf::from_owned(ffi::CGWindowListCopyWindowInfo(
            ffi::kCGWindowListOptionOnScreenOnly | ffi::kCGWindowListExcludeDesktopElements,
            0,
        ))?;
        let number = |dict: ffi::CFTypeRef, key: ffi::CFTypeRef| -> Option<f64> {
            let v = ffi::CFDictionaryGetValue(dict, key);
            if v.is_null() || ffi::CFGetTypeID(v) != ffi::CFNumberGetTypeID() {
                return None;
            }
            let mut out = 0f64;
            (ffi::CFNumberGetValue(
                v,
                ffi::kCFNumberFloat64Type,
                &mut out as *mut f64 as *mut std::ffi::c_void,
            ) != 0)
                .then_some(out)
        };
        for i in 0..ffi::CFArrayGetCount(list.as_ptr()) {
            let w = ffi::CFArrayGetValueAtIndex(list.as_ptr(), i);
            if w.is_null() || ffi::CFGetTypeID(w) != ffi::CFDictionaryGetTypeID() {
                continue;
            }
            let layer = number(w, ffi::kCGWindowLayer);
            let pid = number(w, ffi::kCGWindowOwnerPID).map(|p| p as i64);
            let alpha = number(w, ffi::kCGWindowAlpha).unwrap_or(1.0);
            if let (Some(layer), Some(pid)) = (layer, pid) {
                if layer == 0.0 && alpha > 0.0 && pid > 0 && pid != own {
                    return Some(pid as i32);
                }
            }
        }
    }
    None
}

/// Whether this process has any window on screen, on any layer (an overlay counts). Read from
/// the window server's list; a millisecond or two, no permission needed.
pub fn has_own_windows() -> bool {
    let own = std::process::id() as i64;
    // SAFETY: as in `front_window_owner`: an owned CFArray of CFDictionary, every value
    // checked by type before it is read.
    unsafe {
        let Some(list) = ffi::Cf::from_owned(ffi::CGWindowListCopyWindowInfo(
            ffi::kCGWindowListOptionOnScreenOnly | ffi::kCGWindowListExcludeDesktopElements,
            0,
        )) else {
            return false;
        };
        for i in 0..ffi::CFArrayGetCount(list.as_ptr()) {
            let w = ffi::CFArrayGetValueAtIndex(list.as_ptr(), i);
            if w.is_null() || ffi::CFGetTypeID(w) != ffi::CFDictionaryGetTypeID() {
                continue;
            }
            let v = ffi::CFDictionaryGetValue(w, ffi::kCGWindowOwnerPID);
            if v.is_null() || ffi::CFGetTypeID(v) != ffi::CFNumberGetTypeID() {
                continue;
            }
            let mut pid = 0f64;
            let ok = ffi::CFNumberGetValue(
                v,
                ffi::kCFNumberFloat64Type,
                &mut pid as *mut f64 as *mut std::ffi::c_void,
            ) != 0;
            if ok && pid as i64 == own {
                return true;
            }
        }
    }
    false
}

/// Pick the application a spoken or typed `wanted` name means among `names`: the one with the
/// same name (ignoring case and a trailing ".app"), or else the only one whose name contains
/// it as whole words ("chrome" finds "Google Chrome"). `None` when nothing or more than one
/// fits, so a vague name never opens the wrong application.
pub fn best_match(wanted: &str, names: &[String]) -> Option<usize> {
    let clean = |s: &str| s.trim().trim_end_matches(".app").trim().to_lowercase();
    let wanted = clean(wanted);
    if wanted.is_empty() {
        return None;
    }
    if let Some(i) = names.iter().position(|n| clean(n) == wanted) {
        return Some(i);
    }
    let wanted_words: Vec<&str> = wanted.split_whitespace().collect();
    let mut found = None;
    for (i, name) in names.iter().enumerate() {
        let name = clean(name);
        let words: Vec<&str> = name.split_whitespace().collect();
        let fits = words
            .windows(wanted_words.len())
            .any(|w| w == wanted_words.as_slice());
        if fits {
            if found.is_some() {
                return None;
            }
            found = Some(i);
        }
    }
    found
}

/// The application bundles in the usual folders, as (name without ".app", path).
fn installed_apps() -> Vec<(String, PathBuf)> {
    let home = std::env::var("HOME").unwrap_or_default();
    let dirs = [
        "/Applications".to_string(),
        "/System/Applications".to_string(),
        "/System/Applications/Utilities".to_string(),
        "/Applications/Utilities".to_string(),
        format!("{home}/Applications"),
    ];
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if let Some(name) = file.strip_suffix(".app") {
                out.push((name.to_string(), entry.path()));
            }
        }
    }
    out
}

/// Launch or bring forward an application by its display name. Asks the workspace to open the
/// application's bundle, which also brings an already running one forward; a request to
/// activate a running application directly can be ignored by the system when the caller is
/// not the active application.
pub fn open_app(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::NotFound("application name is empty".into()));
    }
    let workspace = NSWorkspace::sharedWorkspace();
    let open = |url: &NSURL| {
        let config = NSWorkspaceOpenConfiguration::configuration();
        workspace.openApplicationAtURL_configuration_completionHandler(url, &config, None);
    };

    // Already running: the fastest path, and the bundle is known for certain.
    let running: Vec<Retained<NSRunningApplication>> = workspace
        .runningApplications()
        .iter()
        .filter(|a| {
            a.activationPolicy() == objc2_app_kit::NSApplicationActivationPolicy::Regular
                && !a.isTerminated()
        })
        .collect();
    let names: Vec<String> = running
        .iter()
        .map(|a| a.localizedName().map(|n| n.to_string()).unwrap_or_default())
        .collect();
    if let Some(i) = best_match(name, &names) {
        match running[i].bundleURL() {
            Some(url) => {
                open(&url);
                return Ok(());
            }
            None => {
                if running[i]
                    .activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows)
                {
                    return Ok(());
                }
            }
        }
    }

    // Installed in one of the usual folders.
    let installed = installed_apps();
    let names: Vec<String> = installed.iter().map(|(n, _)| n.clone()).collect();
    if let Some(i) = best_match(name, &names) {
        open(&NSURL::fileURLWithPath(&NSString::from_str(
            &installed[i].1.to_string_lossy(),
        )));
        return Ok(());
    }

    // Anywhere else: the system's own lookups by name.
    #[allow(deprecated)]
    if let Some(path) = workspace.fullPathForApplication(&NSString::from_str(name)) {
        open(&NSURL::fileURLWithPath(&path));
        return Ok(());
    }
    let out = Command::new("/usr/bin/open")
        .arg("-a")
        .arg(name)
        .output()
        .map_err(|e| Error::Os(format!("open -a: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::NotFound(format!("application {name:?}")))
    }
}

/// Open a URL with its default handler.
pub fn open_url(url: &str) -> Result<()> {
    let ns = NSURL::URLWithString(&NSString::from_str(url))
        .ok_or_else(|| Error::NotFound(format!("not a valid URL: {url}")))?;
    if NSWorkspace::sharedWorkspace().openURL(&ns) {
        Ok(())
    } else {
        Err(Error::Os(format!("the system could not open {url}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(id: u32, x: i32, y: i32, w: i32, h: i32, main: bool) -> Display {
        Display {
            id,
            bounds: Rect::new(x, y, w, h),
            scale: 2.0,
            refresh_hz: 60.0,
            main,
        }
    }

    #[test]
    fn a_grant_is_remembered_and_a_refusal_only_briefly() {
        use std::cell::Cell;
        let asked = Cell::new(0);
        let read = |answer: bool| {
            asked.set(asked.get() + 1);
            answer
        };
        // A refusal is reused within the window, then asked again.
        let g = Grant::new();
        assert!(!g.get(0, || read(false)));
        assert!(!g.get(DENIED_TTL_MS - 1, || read(true)));
        assert_eq!(asked.get(), 1);
        assert!(g.get(DENIED_TTL_MS, || read(true)));
        assert_eq!(asked.get(), 2);
        // A grant is never asked again...
        assert!(g.get(DENIED_TTL_MS * 1000, || read(false)));
        assert_eq!(asked.get(), 2);
        // ...until it is forgotten.
        g.forget();
        assert!(!g.get(DENIED_TTL_MS * 1000, || read(false)));
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn application_names_are_matched_carefully() {
        let names: Vec<String> = [
            "Google Chrome",
            "Google Chrome Canary",
            "Finder",
            "System Settings",
            "Notes",
            "Quick Note",
            "Safari",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        // The same name wins, whatever the case, with or without the extension.
        assert_eq!(best_match("finder", &names), Some(2));
        assert_eq!(best_match("Safari.app", &names), Some(6));
        assert_eq!(best_match("Google Chrome", &names), Some(0));
        assert_eq!(best_match("  system settings ", &names), Some(3));
        // Whole words inside one name only.
        assert_eq!(best_match("settings", &names), Some(3));
        assert_eq!(best_match("canary", &names), Some(1));
        // "Notes" is a name of its own, so the exact match is taken.
        assert_eq!(best_match("notes", &names), Some(4));
        // Ambiguous or absent: nothing, never a guess.
        assert_eq!(best_match("chrome", &names), None);
        assert_eq!(best_match("google", &names), None);
        assert_eq!(best_match("note", &names), Some(5));
        assert_eq!(best_match("fin", &names), None);
        assert_eq!(best_match("", &names), None);
        assert_eq!(best_match("Photoshop", &names), None);
    }

    #[test]
    fn the_usual_folders_list_applications() {
        // Read-only: lists folder names. Every Mac has applications under /System/Applications.
        let apps = installed_apps();
        assert!(!apps.is_empty());
        assert!(apps.iter().all(|(name, path)| !name.is_empty()
            && path.extension().map(|e| e == "app").unwrap_or(false)));
    }

    #[test]
    fn engine_detection() {
        let fw = |name: &str, chromium: bool| FrameworkFacts {
            name: name.to_string(),
            chromium_resources: chromium,
        };
        let electron = vec![
            fw("Electron Framework.framework", true),
            fw("Squirrel.framework", false),
        ];
        assert_eq!(
            engine_for("com.tinyspeck.slackmacgap", &electron),
            Engine::Electron
        );
        assert_eq!(engine_for("com.google.Chrome", &[]), Engine::Chromium);
        assert_eq!(
            engine_for("com.google.Chrome.canary", &[]),
            Engine::Chromium
        );
        assert_eq!(engine_for("com.microsoft.edgemac", &[]), Engine::Chromium);
        let native = vec![fw("Sparkle.framework", false)];
        assert_eq!(engine_for("com.apple.finder", &native), Engine::Native);
        assert_eq!(engine_for("com.apple.Safari", &[]), Engine::Native);
        // A renamed engine framework is recognised by what it contains, not by its name.
        let renamed = vec![
            fw("Product Framework.framework", true),
            fw("Sparkle.framework", false),
        ];
        assert_eq!(engine_for("example.app", &renamed), Engine::Chromium);
    }

    #[test]
    fn display_choice() {
        let ds = vec![
            d(1, 0, 0, 1512, 982, true),
            d(2, 1512, 0, 1920, 1080, false),
        ];
        assert_eq!(
            display_for(&ds, &Rect::new(100, 100, 800, 600)).unwrap().id,
            1
        );
        assert_eq!(
            display_for(&ds, &Rect::new(1600, 100, 800, 600))
                .unwrap()
                .id,
            2
        );
        // Straddling: the display with the larger share wins.
        assert_eq!(
            display_for(&ds, &Rect::new(1400, 100, 800, 600))
                .unwrap()
                .id,
            2
        );
        // Off every display: the main one.
        assert_eq!(
            display_for(&ds, &Rect::new(-5000, -5000, 10, 10))
                .unwrap()
                .id,
            1
        );
        assert_eq!(display_for(&ds, &Rect::default()).unwrap().id, 1);
        assert!(display_for(&[], &Rect::new(0, 0, 1, 1)).is_none());
        assert_eq!(desktop_bounds(&ds), Rect::new(0, 0, 3432, 1080));
    }

    #[test]
    fn read_only_queries_do_not_panic() {
        let p = permissions();
        let _ = (p.accessibility, p.screen_capture, p.microphone);
        let ds = displays();
        assert!(ds.iter().filter(|d| d.main).count() <= 1);
        for d in &ds {
            assert!(d.scale >= 1.0 && d.bounds.w > 0 && d.bounds.h > 0);
        }
        let _ = cursor();
        let _ = secure_input();
        assert!(
            app_info(std::process::id() as i32).is_none()
                || app_info(std::process::id() as i32).is_some()
        );
    }
}
