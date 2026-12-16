// The macOS backend of OpenDive: `MacPlatform` implements the core's `Platform` contract with
// the Accessibility API (snapshots, element actions), Quartz events (input and the user-input
// watch) and ScreenCaptureKit (the screen-change watch and screenshots).
// Invariants: the whole crate is empty on other operating systems; every method is callable
// from any thread; no method shows a permission prompt except `request_permission`; a missing
// permission is reported as `Error::Permission`, never worked around; OS failures are returned
// as errors, never panics. Requires macOS 14 or later (SCScreenshotManager).

#![cfg(target_os = "macos")]

mod ax;
mod capture;
mod ffi;
pub mod idmap;
mod input;
pub mod keys;
pub mod order;
pub mod roles;
mod sys;
mod tap;

use std::sync::{Arc, Mutex, MutexGuard};

use opendive_core::platform::{ElementAction, Guard, Platform};
use opendive_core::types::{
    Display, ElementId, Input, Os, PermissionKind, Permissions, Point, ScreenChange, Shot,
    ShotOpts, Snapshot, SnapshotOpts, UserEvent,
};
use opendive_core::Result;

#[doc(hidden)]
pub use ax::bench_attributes;
pub use ax::SnapshotStats;
pub use capture::{ShotStats, WatchStats};
pub use input::INPUT_TAG;

/// The macOS implementation of the core's `Platform`.
pub struct MacPlatform {
    ax: Mutex<ax::AxState>,
    injector: input::Injector,
    capture: capture::Capture,
}

impl MacPlatform {
    /// Create the backend. Returns at once and requests no permission. The first use of the
    /// Accessibility client (in a process, and again for each application), of the display
    /// list, of the window list and of the permission check costs tens of milliseconds; a
    /// short-lived background thread pays that now, read-only, so the first calls do not.
    pub fn new() -> Result<Self> {
        let this = Self {
            ax: Mutex::new(ax::AxState::new()),
            injector: input::Injector::new(),
            capture: capture::Capture::new(),
        };
        // Failing to start the thread only means the first snapshot pays the cost itself.
        let _ = std::thread::Builder::new()
            .name("opendive-mac-warm-up".into())
            .spawn(|| {
                let _ = sys::displays();
                let _ = sys::front_window_owner();
                ax::warm_up();
                let _ = sys::permissions();
            });
        Ok(this)
    }

    fn ax(&self) -> MutexGuard<'_, ax::AxState> {
        self.ax.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Snapshot the focused (or main, or first) window of the process `pid` without bringing
    /// it forward. For measurements and tools; the engine uses `Platform::snapshot`.
    pub fn snapshot_pid(&self, pid: i32, opts: &SnapshotOpts) -> Result<Snapshot> {
        self.ax().snapshot_pid(pid, opts)
    }

    /// Process id of the application that owns the frontmost ordinary window that is not this
    /// process's. This is what a snapshot falls back to when the system will not name the
    /// focused application, or names this process.
    pub fn front_window_owner(&self) -> Option<i32> {
        sys::front_window_owner()
    }

    /// Process ids and names of the running applications that show in the Dock.
    pub fn running_apps(&self) -> Vec<(i32, String)> {
        sys::running_apps()
    }

    /// How the most recent snapshot spent its effort (elements visited, accessibility calls).
    pub fn last_snapshot_stats(&self) -> SnapshotStats {
        self.ax().last_stats()
    }

    /// Timings of the most recent screenshot.
    pub fn last_shot_stats(&self) -> ShotStats {
        self.capture.last_shot_stats()
    }

    /// Counters of the most recently started screen watch.
    pub fn watch_stats(&self) -> Option<Arc<WatchStats>> {
        self.capture.watch_stats()
    }
}

impl Platform for MacPlatform {
    fn os(&self) -> Os {
        Os::MacOs
    }

    fn permissions(&self) -> Permissions {
        sys::permissions()
    }

    fn request_permission(&self, kind: PermissionKind) {
        sys::request_permission(kind)
    }

    fn displays(&self) -> Vec<Display> {
        sys::displays()
    }

    fn cursor(&self) -> Point {
        sys::cursor()
    }

    fn snapshot(&self, opts: &SnapshotOpts) -> Result<Snapshot> {
        self.ax().snapshot(opts)
    }

    fn screenshot(&self, opts: &ShotOpts) -> Result<Shot> {
        let front_window = if opts.region.is_none() {
            self.ax().front_window_rect()
        } else {
            None
        };
        self.capture.screenshot(opts, front_window)
    }

    fn watch_screen(&self, sink: Arc<dyn Fn(ScreenChange) + Send + Sync>) -> Result<Guard> {
        self.capture.watch_screen(sink)
    }

    fn watch_user(&self, sink: Arc<dyn Fn(UserEvent) + Send + Sync>) -> Result<Guard> {
        tap::watch_user(sink)
    }

    fn input(&self, input: &Input) -> Result<()> {
        self.injector.input(input)
    }

    fn element_action(&self, id: ElementId, action: ElementAction) -> Result<()> {
        self.ax().element_action(id, action)
    }

    fn secure_input(&self) -> bool {
        sys::secure_input()
    }

    fn open_app(&self, name: &str) -> Result<()> {
        sys::open_app(name)
    }

    fn open_url(&self, url: &str) -> Result<()> {
        sys::open_url(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_platform_is_shareable_and_reports_its_os() {
        fn assert_platform<T: Platform>() {}
        assert_platform::<MacPlatform>();
        let p = MacPlatform::new().unwrap();
        assert_eq!(p.os(), Os::MacOs);
        let boxed: Arc<dyn Platform> = Arc::new(p);
        let _ = boxed.permissions();
        let _ = boxed.cursor();
        let _ = boxed.secure_input();
    }

    #[test]
    fn unknown_element_action_is_not_found() {
        let p = MacPlatform::new().unwrap();
        assert!(matches!(
            p.element_action(999_999, ElementAction::Press),
            Err(opendive_core::Error::NotFound(_))
        ));
    }
}
