// `WinPlatform`: the Windows implementation of the core's `Platform` contract.
// Invariants: every method can be called from any thread and none of them blocks for long
// (work on other threads is always awaited with a deadline); the process is made
// Per-Monitor-V2 DPI aware before anything reads a coordinate; UI Automation objects never
// leave the worker thread, except an element handed to a short-lived thread that performs one
// action on it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use opendive_core::platform::{ElementAction, Guard, Platform};
use opendive_core::types::{
    Display, ElementId, Input, Os, PermissionKind, Permissions, Point, ScreenChange, Shot,
    ShotOpts, Snapshot, SnapshotOpts, UserEvent,
};
use opendive_core::{Error, Result};
use parking_lot::Mutex;

use crate::shot::ShotStats;
use crate::sys::{self, Agile, ComScope, DpiScope, Worker};
use crate::uia::{self, SnapshotStats, UiaState};
use crate::{capture, hooks, inject, shell, shot};

/// Extra time a snapshot may take beyond its own deadline before the caller stops waiting:
/// one call into a slow application cannot be interrupted, only abandoned.
const SNAPSHOT_GRACE: Duration = Duration::from_millis(400);
/// How long to wait for the element lookup that precedes an action.
const LOOKUP_WAIT: Duration = Duration::from_millis(500);
/// How long to wait for an element action to return. A press that opens a modal dialog does
/// not return until the dialog closes; after this long it is taken to have worked.
const ACTION_WAIT: Duration = Duration::from_millis(700);
/// How long the secure-input check may wait for the focused element.
const FOCUS_WAIT: Duration = Duration::from_millis(120);
/// How long a screenshot may take.
const SHOT_WAIT: Duration = Duration::from_secs(4);
/// How long opening an application or a URL may take.
const OPEN_WAIT: Duration = Duration::from_secs(8);

/// The Windows backend. Create one per process and share it.
pub struct WinPlatform {
    uia: Worker<UiaState>,
    /// Started on the first screenshot.
    shots: Mutex<Option<Arc<Worker<shot::ShotState>>>>,
    /// The last answer of the focused-element password check, used when a new answer does not
    /// arrive in time.
    focus_is_password: AtomicBool,
    snapshot_stats: Mutex<SnapshotStats>,
    shot_stats: Mutex<ShotStats>,
}

impl WinPlatform {
    /// Make the process DPI aware and start the UI Automation thread.
    pub fn new() -> Result<Self> {
        sys::init_dpi();
        let uia = Worker::spawn("opendive-uia", UiaState::new)?;
        Ok(Self {
            uia,
            shots: Mutex::new(None),
            focus_is_password: AtomicBool::new(false),
            snapshot_stats: Mutex::new(SnapshotStats::default()),
            shot_stats: Mutex::new(ShotStats::default()),
        })
    }

    /// Counters of the most recent successful `snapshot()`, for benchmarks and the probe.
    pub fn last_snapshot_stats(&self) -> SnapshotStats {
        *self.snapshot_stats.lock()
    }

    /// Timings of the most recent successful `screenshot()`, for benchmarks and the probe.
    pub fn last_shot_stats(&self) -> ShotStats {
        *self.shot_stats.lock()
    }

    fn shot_worker(&self) -> Result<Arc<Worker<shot::ShotState>>> {
        let mut slot = self.shots.lock();
        if let Some(w) = slot.as_ref() {
            return Ok(w.clone());
        }
        let worker = Arc::new(Worker::spawn("opendive-shot", shot::ShotState::new)?);
        *slot = Some(worker.clone());
        Ok(worker)
    }
}

/// True when the foreground window belongs to a process that runs at a higher integrity level
/// than this one (an elevated application, a UAC prompt). Such a window can be neither read
/// nor driven; tell the user and wait for them.
pub fn elevated_foreground() -> bool {
    sys::elevated_foreground()
}

impl Platform for WinPlatform {
    fn os(&self) -> Os {
        Os::Windows
    }

    fn permissions(&self) -> Permissions {
        // Windows asks for no consent to read the screen or the accessibility tree; what stops
        // an unelevated process is the integrity level of the target (see
        // `elevated_foreground`). Only the microphone has a privacy switch.
        Permissions {
            accessibility: true,
            screen_capture: true,
            microphone: shell::microphone_allowed(),
        }
    }

    fn request_permission(&self, kind: PermissionKind) {
        if kind == PermissionKind::Microphone {
            // There is no prompt to show for a desktop application; open the settings page.
            let _ = run_shell(move || shell::open_url("ms-settings:privacy-microphone"));
        }
    }

    fn displays(&self) -> Vec<Display> {
        let _dpi = DpiScope::enter();
        shell::displays()
    }

    fn cursor(&self) -> Point {
        let _dpi = DpiScope::enter();
        sys::cursor_pos()
    }

    fn snapshot(&self, opts: &SnapshotOpts) -> Result<Snapshot> {
        let budget = Duration::from_millis(opts.deadline_ms.max(1) as u64);
        let deadline = Instant::now() + budget;
        let opts = opts.clone();
        let (snapshot, stats) = self.uia.call(
            "accessibility snapshot",
            budget + SNAPSHOT_GRACE,
            move |state| state.snapshot(&opts, deadline),
        )??;
        *self.snapshot_stats.lock() = stats;
        // The snapshot knows the focused element; keep the secure-input answer fresh for free.
        if let Some(focused) = snapshot.focused.and_then(|id| snapshot.get(id)) {
            self.focus_is_password.store(
                focused.flags.has(opendive_core::types::Flags::SECURE),
                Ordering::Relaxed,
            );
        }
        Ok(snapshot)
    }

    fn screenshot(&self, opts: &ShotOpts) -> Result<Shot> {
        let worker = self.shot_worker()?;
        let opts = opts.clone();
        let (shot, stats) =
            worker.call("screenshot", SHOT_WAIT, move |state| state.capture(&opts))??;
        *self.shot_stats.lock() = stats;
        Ok(shot)
    }

    fn watch_screen(&self, sink: Arc<dyn Fn(ScreenChange) + Send + Sync>) -> Result<Guard> {
        capture::watch(sink)
    }

    fn watch_user(&self, sink: Arc<dyn Fn(UserEvent) + Send + Sync>) -> Result<Guard> {
        hooks::watch(sink)
    }

    fn input(&self, input: &Input) -> Result<()> {
        let _dpi = DpiScope::enter();
        inject::input(input)
    }

    fn element_action(&self, id: ElementId, action: ElementAction) -> Result<()> {
        let element = self
            .uia
            .call("element lookup", LOOKUP_WAIT, move |state| {
                state.element(id).map(Agile)
            })?
            .ok_or_else(|| Error::NotFound(format!("element {id} is not in the last snapshot")))?;
        let (tx, rx) = mpsc::sync_channel::<Result<()>>(1);
        std::thread::Builder::new()
            .name("opendive-uia-action".to_string())
            .spawn(move || {
                let _com = ComScope::mta();
                let _dpi = DpiScope::enter();
                let element = element;
                let _ = tx.send(uia::perform(&element.0, action));
            })
            .map_err(|e| Error::Os(format!("could not start the action thread: {e}")))?;
        match rx.recv_timeout(ACTION_WAIT) {
            Ok(result) => result,
            // Still inside the application: the action was delivered and it opened something
            // modal. The thread ends by itself when the application returns.
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::Os(
                "the action thread ended without an answer".to_string(),
            )),
        }
    }

    fn secure_input(&self) -> bool {
        if sys::elevated_foreground() {
            return true;
        }
        match self.uia.call("focused element", FOCUS_WAIT, |state| {
            state.focused_is_password()
        }) {
            Ok(Some(is_password)) => {
                self.focus_is_password.store(is_password, Ordering::Relaxed);
                is_password
            }
            // Nothing has focus, or its process does not answer: nothing to protect.
            Ok(None) => {
                self.focus_is_password.store(false, Ordering::Relaxed);
                false
            }
            // The UI Automation thread is busy: go by what was last known.
            Err(_) => self.focus_is_password.load(Ordering::Relaxed),
        }
    }

    fn open_app(&self, name: &str) -> Result<()> {
        let name = name.to_string();
        run_shell(move || shell::open_app(&name))
    }

    fn open_url(&self, url: &str) -> Result<()> {
        let url = url.to_string();
        run_shell(move || shell::open_url(&url))
    }
}

/// Run a shell operation on a thread of its own in a single-threaded apartment, which is what
/// the shell's launch APIs expect, and wait for it with a deadline.
fn run_shell(f: impl FnOnce() -> Result<()> + Send + 'static) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel::<Result<()>>(1);
    std::thread::Builder::new()
        .name("opendive-shell".to_string())
        .spawn(move || {
            let _com = ComScope::sta();
            let _dpi = DpiScope::enter();
            let _ = tx.send(f());
        })
        .map_err(|e| Error::Os(format!("could not start the shell thread: {e}")))?;
    match rx.recv_timeout(OPEN_WAIT) {
        Ok(result) => result,
        Err(_) => Err(Error::Timeout("the shell did not answer".to_string())),
    }
}
