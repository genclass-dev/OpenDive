// One monotonic clock for every timestamp in the process, so stages measured in different
// crates can be subtracted from each other.

use std::sync::OnceLock;
use std::time::Instant;

fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// Milliseconds since the process first asked for the time.
pub fn now_ms() -> u64 {
    origin().elapsed().as_millis() as u64
}

/// Microseconds since the process first asked for the time.
pub fn now_us() -> u64 {
    origin().elapsed().as_micros() as u64
}
