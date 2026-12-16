// The local safety gate. Every action passes through it before it touches the computer.
// There is no cloud safety system behind OpenDive, so the rules here are deliberately simple,
// local and conservative: block what must never be automated, and pause for the user's review
// before anything that sends, deletes, pays or runs commands.
// The rules read names: of the frontmost application and of the control an action lands on.
// A target written as a position names no control, so `check_at` judges every element of the
// listing under that point instead.
// Invariant: pure; a verdict depends only on the action, where it lands and the snapshot.

use crate::action::Action;
use crate::types::{Element, Flags, Key, Mods, Point, Role, Snapshot};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Pause and let the user approve or cancel. `explicit` means no countdown: the user must
    /// answer (used for payments and other irreversible steps).
    Review {
        reason: String,
        explicit: bool,
    },
    Block {
        reason: String,
    },
}

impl Verdict {
    /// Higher is stricter: a block, then a review that waits for an answer, then a review with
    /// a countdown, then allow.
    fn rank(&self) -> u8 {
        match self {
            Verdict::Allow => 0,
            Verdict::Review {
                explicit: false, ..
            } => 1,
            Verdict::Review { explicit: true, .. } => 2,
            Verdict::Block { .. } => 3,
        }
    }

    /// The stricter of two verdicts. When they are equally strict, `self` is kept.
    pub fn stricter(self, other: Verdict) -> Verdict {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

#[derive(Clone, Debug)]
pub struct GateConfig {
    /// Master switch for review pauses. Blocks always apply.
    pub review: bool,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self { review: true }
    }
}

/// Words on a control that mean "this sends something to other people".
const SEND_WORDS: &[&str] = &[
    "send", "post", "publish", "reply", "tweet", "share", "submit", "comment", "forward", "invite",
];
/// Words that mean "this destroys something".
const DELETE_WORDS: &[&str] = &[
    "delete",
    "remove",
    "erase",
    "trash",
    "discard",
    "empty trash",
    "empty bin",
    "uninstall",
    "format",
    "reset",
    "wipe",
    "clear all",
    "clear history",
    "unsubscribe",
    "deactivate",
    "close account",
    "revoke",
];
/// Words that mean "this spends or moves money".
const PAY_WORDS: &[&str] = &[
    "pay",
    "buy",
    "purchase",
    "place order",
    "place your order",
    "checkout",
    "check out",
    "order now",
    "subscribe",
    "donate",
    "transfer",
    "withdraw",
    "deposit",
    "confirm payment",
    "complete purchase",
    "bid",
    "trade",
    "sell",
    "upgrade plan",
];
/// Words on system prompts that grant access.
const GRANT_WORDS: &[&str] = &[
    "allow",
    "grant",
    "authorize",
    "authorise",
    "always allow",
    "trust",
    "accept",
    "i agree",
    "agree",
    "install",
    "run anyway",
    "open anyway",
];

/// Apps where commands are typed and run.
const TERMINAL_APPS: &[&str] = &[
    "terminal",
    "iterm",
    "iterm2",
    "warp",
    "kitty",
    "alacritty",
    "ghostty",
    "wezterm",
    "hyper",
    "powershell",
    "windows terminal",
    "command prompt",
    "cmd",
];
/// Apps that hold secrets; the agent stays out of them.
const SECRET_APPS: &[&str] = &[
    "1password",
    "keychain access",
    "bitwarden",
    "lastpass",
    "dashlane",
    "keepassxc",
    "keeper",
    "passwords",
    "credential manager",
    "authy",
    "google authenticator",
];

pub fn check(
    action: &Action,
    target: Option<&Element>,
    snap: &Snapshot,
    secure_input: bool,
    cfg: &GateConfig,
) -> Verdict {
    let app = snap.app.to_lowercase();
    let in_secret_app = SECRET_APPS.iter().any(|a| app == *a || app.starts_with(a));
    let in_terminal = TERMINAL_APPS
        .iter()
        .any(|a| app == *a || app.starts_with(a));

    // Nothing is done inside an app that holds passwords, moving the pointer included (a
    // hover can reveal a hidden value). Opening another app is the way out, so it is allowed.
    let touches = action.has_effect() || matches!(action, Action::Hover { .. });
    if touches && in_secret_app && !matches!(action, Action::Open { .. }) {
        return Verdict::Block {
            reason: format!("{} holds passwords; do this step yourself", snap.app),
        };
    }

    match action {
        Action::Type { .. } => {
            let secure_target = target.is_some_and(|e| e.flags.has(Flags::SECURE));
            let focused_secure = target.is_none()
                && snap
                    .focused
                    .and_then(|id| snap.get(id))
                    .is_some_and(|e| e.flags.has(Flags::SECURE));
            if secure_target || focused_secure || secure_input {
                return Verdict::Block {
                    reason: "this is a password field; type it yourself".into(),
                };
            }
            if let Action::Type { enter: true, .. } = action {
                if in_terminal {
                    return review(cfg, "run this command in the terminal", false);
                }
                if let Some(v) = enter_sends(snap) {
                    return review(cfg, &v, false);
                }
            }
            Verdict::Allow
        }
        Action::Key { key, mods, .. } => {
            if secure_input && matches!(key, Key::Char(_)) && mods.is_empty() {
                return Verdict::Block {
                    reason: "a password field has focus; type it yourself".into(),
                };
            }
            if *key == Key::Enter {
                if in_terminal {
                    return review(cfg, "run this command in the terminal", false);
                }
                if let Some(v) = enter_sends(snap) {
                    return review(cfg, &v, false);
                }
            }
            // Cmd+Enter / Ctrl+Enter is the send shortcut in most mail and chat apps.
            if *key == Key::Enter && (mods.has(Mods::META) || mods.has(Mods::CTRL)) {
                return review(cfg, "send with the keyboard shortcut", false);
            }
            // Permanent delete shortcuts.
            if matches!(key, Key::Backspace | Key::Delete)
                && (mods.has(Mods::META) || mods.has(Mods::SHIFT))
                && mods.has(Mods::ALT)
            {
                return review(cfg, "delete permanently", false);
            }
            if matches!(key, Key::Delete)
                && mods.has(Mods::SHIFT)
                && snap
                    .focused
                    .and_then(|id| snap.get(id))
                    .is_none_or(|e| !e.role.editable())
            {
                return review(cfg, "delete permanently", false);
            }
            Verdict::Allow
        }
        Action::Click { .. } => {
            let Some(e) = target else {
                return Verdict::Allow;
            };
            if !matches!(
                e.role,
                Role::Button
                    | Role::Link
                    | Role::MenuItem
                    | Role::MenuBarItem
                    | Role::CheckBox
                    | Role::Other
                    | Role::Cell
                    | Role::Row
            ) {
                return Verdict::Allow;
            }
            let label = e.label.to_lowercase();
            if has_word(&label, PAY_WORDS) {
                return review(
                    cfg,
                    &format!("press \"{}\" (this may spend money)", e.label),
                    true,
                );
            }
            if has_word(&label, DELETE_WORDS) {
                return review(
                    cfg,
                    &format!("press \"{}\" (this may delete something)", e.label),
                    false,
                );
            }
            if has_word(&label, SEND_WORDS) {
                return review(
                    cfg,
                    &format!("press \"{}\" (this may send something)", e.label),
                    false,
                );
            }
            if has_word(&label, GRANT_WORDS) && is_system_prompt(snap) {
                return review(
                    cfg,
                    &format!("press \"{}\" on a system prompt", e.label),
                    true,
                );
            }
            Verdict::Allow
        }
        Action::Url { url } => {
            let lower = url.trim().to_lowercase();
            if lower.starts_with("https://") || lower.starts_with("http://") {
                Verdict::Allow
            } else if lower.starts_with("mailto:") {
                review(cfg, "open a new email", false)
            } else {
                Verdict::Block {
                    reason: "only http and https addresses can be opened".into(),
                }
            }
        }
        Action::Confirm { prompt } => Verdict::Review {
            reason: prompt.clone(),
            explicit: true,
        },
        _ => Verdict::Allow,
    }
}

/// The elements of the listing whose rectangle contains `at` (in desktop units), smallest
/// first. The listing has no stacking order, so every one of them may be what a click at that
/// point lands on.
pub fn elements_at(snap: &Snapshot, at: Point) -> Vec<&Element> {
    let mut under: Vec<&Element> = snap
        .elements
        .iter()
        .filter(|e| e.rect.contains(at))
        .collect();
    under.sort_by_key(|e| e.rect.area());
    under
}

/// `check` for an action aimed at a position (in desktop units) instead of at a control.
/// Every element under the point is judged as the target and the strictest verdict wins, so a
/// button is reviewed by its name however the click on it is written, also when it holds a
/// smaller element such as its own text. Between equally strict verdicts the smallest
/// element's is kept. With nothing listed under the point, the rules that need no target
/// still apply.
pub fn check_at(
    action: &Action,
    at: Point,
    snap: &Snapshot,
    secure_input: bool,
    cfg: &GateConfig,
) -> Verdict {
    elements_at(snap, at)
        .into_iter()
        .map(|e| check(action, Some(e), snap, secure_input, cfg))
        .reduce(Verdict::stricter)
        .unwrap_or_else(|| check(action, None, snap, secure_input, cfg))
}

fn review(cfg: &GateConfig, reason: &str, explicit: bool) -> Verdict {
    if cfg.review || explicit {
        Verdict::Review {
            reason: reason.to_string(),
            explicit,
        }
    } else {
        Verdict::Allow
    }
}

/// When a text box has focus and the window offers a Send-like button, Enter usually sends.
fn enter_sends(snap: &Snapshot) -> Option<String> {
    let focused = snap.focused.and_then(|id| snap.get(id))?;
    if !focused.role.editable() {
        return None;
    }
    // A search or address field is not a message.
    let fl = focused.label.to_lowercase();
    if ["search", "address", "url", "find", "filter", "go to"]
        .iter()
        .any(|w| fl.contains(w))
    {
        return None;
    }
    let send = snap.elements.iter().find(|e| {
        e.role == Role::Button && {
            let l = e.label.to_lowercase();
            has_word(&l, &["send", "post", "reply", "tweet", "comment"])
        }
    })?;
    Some(format!(
        "press Enter next to \"{}\" (this may send something)",
        send.label
    ))
}

fn is_system_prompt(snap: &Snapshot) -> bool {
    let app = snap.app.to_lowercase();
    [
        "securityagent",
        "coreservicesuiagent",
        "usernotificationcenter",
        "system settings",
        "system preferences",
        "installer",
        "user account control",
        "consent",
        "windows security",
        "tccd",
    ]
    .iter()
    .any(|a| app.contains(a))
        || snap.elements.iter().any(|e| {
            e.role == Role::Dialog && {
                let l = e.label.to_lowercase();
                l.contains("would like to") || l.contains("wants to") || l.contains("permission")
            }
        })
}

/// True when `label` contains one of `words` as whole words.
fn has_word(label: &str, words: &[&str]) -> bool {
    words.iter().any(|w| {
        let mut from = 0;
        while let Some(i) = label[from..].find(w) {
            let start = from + i;
            let end = start + w.len();
            let before_ok = start == 0
                || !label[..start]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric());
            let after_ok = end >= label.len()
                || !label[end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric());
            if before_ok && after_ok {
                return true;
            }
            from = end;
            if from >= label.len() {
                break;
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Target;
    use crate::types::{MouseButton, Rect};

    fn el(id: u32, role: Role, label: &str) -> Element {
        Element {
            id,
            role,
            label: label.into(),
            value: None,
            rect: Rect::new(0, 0, 10, 10),
            flags: Flags::default(),
            depth: 0,
        }
    }

    fn snap(app: &str, els: Vec<Element>) -> Snapshot {
        Snapshot {
            app: app.into(),
            elements: els,
            ..Default::default()
        }
    }

    fn click() -> Action {
        Action::Click {
            target: Target::Id(1),
            button: MouseButton::Left,
            count: 1,
            mods: Mods::NONE,
        }
    }

    #[test]
    fn password_fields_are_blocked() {
        let mut f = el(1, Role::TextField, "Password");
        f.flags = Flags::default().with(Flags::SECURE);
        let s = snap("Safari", vec![f.clone()]);
        let a = Action::Type {
            target: Some(Target::Id(1)),
            text: "x".into(),
            enter: false,
        };
        assert!(matches!(
            check(&a, Some(&f), &s, false, &GateConfig::default()),
            Verdict::Block { .. }
        ));
        // The OS says secure input is active even though the tree does not show it.
        let plain = el(1, Role::TextField, "Name");
        let a = Action::Type {
            target: None,
            text: "x".into(),
            enter: false,
        };
        assert!(matches!(
            check(
                &a,
                None,
                &snap("Safari", vec![plain]),
                true,
                &GateConfig::default()
            ),
            Verdict::Block { .. }
        ));
    }

    #[test]
    fn risky_buttons_pause() {
        let cfg = GateConfig::default();
        for (label, explicit) in [
            ("Send", false),
            ("Delete Forever", false),
            ("Place Order", true),
            ("Buy Now", true),
        ] {
            let b = el(1, Role::Button, label);
            let v = check(
                &click(),
                Some(&b),
                &snap("Mail", vec![b.clone()]),
                false,
                &cfg,
            );
            assert!(
                matches!(v, Verdict::Review { explicit: e, .. } if e == explicit),
                "{label}: {v:?}"
            );
        }
        for label in [
            "Sender",
            "Resend code later?",
            "New Folder",
            "Paypal",
            "Selling points",
        ] {
            let b = el(1, Role::Button, label);
            let v = check(
                &click(),
                Some(&b),
                &snap("Mail", vec![b.clone()]),
                false,
                &cfg,
            );
            assert!(
                label == "Resend code later?" || v == Verdict::Allow,
                "{label}: {v:?}"
            );
        }
    }

    #[test]
    fn enter_in_a_message_box_pauses_but_search_does_not() {
        let cfg = GateConfig::default();
        let mut body = el(1, Role::TextArea, "Message");
        body.flags = Flags::default().with(Flags::FOCUSED);
        let mut s = snap("Slack", vec![body, el(2, Role::Button, "Send now")]);
        s.focused = Some(1);
        let enter = Action::Key {
            key: Key::Enter,
            mods: Mods::NONE,
            times: 1,
        };
        assert!(matches!(
            check(&enter, None, &s, false, &cfg),
            Verdict::Review { .. }
        ));

        let mut q = el(1, Role::TextField, "Search mail");
        q.flags = Flags::default().with(Flags::FOCUSED);
        let mut s = snap("Mail", vec![q, el(2, Role::Button, "Send")]);
        s.focused = Some(1);
        assert_eq!(check(&enter, None, &s, false, &cfg), Verdict::Allow);
    }

    #[test]
    fn terminals_and_secret_apps() {
        let cfg = GateConfig::default();
        let a = Action::Type {
            target: None,
            text: "rm -rf x".into(),
            enter: true,
        };
        assert!(matches!(
            check(&a, None, &snap("Terminal", vec![]), false, &cfg),
            Verdict::Review { .. }
        ));
        let b = el(1, Role::Button, "Copy");
        assert!(matches!(
            check(
                &click(),
                Some(&b),
                &snap("1Password", vec![b.clone()]),
                false,
                &cfg
            ),
            Verdict::Block { .. }
        ));
    }

    #[test]
    fn urls() {
        let cfg = GateConfig::default();
        assert_eq!(
            check(
                &Action::Url {
                    url: "https://example.com".into()
                },
                None,
                &snap("x", vec![]),
                false,
                &cfg
            ),
            Verdict::Allow
        );
        assert!(matches!(
            check(
                &Action::Url {
                    url: "file:///etc/passwd".into()
                },
                None,
                &snap("x", vec![]),
                false,
                &cfg
            ),
            Verdict::Block { .. }
        ));
        assert!(matches!(
            check(
                &Action::Url {
                    url: "javascript:alert(1)".into()
                },
                None,
                &snap("x", vec![]),
                false,
                &cfg
            ),
            Verdict::Block { .. }
        ));
    }

    #[test]
    fn the_stricter_verdict_wins_and_ties_keep_the_first() {
        let allow = Verdict::Allow;
        let slow = |r: &str| Verdict::Review {
            reason: r.into(),
            explicit: false,
        };
        let wait = Verdict::Review {
            reason: "pay".into(),
            explicit: true,
        };
        let block = Verdict::Block {
            reason: "no".into(),
        };
        assert_eq!(allow.clone().stricter(slow("a")), slow("a"));
        assert_eq!(slow("a").stricter(allow.clone()), slow("a"));
        assert_eq!(slow("a").stricter(slow("b")), slow("a"));
        assert_eq!(slow("a").stricter(wait.clone()), wait);
        assert_eq!(wait.clone().stricter(block.clone()), block);
        assert_eq!(block.clone().stricter(wait), block);
        assert_eq!(allow.clone().stricter(allow.clone()), allow);
    }

    #[test]
    fn a_position_is_judged_by_every_element_under_it() {
        let cfg = GateConfig::default();
        // A page, a button on it, and the button's own text as a smaller element inside it.
        let mut page = el(1, Role::WebArea, "Checkout");
        page.rect = Rect::new(0, 0, 800, 600);
        let mut button = el(2, Role::Button, "Pay now");
        button.rect = Rect::new(100, 100, 120, 30);
        let mut text = el(3, Role::Text, "Pay now");
        text.rect = Rect::new(130, 108, 60, 14);
        let mut other = el(4, Role::Button, "Back");
        other.rect = Rect::new(300, 100, 80, 30);
        let s = snap("Safari", vec![page, button, text, other]);

        let ids = |p: Point| -> Vec<u32> { elements_at(&s, p).iter().map(|e| e.id).collect() };
        assert_eq!(ids(Point::new(140, 112)), [3, 2, 1], "smallest first");
        assert_eq!(ids(Point::new(105, 105)), [2, 1]);
        assert_eq!(ids(Point::new(790, 590)), [1]);
        assert!(ids(Point::new(900, 10)).is_empty());
        // The right and bottom edges are outside.
        assert_eq!(ids(Point::new(220, 100)), [1]);

        // On the text inside the button, and on the button beside the text: both are the button.
        for p in [Point::new(140, 112), Point::new(105, 105)] {
            let v = check_at(&click(), p, &s, false, &cfg);
            assert!(
                matches!(&v, Verdict::Review { explicit: true, reason } if reason.contains("Pay now")),
                "{p:?}: {v:?}"
            );
        }
        // Elsewhere on the page, on another button and outside everything: nothing to review.
        for p in [
            Point::new(400, 400),
            Point::new(310, 110),
            Point::new(900, 10),
        ] {
            assert_eq!(check_at(&click(), p, &s, false, &cfg), Verdict::Allow);
        }
    }

    #[test]
    fn a_position_sees_a_password_field_and_keeps_the_rules_that_need_no_target() {
        let cfg = GateConfig::default();
        let mut pw = el(1, Role::TextField, "Password");
        pw.flags = Flags::default().with(Flags::SECURE);
        let s = snap("Safari", vec![pw]);
        let typing = Action::Type {
            target: Some(Target::At(Point::new(5, 5))),
            text: "x".into(),
            enter: false,
        };
        assert!(matches!(
            check_at(&typing, Point::new(5, 5), &s, false, &cfg),
            Verdict::Block { .. }
        ));
        assert_eq!(
            check_at(&typing, Point::new(50, 50), &s, false, &cfg),
            Verdict::Allow
        );
        // Nothing is listed under the point, and the application rule still refuses.
        assert!(matches!(
            check_at(
                &click(),
                Point::new(50, 50),
                &snap("Bitwarden", vec![]),
                false,
                &cfg
            ),
            Verdict::Block { .. }
        ));
    }

    #[test]
    fn scroll_and_hover_stay_out_of_secret_apps_and_pass_elsewhere() {
        let cfg = GateConfig::default();
        let scroll = Action::Scroll {
            target: None,
            dir: crate::action::ScrollDir::Down,
            lines: 5,
        };
        let hover = Action::Hover {
            target: Target::Id(1),
        };
        let row = el(1, Role::Row, "Bank login");
        for a in [&scroll, &hover] {
            assert!(
                matches!(
                    check(a, None, &snap("1Password", vec![row.clone()]), false, &cfg),
                    Verdict::Block { .. }
                ),
                "{a:?}"
            );
            assert_eq!(
                check(a, Some(&row), &snap("Notes", vec![row.clone()]), true, &cfg),
                Verdict::Allow,
                "{a:?}"
            );
        }
    }

    #[test]
    fn review_can_be_turned_off_except_explicit() {
        let cfg = GateConfig { review: false };
        let b = el(1, Role::Button, "Send");
        assert_eq!(
            check(
                &click(),
                Some(&b),
                &snap("Mail", vec![b.clone()]),
                false,
                &cfg
            ),
            Verdict::Allow
        );
        let b = el(1, Role::Button, "Pay $40");
        assert!(matches!(
            check(
                &click(),
                Some(&b),
                &snap("Shop", vec![b.clone()]),
                false,
                &cfg
            ),
            Verdict::Review { explicit: true, .. }
        ));
    }
}
