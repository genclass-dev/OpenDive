//! OpenDive runtime: settings, key storage, and the wiring of screen, model and overlay that
//! the command-line program and the desktop app share.

pub mod apps;
pub mod config;
pub mod doctor;
pub mod habits;
pub mod keys;
pub mod update;
pub mod voice;

use std::sync::Arc;

use opendive_core::engine::{Engine, Outcome};
use opendive_core::model::ModelProvider;
use opendive_core::overlay::Overlay;
use opendive_core::platform::Platform;
use opendive_core::{Error, Result};

pub use config::{Config, Pointer, SpeedTier};

/// The backend for the operating system this was built for.
pub fn native_platform() -> Result<Arc<dyn Platform>> {
    #[cfg(target_os = "macos")]
    {
        Ok(Arc::new(opendive_mac::MacPlatform::new()?))
    }
    #[cfg(windows)]
    {
        Ok(Arc::new(opendive_win::WinPlatform::new()?))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Err(Error::Unsupported(
            "this operating system (OpenDive runs on macOS and Windows)",
        ))
    }
}

/// A screen, a model, an overlay and the engine that drives them.
#[derive(Clone)]
pub struct Runtime {
    pub cfg: Config,
    pub platform: Arc<dyn Platform>,
    pub model: Arc<dyn ModelProvider>,
    pub overlay: Arc<dyn Overlay>,
    pub engine: Engine,
}

impl Runtime {
    /// The real screen and the configured model.
    pub fn new(cfg: Config, overlay: Arc<dyn Overlay>) -> Result<Self> {
        let platform = native_platform()?;
        let model = build_model(&cfg)?;
        Ok(Self::with_parts(cfg, platform, model, overlay).remembering())
    }

    /// For the real screen: a request done before starts from memory, unless the settings say
    /// not to remember. Practice desktops are left without a memory.
    pub fn remembering(self) -> Self {
        if self.cfg.remember {
            self.engine
                .remember_in(Arc::new(habits::FileHabits::open()));
        }
        self
    }

    /// Let the agent have mini apps written (its `app` action), with their pages served
    /// from `host`.
    pub fn with_apps(self, host: apps::Host) -> Self {
        self.engine.build_apps_with(Arc::new(apps::Maker::new(
            self.model.clone(),
            apps::user_apps(),
            host,
        )));
        self
    }

    pub fn with_parts(
        cfg: Config,
        platform: Arc<dyn Platform>,
        model: Arc<dyn ModelProvider>,
        overlay: Arc<dyn Overlay>,
    ) -> Self {
        let engine = Engine::new(
            platform.clone(),
            model.clone(),
            overlay.clone(),
            cfg.engine(),
        );
        Self {
            cfg,
            platform,
            model,
            overlay,
            engine,
        }
    }

    /// Start a task. Must be called inside a tokio runtime.
    pub fn start(&self, task: impl Into<String>) -> tokio::task::JoinHandle<Outcome> {
        self.engine.start(task)
    }
}

/// The model the settings ask for.
pub fn build_model(cfg: &Config) -> Result<Arc<dyn ModelProvider>> {
    if cfg.missing_key() {
        let info = cfg.provider.service.info();
        return Err(Error::Model(format!(
            "no API key for {}. Set {} or run: opendive key set {}",
            info.name,
            info.key_env.first().copied().unwrap_or("OPENDIVE_API_KEY"),
            info.name
        )));
    }
    opendive_model::build(&cfg.resolved_provider())
}
