//! opendive-overlay: OpenDive's native on-screen overlay.
//!
//! While a session is live the user can always see that the agent is in control (a soft glow
//! around the screen edge whose colour and motion follow the phase), where the agent's own cursor
//! is, what it is saying (a caption line), what it points at (annotations), and can stop it (a
//! small control pill with a Stop button, which grows into a review card with Approve and Cancel
//! when the agent needs an OK).
//!
//! Everything is drawn in transparent, borderless, always-on-top, click-through, non-activating
//! windows that are excluded from screen capture, so the model never sees its own overlay. The
//! pill is its own small window and is the only part that takes clicks; it never takes focus.
//!
//! - macOS: one `NSPanel` per display at the screen-saver level, on every Space, drawn with Core
//!   Animation layers; the glide, the glow, the ripple and the countdown run on the compositor.
//! - Windows: layered windows on the overlay's own UI thread, drawn by a pure-Rust rasteriser.
//!   To keep frames cheap each monitor has four thin glow strips and one ink window that only
//!   covers the annotated area, and the cursor is a small sprite window that is moved, not
//!   redrawn. The Windows presenter is type-checked from macOS and has not run on Windows yet.
//!
//! The state and all animation timing live in [`scene::Scene`], which has no OS dependencies and
//! takes the time as an argument, so it is tested without a screen. The system's "reduce motion"
//! setting is followed: the glow stops pulsing and the pill's mark stops moving.
//!
//! # Use
//!
//! ```no_run
//! use std::sync::Arc;
//! use opendive_core::overlay::{Overlay, OverlayCmd, Phase};
//! use opendive_overlay::{NativeOverlay, OverlayEvent};
//!
//! opendive_overlay::run_app(|| {
//!     let overlay = NativeOverlay::new(Arc::new(|ev: OverlayEvent| println!("{ev:?}"))).unwrap();
//!     overlay.send(OverlayCmd::Phase(Phase::Thinking));
//!     // ... the session ...
//!     overlay.send(OverlayCmd::Hide);
//!     opendive_overlay::quit();
//! });
//! ```
//!
//! # Threads
//!
//! [`NativeOverlay::send`] can be called from any thread and never blocks: it queues the command
//! and wakes the overlay's UI thread. Events are delivered on a dedicated thread
//! (`opendive-overlay-events`), so a slow callback never stalls drawing.
//!
//! - macOS: AppKit only works on the main thread. [`run_app`] turns the calling (main) thread
//!   into the AppKit loop of an accessory app (no Dock icon) and runs your code on a worker
//!   thread; [`quit`] ends it.
//! - Windows: the overlay has its own UI thread. [`run_app`] only parks the main thread until
//!   [`quit`].
//!
//! # Inside another framework (Tauri, winit, a Cocoa app)
//!
//! Do not call [`run_app`] or [`quit`]; the host already owns the main-thread loop. Create the
//! overlay with [`NativeOverlay::new`] from any thread once the host's loop is running (in Tauri,
//! from the `setup` hook or later) and use it as usual. On macOS every command is dispatched to
//! the main queue, which the host's `NSApplication` loop drains, so the only requirement is that
//! such a loop is running on the main thread. The overlay never changes the host's activation
//! policy. On Windows nothing is required at all. Drop the last `Arc<NativeOverlay>` (or send
//! `OverlayCmd::Hide`) to take the windows down.

pub mod layout;
pub mod raster;
pub mod scene;
pub mod theme;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as sys;

#[cfg(target_os = "windows")]
mod win;
#[cfg(target_os = "windows")]
use win as sys;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod other;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use other as sys;

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::sync::Arc;

use opendive_core::overlay::{Overlay, OverlayCmd};
use opendive_core::{Error, Result};
use parking_lot::Mutex;

pub use scene::OverlayEvent;

/// The callback that receives the user's presses.
pub type EventSink = Arc<dyn Fn(OverlayEvent) + Send + Sync>;

/// What travels from `send` to the UI thread.
// A system with no overlay queues these and never reads them.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(crate) enum Msg {
    Cmd(OverlayCmd),
    /// The overlay was dropped: close its windows.
    Shutdown,
}

/// State shared between the callers of `send` and the UI thread.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(crate) struct Shared {
    /// Tells this overlay's windows apart from another instance's on the main thread.
    #[cfg(target_os = "macos")]
    pub(crate) id: u64,
    inbox: Mutex<VecDeque<Msg>>,
    /// True while a wake-up of the UI thread is already on its way.
    pub(crate) wake_pending: AtomicBool,
    events: Mutex<mpsc::Sender<OverlayEvent>>,
    /// The UI thread's controller window.
    #[cfg(target_os = "windows")]
    pub(crate) sys: sys::Handle,
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
impl Shared {
    /// Take everything queued so far.
    pub(crate) fn take(&self) -> Vec<Msg> {
        self.inbox.lock().drain(..).collect()
    }

    /// Hand an event to the delivery thread.
    pub(crate) fn emit(&self, ev: OverlayEvent) {
        // The receiver only goes away with the overlay itself; nothing to do then.
        let _ = self.events.lock().send(ev);
    }
}

/// The native overlay. Cheap to share; `send` is callable from any thread.
pub struct NativeOverlay {
    shared: Arc<Shared>,
}

impl NativeOverlay {
    /// Create the overlay. Nothing is visible until the first `OverlayCmd::Phase`.
    ///
    /// `on_event` is called on the overlay's event thread for Stop, Approve and Cancel, and with
    /// `ReviewApproved` when a review countdown reaches zero.
    ///
    /// macOS: the windows are created on the main thread, which must be running an AppKit loop
    /// ([`run_app`] or a host framework's). Windows: starts the overlay's UI thread and fails if
    /// its windows cannot be created.
    pub fn new(on_event: EventSink) -> Result<Arc<NativeOverlay>> {
        let (tx, rx) = mpsc::channel::<OverlayEvent>();
        std::thread::Builder::new()
            .name("opendive-overlay-events".into())
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    on_event(ev);
                }
            })
            .map_err(|e| Error::Os(format!("overlay event thread: {e}")))?;
        let shared = Arc::new(Shared {
            #[cfg(target_os = "macos")]
            id: {
                static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            inbox: Mutex::new(VecDeque::new()),
            wake_pending: AtomicBool::new(false),
            events: Mutex::new(tx),
            #[cfg(target_os = "windows")]
            sys: sys::Handle::default(),
        });
        sys::start(&shared)?;
        Ok(Arc::new(NativeOverlay { shared }))
    }

    fn post(&self, msg: Msg) {
        self.shared.inbox.lock().push_back(msg);
        sys::wake(&self.shared);
    }
}

impl Overlay for NativeOverlay {
    fn send(&self, cmd: OverlayCmd) {
        self.post(Msg::Cmd(cmd));
    }
}

impl Drop for NativeOverlay {
    fn drop(&mut self) {
        self.post(Msg::Shutdown);
    }
}

/// Run the platform's UI loop on the calling thread, which must be the process's main thread,
/// as an accessory app with no Dock icon, and run `f` on a worker thread. Never returns: the
/// process exits when [`quit`] is called.
///
/// Not for use inside another framework that owns the main loop; see the crate documentation.
pub fn run_app<F: FnOnce() + Send + 'static>(f: F) -> ! {
    sys::run_app(f)
}

/// End the loop started by [`run_app`]: closes the overlay's windows and exits the process with
/// status 0. Callable from any thread.
pub fn quit() {
    sys::quit()
}

/// Checks the macOS presenter without showing anything: builds its panels and layers, draws them
/// into memory and verifies geometry, panel properties and the pill's presses. Must be called on
/// the main thread. Used by `tests/mac_selfcheck.rs`.
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub fn mac_selfcheck() -> std::result::Result<Vec<String>, String> {
    mac::selfcheck()
}
