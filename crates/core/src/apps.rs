// The door to mini apps. A session acts and then ends; it cannot keep watching a camera or
// wait for half an hour. A mini app can: it is a small program, written once by a model, that
// runs on the user's computer without any model call. The engine only knows this door: who
// writes the program, where it is kept and how it is shown is the host's business.
// Invariants: the engine never builds anything unless the model asked for it with an `app`
// line, and it reports the builder's own words back to the model unchanged.

use async_trait::async_trait;

/// Writes mini apps for the engine.
#[async_trait]
pub trait AppBuilder: Send + Sync + 'static {
    /// Write a mini app that does what `request` says (or find the one that already does),
    /// and put it in front of the user. `Ok` is one line for the model saying what now
    /// exists and what the user has to do; `Err` is one line saying why there is none.
    async fn build(&self, request: &str) -> std::result::Result<String, String>;
}
