// The user-input watch: a listen-only Quartz event tap on its own thread and run loop.
// Invariants: the tap never changes or delays an event (listen-only); events carrying
// `INPUT_TAG` are our own and are skipped; only the kind of an event is reported, never which
// key or where; the tap is re-enabled when the system switches it off; creating the watch never
// shows a permission prompt (access is checked first).

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use opendive_core::clock;
use opendive_core::platform::Guard;
use opendive_core::types::{PermissionKind, UserEvent, UserEventKind};
use opendive_core::{Error, Result};

use crate::ffi::{self, Cf};
use crate::input::INPUT_TAG;
use crate::keys::VK_ESCAPE;

type Sink = Arc<dyn Fn(UserEvent) + Send + Sync>;

/// What the tap callback needs. Lives on the heap for as long as the tap exists.
struct TapContext {
    sink: Sink,
    /// The tap's mach port, for re-enabling it from the callback.
    tap: AtomicPtr<c_void>,
}

/// Event types the watch listens to.
const EVENT_MASK: u64 = (1 << ffi::kCGEventLeftMouseDown)
    | (1 << ffi::kCGEventRightMouseDown)
    | (1 << ffi::kCGEventOtherMouseDown)
    | (1 << ffi::kCGEventMouseMoved)
    | (1 << ffi::kCGEventLeftMouseDragged)
    | (1 << ffi::kCGEventRightMouseDragged)
    | (1 << ffi::kCGEventOtherMouseDragged)
    | (1 << ffi::kCGEventScrollWheel)
    | (1 << ffi::kCGEventKeyDown);

/// Classify a Quartz event type. `None` for types the watch does not report.
pub fn classify(etype: u32, keycode: i64) -> Option<UserEventKind> {
    Some(match etype {
        ffi::kCGEventMouseMoved
        | ffi::kCGEventLeftMouseDragged
        | ffi::kCGEventRightMouseDragged
        | ffi::kCGEventOtherMouseDragged => UserEventKind::MouseMove,
        ffi::kCGEventLeftMouseDown | ffi::kCGEventRightMouseDown | ffi::kCGEventOtherMouseDown => {
            UserEventKind::MouseDown
        }
        ffi::kCGEventScrollWheel => UserEventKind::Scroll,
        ffi::kCGEventKeyDown => UserEventKind::KeyDown {
            escape: keycode == VK_ESCAPE as i64,
        },
        _ => return None,
    })
}

unsafe extern "C" fn tap_callback(
    _proxy: ffi::CGEventTapProxy,
    etype: u32,
    event: ffi::CGEventRef,
    user: *mut c_void,
) -> ffi::CGEventRef {
    if user.is_null() {
        return event;
    }
    // SAFETY: `user` is the `TapContext` leaked by `watch_user`; it outlives the tap because
    // the guard stops the run loop and joins this thread before freeing it.
    let ctx = unsafe { &*(user as *const TapContext) };
    if etype == ffi::kCGEventTapDisabledByTimeout || etype == ffi::kCGEventTapDisabledByUserInput {
        let tap = ctx.tap.load(Ordering::Acquire);
        if !tap.is_null() {
            // SAFETY: `tap` is the live mach port of this tap.
            unsafe { ffi::CGEventTapEnable(tap, true) };
        }
        return event;
    }
    if event.is_null() {
        return event;
    }
    // SAFETY: `event` is a live CGEvent for the duration of the callback.
    let (tag, keycode) = unsafe {
        (
            ffi::CGEventGetIntegerValueField(event, ffi::kCGEventSourceUserData),
            ffi::CGEventGetIntegerValueField(event, ffi::kCGKeyboardEventKeycode),
        )
    };
    if tag == INPUT_TAG {
        return event;
    }
    if let Some(kind) = classify(etype, keycode) {
        let ev = UserEvent {
            kind,
            ts_ms: clock::now_ms(),
        };
        // A panic must not cross the C boundary.
        let _ = catch_unwind(AssertUnwindSafe(|| (ctx.sink)(ev)));
    }
    event
}

/// Raw pointers handed to the tap thread.
struct TapParts {
    tap: Cf,
}

/// Stops the watch when dropped.
struct TapGuard {
    run_loop: Cf,
    tap: Cf,
    thread: Option<JoinHandle<()>>,
    ctx: *mut TapContext,
}

// SAFETY: the run loop and mach port are thread-safe CF objects; `ctx` is only freed in `drop`
// after the tap thread has exited.
unsafe impl Send for TapGuard {}
unsafe impl Sync for TapGuard {}

impl Drop for TapGuard {
    fn drop(&mut self) {
        // SAFETY: the tap and run loop are live; stopping a run loop from another thread is
        // supported, and a stop that arrives before the loop starts makes it return at once.
        unsafe {
            ffi::CGEventTapEnable(self.tap.as_ptr(), false);
            ffi::CFRunLoopStop(self.run_loop.as_ptr());
            ffi::CFRunLoopWakeUp(self.run_loop.as_ptr());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // SAFETY: the thread has exited, so no callback can run; the port is invalidated before
        // the context it points at is freed.
        unsafe {
            ffi::CFMachPortInvalidate(self.tap.as_ptr());
            drop(Box::from_raw(self.ctx));
        }
    }
}

/// True when this process may listen to input events. Never prompts.
pub fn can_listen() -> bool {
    // SAFETY: plain C queries.
    unsafe { ffi::CGPreflightListenEventAccess() || ffi::AXIsProcessTrusted() != 0 }
}

/// Start reporting real user input to `sink`, from a dedicated thread.
pub fn watch_user(sink: Sink) -> Result<Guard> {
    if !can_listen() {
        return Err(Error::Permission(PermissionKind::Accessibility));
    }
    let ctx = Box::into_raw(Box::new(TapContext {
        sink,
        tap: AtomicPtr::new(std::ptr::null_mut()),
    }));
    // SAFETY: the callback and context stay valid for the life of the tap (see `TapGuard`).
    let port = unsafe {
        ffi::CGEventTapCreate(
            ffi::kCGSessionEventTap,
            ffi::kCGHeadInsertEventTap,
            ffi::kCGEventTapOptionListenOnly,
            EVENT_MASK,
            tap_callback,
            ctx as *mut c_void,
        )
    };
    let Some(tap) = Cf::from_owned(port) else {
        // SAFETY: no tap was created, so nothing else refers to the context.
        unsafe { drop(Box::from_raw(ctx)) };
        return Err(Error::Permission(PermissionKind::Accessibility));
    };
    // SAFETY: `ctx` is live; the callback has not run yet because the tap has no run loop.
    unsafe {
        (*ctx)
            .tap
            .store(tap.as_ptr() as *mut c_void, Ordering::Release)
    };

    let (tx, rx) = mpsc::channel::<Option<Cf>>();
    let parts = TapParts { tap: tap.clone() };
    let spawned = std::thread::Builder::new()
        .name("opendive-user-watch".into())
        .spawn(move || {
            let parts = parts;
            // SAFETY: the mach port is live; the source is added to this thread's run loop, which
            // then runs until the guard stops it.
            unsafe {
                let source = Cf::from_owned(ffi::CFMachPortCreateRunLoopSource(
                    std::ptr::null(),
                    parts.tap.as_ptr(),
                    0,
                ));
                let run_loop = Cf::from_borrowed(ffi::CFRunLoopGetCurrent());
                match (source, run_loop) {
                    (Some(source), Some(run_loop)) => {
                        ffi::CFRunLoopAddSource(
                            run_loop.as_ptr(),
                            source.as_ptr(),
                            ffi::kCFRunLoopCommonModes,
                        );
                        ffi::CGEventTapEnable(parts.tap.as_ptr(), true);
                        let _ = tx.send(Some(run_loop));
                        ffi::CFRunLoopRun();
                    }
                    _ => {
                        let _ = tx.send(None);
                    }
                }
            }
        });
    let thread = match spawned {
        Ok(t) => t,
        Err(e) => {
            // SAFETY: the thread never started; invalidate the port, then free the context.
            unsafe {
                ffi::CFMachPortInvalidate(tap.as_ptr());
                drop(Box::from_raw(ctx));
            }
            return Err(Error::Os(format!(
                "could not start the input watch thread: {e}"
            )));
        }
    };
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Some(run_loop)) => Ok(Box::new(TapGuard {
            run_loop,
            tap,
            thread: Some(thread),
            ctx,
        })),
        _ => {
            let _ = thread.join();
            // SAFETY: the thread has exited without running the loop.
            unsafe {
                ffi::CFMachPortInvalidate(tap.as_ptr());
                drop(Box::from_raw(ctx));
            }
            Err(Error::Os("could not start the input watch run loop".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        assert_eq!(
            classify(ffi::kCGEventMouseMoved, 0),
            Some(UserEventKind::MouseMove)
        );
        assert_eq!(
            classify(ffi::kCGEventLeftMouseDragged, 0),
            Some(UserEventKind::MouseMove)
        );
        assert_eq!(
            classify(ffi::kCGEventLeftMouseDown, 0),
            Some(UserEventKind::MouseDown)
        );
        assert_eq!(
            classify(ffi::kCGEventRightMouseDown, 0),
            Some(UserEventKind::MouseDown)
        );
        assert_eq!(
            classify(ffi::kCGEventOtherMouseDown, 0),
            Some(UserEventKind::MouseDown)
        );
        assert_eq!(
            classify(ffi::kCGEventScrollWheel, 0),
            Some(UserEventKind::Scroll)
        );
        assert_eq!(
            classify(ffi::kCGEventKeyDown, 0),
            Some(UserEventKind::KeyDown { escape: false })
        );
        assert_eq!(
            classify(ffi::kCGEventKeyDown, 0x35),
            Some(UserEventKind::KeyDown { escape: true })
        );
        assert_eq!(classify(ffi::kCGEventKeyUp, 0x35), None);
        assert_eq!(classify(ffi::kCGEventLeftMouseUp, 0), None);
        assert_eq!(classify(ffi::kCGEventFlagsChanged, 0), None);
    }

    #[test]
    fn the_mask_covers_exactly_the_reported_types() {
        for t in 0u32..32 {
            let listened = EVENT_MASK & (1 << t) != 0;
            assert_eq!(listened, classify(t, 0).is_some(), "event type {t}");
        }
    }

    #[test]
    fn a_tagged_event_is_skipped_and_an_untagged_one_reported() {
        use std::sync::atomic::AtomicUsize;
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let ctx = TapContext {
            sink: Arc::new(move |_| {
                c.fetch_add(1, Ordering::SeqCst);
            }),
            tap: AtomicPtr::new(std::ptr::null_mut()),
        };
        let user = &ctx as *const TapContext as *mut c_void;
        // The callback is called directly with events that are never posted.
        unsafe {
            let ev = Cf::from_owned(ffi::CGEventCreateKeyboardEvent(
                std::ptr::null(),
                0x35,
                true,
            ))
            .unwrap();
            tap_callback(std::ptr::null(), ffi::kCGEventKeyDown, ev.as_ptr(), user);
            assert_eq!(count.load(Ordering::SeqCst), 1);
            ffi::CGEventSetIntegerValueField(ev.as_ptr(), ffi::kCGEventSourceUserData, INPUT_TAG);
            tap_callback(std::ptr::null(), ffi::kCGEventKeyDown, ev.as_ptr(), user);
            assert_eq!(count.load(Ordering::SeqCst), 1);
            // The "tap disabled" notices carry no event and must not crash or report.
            tap_callback(
                std::ptr::null(),
                ffi::kCGEventTapDisabledByTimeout,
                std::ptr::null(),
                user,
            );
            assert_eq!(count.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn a_panicking_sink_does_not_unwind_into_the_system() {
        let ctx = TapContext {
            sink: Arc::new(|_| panic!("sink failed")),
            tap: AtomicPtr::new(std::ptr::null_mut()),
        };
        let user = &ctx as *const TapContext as *mut c_void;
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        unsafe {
            let ev =
                Cf::from_owned(ffi::CGEventCreateKeyboardEvent(std::ptr::null(), 0, true)).unwrap();
            tap_callback(std::ptr::null(), ffi::kCGEventKeyDown, ev.as_ptr(), user);
        }
        std::panic::set_hook(hook);
    }
}
