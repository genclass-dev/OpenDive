// The contract for the on-screen overlay: the session indicator, the agent's cursor, captions,
// annotations and the review prompt. The overlay is drawn natively and is excluded from
// screenshots, so the model never sees it.

use serde::{Deserialize, Serialize};

use crate::types::{Point, Rect};

/// What the session is doing, shown by the overlay and the app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Idle,
    /// Waiting for the user to speak or type.
    Listening,
    /// Waiting for the model.
    Thinking,
    /// Executing actions.
    Acting,
    /// The user took control or pressed pause.
    Paused,
    /// Waiting for the user to approve a sensitive action.
    Review,
    /// The model asked the user a question.
    Asking,
    Done,
    Stopped,
    Failed,
}

/// How an annotation is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkShape {
    Circle,
    Box,
    Arrow,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlayCmd {
    /// Show the session indicator in this phase. The first one makes the overlay visible.
    Phase(Phase),
    /// Move the agent's cursor to `to` over `ms` milliseconds; `click` plays the click effect.
    Cursor {
        to: Point,
        ms: u32,
        click: bool,
    },
    /// Show a line of text from the agent, or clear it.
    Caption(Option<String>),
    /// Draw an annotation around `rect` with an optional label.
    Mark {
        rect: Rect,
        shape: MarkShape,
        label: Option<String>,
    },
    ClearMarks,
    /// Ask the user to approve `prompt`. `seconds` > 0 counts down and then proceeds on its
    /// own; 0 waits for an explicit answer.
    Review {
        prompt: String,
        seconds: u32,
    },
    /// Close the review prompt.
    ReviewClosed,
    /// Hide everything (session ended).
    Hide,
}

pub trait Overlay: Send + Sync + 'static {
    /// Apply a command. Never blocks; drawing happens on the overlay's own thread.
    fn send(&self, cmd: OverlayCmd);
}

/// An overlay that draws nothing, for the command line and tests.
pub struct NullOverlay;

impl Overlay for NullOverlay {
    fn send(&self, _cmd: OverlayCmd) {}
}
