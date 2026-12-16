//! OpenDive mini apps: small programs the agent writes once and that then keep running on the
//! user's computer, reacting to what a camera or microphone picks up, with no model call
//! while they run.
//!
//! A mini app is one JavaScript module written against a small object called `od`
//! (`web/SDK.md`). This crate keeps the apps on disk (`store`), asks a model to write one
//! (`maker`), and serves a fixed page from 127.0.0.1 that loads the module and MediaPipe
//! (`server`, `routes`, `http`, `vendor`). The page is opened in the user's browser (`open`).
//!
//! The promise the server keeps: a mini app page can load code and send data only from and to
//! this server, so what the camera or microphone picks up cannot leave the computer. It is
//! kept by the Content-Security-Policy sent with every response, not by trusting the module.

mod http;
mod keys;
pub mod maker;
pub mod names;
pub mod open;
mod routes;
pub mod server;
pub mod store;
mod vendor;

// The helpers the tests in `tests/` use, shared with the tests inside this crate.
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod testing;

pub use http::{BODY_MAX, CONTENT_SECURITY_POLICY};
pub use maker::{make, maker_prompt, parse_reply, Fix};
pub use names::{file_name_from, valid_name};
pub use open::open_in_browser;
pub use routes::TASK_MAX;
pub use server::{running, url_for, AppEvent, Runner, Running, ServeOpts, Server};
pub use store::{App, Apps, Made, Manifest};
