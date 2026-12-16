// Fallback for operating systems without a presenter: the crate still compiles and its scene
// model can be used and tested, but no overlay can be created.
// Invariant: nothing here draws; `start` always fails with `Error::Unsupported`.

use std::sync::Arc;

use opendive_core::{Error, Result};

use crate::Shared;

pub(crate) fn start(_shared: &Arc<Shared>) -> Result<()> {
    Err(Error::Unsupported(
        "the overlay is available on macOS and Windows",
    ))
}

pub(crate) fn wake(shared: &Arc<Shared>) {
    // Nothing reads the queue here; keep it from growing.
    drop(shared.take());
}

pub(crate) fn run_app<F: FnOnce() + Send + 'static>(f: F) -> ! {
    f();
    std::process::exit(0)
}

pub(crate) fn quit() {
    std::process::exit(0)
}
