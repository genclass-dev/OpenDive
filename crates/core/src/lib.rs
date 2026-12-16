//! OpenDive core: the real-time layer between a screen and any language model.
//!
//! The core turns the screen into a compact text stream a model can read (`encode`), parses the
//! model's reply into actions while it is still streaming (`parse`), resolves and executes each
//! action locally (`resolve`, `engine`), and checks every action before it runs (`safety`).
//! It has no OS dependencies: backends implement `platform::Platform`.

pub mod action;
pub mod apps;
pub mod clock;
pub mod encode;
pub mod engine;
pub mod error;
pub mod fake;
pub mod habit;
pub mod model;
pub mod overlay;
pub mod parse;
pub mod platform;
pub mod prompt;
pub mod resolve;
pub mod safety;
pub mod sight;
pub mod spoken;
pub mod types;

pub use engine::{Engine, EngineConfig, EngineEvent, Outcome, Status};
pub use error::{Error, Result};
