// The user's own input, seen through low-level mouse and keyboard hooks.
// Invariants: the hooks live on one dedicated thread that only runs a message loop; a hook
// procedure does nothing but read flags, hand the event to a queue and call the next hook, and
// it never blocks or panics; events that the OS flags as injected and that carry our tag are
// never reported; the events themselves are always passed on, never swallowed; a watchdog
// reinstalls the hooks, because Windows silently removes a hook that once answered too slowly.

use std::cell::{Cell, RefCell};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use opendive_core::clock;
use opendive_core::platform::Guard;
use opendive_core::types::{UserEvent, UserEventKind};
use opendive_core::{Error, Result};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer,
    SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT,
    WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_TIMER, WM_USER, WM_XBUTTONDOWN,
};

use crate::capture::Gate;
use crate::keys::VK_ESCAPE;
use crate::sys::{self, DpiScope};
use crate::tag;

/// How often the watchdog looks at the hooks.
const WATCHDOG_MS: u32 = 2000;
/// The hooks are reinstalled at least this often, whatever the watchdog saw.
const REINSTALL_EVERY_MS: u64 = 30_000;
/// The system saw input this much later than the hooks did: the hooks are gone.
const MISSED_INPUT_MS: u32 = 1000;
/// Mouse moves closer together than this are not forwarded one by one.
const MOVE_INTERVAL_MS: u64 = 4;
/// How long `watch` waits for the hook thread to report.
const START_WAIT: Duration = Duration::from_secs(3);

thread_local! {
    /// Where the hook procedures of this thread put what they see.
    static QUEUE: RefCell<Option<mpsc::Sender<UserEvent>>> = const { RefCell::new(None) };
    /// When the last mouse move was forwarded, `clock::now_ms()`.
    static LAST_MOVE_MS: Cell<u64> = const { Cell::new(0) };
    /// GetTickCount at the last event any hook of this thread saw, injected or not.
    static LAST_SEEN_TICK: Cell<u32> = const { Cell::new(0) };
}

struct UserWatch {
    thread_id: u32,
    gate: Arc<Gate>,
}

impl Drop for UserWatch {
    fn drop(&mut self) {
        // No sink call starts after this returns.
        self.gate.close();
        // SAFETY: posts a message to a thread id; a thread that is already gone is an error
        // that needs no handling. The hook thread unhooks and ends when it sees WM_QUIT.
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// Start reporting the user's input to `sink`.
pub(crate) fn watch(sink: Arc<dyn Fn(UserEvent) + Send + Sync>) -> Result<Guard> {
    let gate = Gate::new();
    let (event_tx, event_rx) = mpsc::channel::<UserEvent>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32>>(1);

    std::thread::Builder::new()
        .name("opendive-input-hooks".to_string())
        .spawn(move || hook_thread(event_tx, ready_tx))
        .map_err(|e| Error::Os(format!("could not start the hook thread: {e}")))?;
    let thread_id = match ready_rx.recv_timeout(START_WAIT) {
        Ok(Ok(id)) => id,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(Error::Timeout("the input hooks did not start".to_string())),
    };
    let watch = UserWatch {
        thread_id,
        gate: gate.clone(),
    };

    // The sink runs here, never on the hook thread, so a slow sink cannot cost us the hooks.
    std::thread::Builder::new()
        .name("opendive-input-dispatch".to_string())
        .spawn(move || {
            // Ends when the hook thread ends and drops its sender.
            for event in event_rx.iter() {
                gate.run(|| sink(event));
            }
        })
        .map_err(|e| Error::Os(format!("could not start the input dispatch thread: {e}")))?;
    Ok(Box::new(watch))
}

struct Hooks {
    mouse: HHOOK,
    keyboard: HHOOK,
}

fn install() -> Result<Hooks> {
    // SAFETY: installs global low-level hooks whose procedures are `extern "system"` functions
    // of this module; they are called on this thread while it pumps messages.
    unsafe {
        let module = GetModuleHandleW(None).map_err(|e| sys::os_err("module handle", e))?;
        let instance = HINSTANCE(module.0);
        let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(instance), 0)
            .map_err(|e| sys::os_err("install the mouse hook", e))?;
        let keyboard =
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(instance), 0) {
                Ok(h) => h,
                Err(e) => {
                    let _ = UnhookWindowsHookEx(mouse);
                    return Err(sys::os_err("install the keyboard hook", e));
                }
            };
        LAST_SEEN_TICK.with(|t| t.set(GetTickCount()));
        Ok(Hooks { mouse, keyboard })
    }
}

fn uninstall(hooks: Hooks) {
    // SAFETY: both handles came from SetWindowsHookExW on this thread. A hook the system
    // already removed reports an error, which is the case the watchdog exists for.
    unsafe {
        let _ = UnhookWindowsHookEx(hooks.mouse);
        let _ = UnhookWindowsHookEx(hooks.keyboard);
    }
}

fn hook_thread(event_tx: mpsc::Sender<UserEvent>, ready_tx: mpsc::SyncSender<Result<u32>>) {
    let _dpi = DpiScope::enter();
    // SAFETY: plain thread and message-queue calls on the current thread; `msg` outlives them.
    unsafe {
        // Input for the whole system waits on this thread, so it must not wait for others.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        // Create the message queue before anyone can post to this thread.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);

        QUEUE.with(|q| *q.borrow_mut() = Some(event_tx));
        let mut hooks = match install() {
            Ok(h) => h,
            Err(e) => {
                QUEUE.with(|q| *q.borrow_mut() = None);
                let _ = ready_tx.send(Err(e));
                return;
            }
        };
        let _ = ready_tx.send(Ok(GetCurrentThreadId()));

        let timer = SetTimer(None, 0, WATCHDOG_MS, None);
        let mut installed_ms = clock::now_ms();
        loop {
            let got = GetMessageW(&mut msg, None, 0, 0);
            if got.0 <= 0 {
                // WM_QUIT (0) or an error (-1): either way this thread is done.
                break;
            }
            if msg.message == WM_TIMER && hooks_need_reinstall(installed_ms) {
                // Install the new pair before removing the old one. No event can arrive in
                // between, because hook procedures only run while this thread waits in
                // GetMessageW.
                if let Ok(fresh) = install() {
                    uninstall(std::mem::replace(&mut hooks, fresh));
                    installed_ms = clock::now_ms();
                }
            }
        }
        if timer != 0 {
            let _ = KillTimer(None, timer);
        }
        uninstall(hooks);
        // Dropping the sender ends the dispatch thread.
        QUEUE.with(|q| *q.borrow_mut() = None);
    }
}

/// True when the hooks look dead (the system registered input they did not see) or are simply
/// due for their periodic renewal.
fn hooks_need_reinstall(installed_ms: u64) -> bool {
    if clock::now_ms().saturating_sub(installed_ms) >= REINSTALL_EVERY_MS {
        return true;
    }
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` outlives the call and carries its own size.
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return false;
    }
    let seen = LAST_SEEN_TICK.with(|t| t.get());
    // Tick counts wrap; the signed difference is right as long as the two are close.
    let behind = info.dwTime.wrapping_sub(seen) as i32;
    behind > MISSED_INPUT_MS as i32
}

/// Record that a hook was called, and forward the event if it is the user's.
fn forward(kind: Option<UserEventKind>, injected: bool, extra_info: usize) {
    // SAFETY: reads the tick count.
    let tick = unsafe { GetTickCount() };
    let _ = LAST_SEEN_TICK.try_with(|t| t.set(tick));
    let Some(kind) = kind else {
        return;
    };
    if !tag::from_user(injected, extra_info) {
        return;
    }
    let now = clock::now_ms();
    if kind == UserEventKind::MouseMove {
        let recent = LAST_MOVE_MS
            .try_with(|t| {
                let recent = now.saturating_sub(t.get()) < MOVE_INTERVAL_MS;
                if !recent {
                    t.set(now);
                }
                recent
            })
            .unwrap_or(false);
        if recent {
            return;
        }
    }
    let _ = QUEUE.try_with(|q| {
        if let Ok(q) = q.try_borrow() {
            if let Some(tx) = q.as_ref() {
                let _ = tx.send(UserEvent { kind, ts_ms: now });
            }
        }
    });
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        // SAFETY: for HC_ACTION the system passes a pointer to an MSLLHOOKSTRUCT that is valid
        // for the duration of this call.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let kind = match wparam.0 as u32 {
            WM_MOUSEMOVE => Some(UserEventKind::MouseMove),
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                Some(UserEventKind::MouseDown)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => Some(UserEventKind::Scroll),
            _ => None,
        };
        forward(kind, info.flags & LLMHF_INJECTED != 0, info.dwExtraInfo);
    }
    // SAFETY: passes the unmodified event on; the first argument is ignored by the system.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        // SAFETY: for HC_ACTION the system passes a pointer to a KBDLLHOOKSTRUCT that is valid
        // for the duration of this call.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let kind = match wparam.0 as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => Some(UserEventKind::KeyDown {
                escape: info.vkCode == VK_ESCAPE as u32,
            }),
            _ => None,
        };
        forward(kind, info.flags.contains(LLKHF_INJECTED), info.dwExtraInfo);
    }
    // SAFETY: passes the unmodified event on; the first argument is ignored by the system.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
