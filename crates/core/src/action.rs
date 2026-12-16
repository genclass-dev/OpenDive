// The action language: what a model can ask OpenDive to do, one action per line.
// Invariant: an action carries no OS detail; targets are resolved against a snapshot at the
// moment of execution, never at parse time.

use serde::{Deserialize, Serialize};

use crate::types::{ElementId, Key, Mods, MouseButton, Point, Role};

/// What an action points at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Target {
    /// An element id from the screen listing.
    Id(ElementId),
    /// An element found by its visible name when the action runs, optionally narrowed by role
    /// and by which match to take (1 = first).
    Label {
        role: Option<Role>,
        text: String,
        nth: u32,
    },
    /// A position in view coordinates (the same space the listing uses).
    At(Point),
    /// A position in pixels of the most recent screenshot the model was given.
    Image(Point),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollDir {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Click {
        target: Target,
        button: MouseButton,
        count: u8,
        mods: Mods,
    },
    Hover {
        target: Target,
    },
    /// Type text, into `target` when given (it is focused first), else into whatever has focus.
    /// `enter` presses Return afterwards.
    Type {
        target: Option<Target>,
        text: String,
        enter: bool,
    },
    /// Press a key combination `times` times.
    Key {
        key: Key,
        mods: Mods,
        times: u8,
    },
    Scroll {
        target: Option<Target>,
        dir: ScrollDir,
        lines: u16,
    },
    Drag {
        from: Target,
        to: Target,
    },
    /// Launch or bring forward an application.
    Open {
        app: String,
    },
    /// Open a web address in the default browser.
    Url {
        url: String,
    },
    /// Have a mini app written and opened: a small program that keeps running on this
    /// computer after the session is over (see `apps`).
    App {
        request: String,
    },
    /// Pause for a fixed time (rarely needed; the engine already waits for the screen to settle).
    Wait {
        ms: u32,
    },
    /// Wait until an element whose name contains `text` is on screen.
    WaitFor {
        text: String,
        timeout_ms: u32,
    },
    /// Ask for a screenshot with the next observation.
    Look,
    /// Say something to the user (shown as a caption, spoken when voice is on).
    Say {
        text: String,
    },
    /// Draw an annotation on screen to show the user something.
    Mark {
        target: Target,
        label: Option<String>,
    },
    /// Ask the user a question and wait for the answer.
    Ask {
        question: String,
    },
    /// Ask the user to approve the next step.
    Confirm {
        prompt: String,
    },
    /// The task is finished.
    Done {
        summary: String,
    },
}

impl Action {
    /// True when the action ends the model's turn: nothing after it in the same reply runs.
    pub fn ends_turn(&self) -> bool {
        matches!(
            self,
            Action::Done { .. } | Action::Ask { .. } | Action::Look
        )
    }

    /// True when the action changes the computer (as opposed to talking to the user or waiting).
    pub fn has_effect(&self) -> bool {
        matches!(
            self,
            Action::Click { .. }
                | Action::Type { .. }
                | Action::Key { .. }
                | Action::Scroll { .. }
                | Action::Drag { .. }
                | Action::Open { .. }
                | Action::Url { .. }
                | Action::App { .. }
        )
    }

    /// The verb as written in the action language.
    pub fn verb(&self) -> &'static str {
        match self {
            Action::Click {
                button: MouseButton::Right,
                ..
            } => "rclick",
            Action::Click { count: 2, .. } => "dclick",
            Action::Click { count: 3, .. } => "tclick",
            Action::Click { .. } => "click",
            Action::Hover { .. } => "hover",
            Action::Type { .. } => "type",
            Action::Key { .. } => "key",
            Action::Scroll { .. } => "scroll",
            Action::Drag { .. } => "drag",
            Action::Open { .. } => "open",
            Action::Url { .. } => "url",
            Action::App { .. } => "app",
            Action::Wait { .. } => "wait",
            Action::WaitFor { .. } => "waitfor",
            Action::Look => "look",
            Action::Say { .. } => "say",
            Action::Mark { .. } => "mark",
            Action::Ask { .. } => "ask",
            Action::Confirm { .. } => "confirm",
            Action::Done { .. } => "done",
        }
    }
}
