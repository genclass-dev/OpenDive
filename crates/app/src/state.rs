// What the whole app shares: the settings, the screen backend, the overlay, and the session
// that is running, if any.
// Invariants: no lock is held across an await; the settings in memory never hold an API key
// (keys are looked up from the environment or the key file at the moment they are needed);
// `generation` rises by one for every task started, so late events of an older session can be
// told apart.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use opendive_core::engine::Engine;
use opendive_core::overlay::{NullOverlay, Overlay, Phase};
use opendive_core::platform::Platform;
use opendive_model::Service;
use opendive_runtime::config::{config_dir, config_path};
use opendive_runtime::{keys, Config, Runtime};
use parking_lot::Mutex;
use serde::Serialize;

use crate::os::FrontApp;
use crate::update;
use crate::voice::Speaker;

pub type Shared = Arc<AppState>;

/// The runtime tasks are started on, rebuilt when the settings change.
#[derive(Default)]
pub struct SessionSlot {
    pub runtime: Option<Runtime>,
    /// The settings changed since `runtime` was built.
    pub dirty: bool,
}

pub struct AppState {
    /// The developer switch OPENDIVE_FAKE=1: a fake desktop, a scripted model, no network.
    pub fake: bool,
    /// The real screen, or why it cannot be used.
    pub platform: Result<Arc<dyn Platform>, String>,
    /// The native overlay, or one that draws nothing when it could not be created.
    pub overlay: Arc<dyn Overlay>,
    pub overlay_native: bool,
    /// The engine the overlay's Stop, Approve and Cancel act on.
    pub engine: Arc<Mutex<Option<Engine>>>,
    pub cfg: Mutex<Config>,
    /// No settings file existed at start.
    pub first_run: AtomicBool,
    /// Stands in for the login item while the developer switch is on.
    pub fake_autostart: AtomicBool,
    pub session: Mutex<SessionSlot>,
    pub running: AtomicBool,
    pub generation: AtomicU64,
    pub phase: Mutex<Phase>,
    pub speaker: Speaker,
    /// Push-to-talk: the request being spoken, if any.
    pub talk: crate::talk::Talk,
    pub update: update::Slot,
    /// The app that had the keyboard before the bar took it.
    pub front: Mutex<Option<FrontApp>>,
    /// Why the shortcut could not be registered, or empty.
    pub hotkey_error: Mutex<String>,
    /// The last tasks, newest first.
    pub history: Mutex<Vec<String>>,
    pub http: reqwest::Client,
}

/// How many tasks arrow-up can bring back.
pub const HISTORY_LEN: usize = 10;

impl AppState {
    pub fn new(
        fake: bool,
        platform: Result<Arc<dyn Platform>, String>,
        overlay: Option<Arc<dyn Overlay>>,
        engine: Arc<Mutex<Option<Engine>>>,
    ) -> Self {
        let first_run = !config_path().exists();
        let mut cfg = Config::load();
        // A key picked up from the environment stays in the environment.
        cfg.provider.api_key.clear();
        let overlay_native = overlay.is_some();
        Self {
            fake,
            platform,
            overlay: overlay.unwrap_or_else(|| Arc::new(NullOverlay)),
            overlay_native,
            engine,
            cfg: Mutex::new(cfg),
            first_run: AtomicBool::new(first_run),
            fake_autostart: AtomicBool::new(false),
            session: Mutex::new(SessionSlot::default()),
            running: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            phase: Mutex::new(Phase::Idle),
            speaker: Speaker::default(),
            talk: crate::talk::Talk::default(),
            update: update::Slot::default(),
            front: Mutex::new(None),
            hotkey_error: Mutex::new(String::new()),
            history: Mutex::new(load_history()),
            http: reqwest::Client::builder().build().unwrap_or_default(),
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Whether sessions draw the native overlay (pill, pointer, glow).
    pub fn overlay_on(&self) -> bool {
        self.overlay_native && self.cfg.lock().overlay
    }

    /// The overlay a new runtime gets.
    pub fn session_overlay(&self) -> Arc<dyn Overlay> {
        if self.overlay_on() {
            self.overlay.clone()
        } else {
            Arc::new(NullOverlay)
        }
    }

    /// The settings changed: the next task builds a fresh model and engine.
    pub fn mark_dirty(&self) {
        self.session.lock().dirty = true;
    }

    /// Remember a task for arrow-up, newest first, without repeats.
    pub fn remember(&self, task: &str) {
        let task = task.trim();
        if task.is_empty() {
            return;
        }
        let mut history = self.history.lock();
        history.retain(|t| t != task);
        history.insert(0, task.to_string());
        history.truncate(HISTORY_LEN);
        save_history(&history);
    }
}

fn history_path() -> std::path::PathBuf {
    config_dir().join("history.json")
}

fn load_history() -> Vec<String> {
    let mut list: Vec<String> = std::fs::read_to_string(history_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    list.truncate(HISTORY_LEN);
    list
}

fn save_history(history: &[String]) {
    let _ = std::fs::create_dir_all(config_dir());
    if let Ok(text) = serde_json::to_string_pretty(history) {
        let _ = std::fs::write(history_path(), text);
    }
}

/// Whether a key is known for a service. Never the key itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct KeyState {
    /// A key is available, from the key file or the environment.
    pub saved: bool,
    /// It comes from an environment variable, so it cannot be removed here.
    pub from_env: bool,
}

fn env_key(service: Service) -> Option<String> {
    service.info().key_env.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

/// The key for a service: its environment variables first, then the key file.
pub fn key_for(service: Service) -> Option<String> {
    env_key(service).or_else(|| keys::get(service.name()))
}

pub fn key_state(service: Service) -> KeyState {
    let from_env = env_key(service).is_some();
    KeyState {
        saved: from_env || keys::get(service.name()).is_some(),
        from_env,
    }
}
