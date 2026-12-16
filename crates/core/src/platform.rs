// The contract every OS backend implements (macOS, Windows, and the fake one used in tests).
// Invariants: every method is callable from any thread and returns quickly; nothing here is
// async; a backend never reads the value of a secure field; injected input is tagged so the
// backend's own input watch never reports it as user input.

use std::sync::Arc;

use crate::error::Result;
use crate::types::{
    Display, ElementId, Input, Os, PermissionKind, Permissions, Point, ScreenChange, Shot,
    ShotOpts, Snapshot, SnapshotOpts, UserEvent,
};

/// Keeps a watch alive; dropping it stops the watch.
pub type Guard = Box<dyn Send + Sync>;

/// A direct accessibility action on an element, which can be faster and more exact than a
/// synthetic click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementAction {
    /// The element's default action (press a button, follow a link, pick a menu item).
    Press,
    /// Give the element keyboard focus.
    Focus,
    /// Open its menu or context menu.
    ShowMenu,
}

pub trait Platform: Send + Sync + 'static {
    fn os(&self) -> Os;

    /// Which OS permissions are granted right now. Cheap; never prompts.
    fn permissions(&self) -> Permissions;

    /// Ask the OS for a permission (shows the system prompt or opens the settings page).
    fn request_permission(&self, kind: PermissionKind);

    fn displays(&self) -> Vec<Display>;

    /// Current pointer position.
    fn cursor(&self) -> Point;

    /// Read the accessibility tree of the frontmost window (plus open menus and dialogs).
    /// Element ids are stable for as long as the underlying element exists.
    fn snapshot(&self, opts: &SnapshotOpts) -> Result<Snapshot>;

    /// Capture the screen once, already scaled and JPEG-encoded.
    fn screenshot(&self, opts: &ShotOpts) -> Result<Shot>;

    /// False for a desktop with no pixels to show (the practice desktop). The engine then sends
    /// a picture only when the model asks for one.
    fn has_pixels(&self) -> bool {
        true
    }

    /// Call `sink` every time the screen content changes, from a backend thread. Used to know
    /// when the screen has settled after an action. The sink must return quickly.
    fn watch_screen(&self, sink: Arc<dyn Fn(ScreenChange) + Send + Sync>) -> Result<Guard>;

    /// Call `sink` for every real (not injected) user input event, from a backend thread.
    fn watch_user(&self, sink: Arc<dyn Fn(UserEvent) + Send + Sync>) -> Result<Guard>;

    /// Inject one input gesture. Returns after the events are posted.
    fn input(&self, input: &Input) -> Result<()>;

    /// Perform an accessibility action on an element of the most recent snapshot.
    /// Returns `Error::Unsupported` when the element does not offer it; the caller then falls
    /// back to synthetic input.
    fn element_action(&self, id: ElementId, action: ElementAction) -> Result<()>;

    /// True while the OS says keyboard input is going to a secure (password) field.
    fn secure_input(&self) -> bool;

    /// Launch or bring forward an application by its display name.
    fn open_app(&self, name: &str) -> Result<()>;

    /// Open a URL in the default browser. The caller has already checked the scheme.
    fn open_url(&self, url: &str) -> Result<()>;
}
