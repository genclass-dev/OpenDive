//! OpenDive backend for Windows.
//!
//! `WinPlatform` implements `opendive_core::platform::Platform` with UI Automation (snapshots
//! and element actions), DXGI Desktop Duplication (screen-change events), SendInput (injection),
//! low-level hooks (the user's own input), GDI plus the Windows Imaging Component (screenshots)
//! and the shell (opening apps and URLs).
//!
//! Invariants: every coordinate is a physical pixel of the virtual desktop; the process is made
//! Per-Monitor-V2 DPI aware at construction; the value of a password element is never read;
//! every injected event carries `tag::MAGIC` so the input watch never reports it.
//!
//! The OS-facing modules only exist on Windows. The pure logic (`roles`, `ids`, `geom`, `keys`,
//! `names`, `plan`, `tag`) builds and is unit-tested on every host.

pub mod geom;
pub mod ids;
pub mod keys;
pub mod names;
pub mod plan;
pub mod roles;
pub mod tag;

#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod hooks;
#[cfg(windows)]
mod inject;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod shot;
#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod uia;

#[cfg(windows)]
pub use platform::{elevated_foreground, WinPlatform};
#[cfg(windows)]
pub use shot::ShotStats;
#[cfg(windows)]
pub use uia::SnapshotStats;
