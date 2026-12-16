// Doing again what worked before, without waiting to be told.
//
// When a request is carried out, the lines of the model's first reply that ran are kept under
// the request's words. When the same words come again the engine can run those lines at once
// instead of waiting for the model:
// - all of them, when the screen is the one the reply was written for (the same app, window
//   and controls in the same state): the model was given this text before, and this is what
//   it answered;
// - otherwise only the leading steps that do not depend on the screen at all (open an app,
//   open an address, and the keys and typing that follow), after which the model looks at the
//   screen and carries on.
// Replayed lines go through the engine exactly as the model's do: the safety checks, the
// user's own input and "stop" all apply. A habit is dropped as soon as one of its steps fails
// or the user steps in.
//
// Invariants: nothing here touches the screen or the disk; a line is kept only in a form that
// does not depend on element ids; nothing is kept from a reply that may have depended on a
// picture, and nothing for a request that points at something ("it", "that one", "again").

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::action::{Action, Target};
use crate::parse::{ActionParser, Line};
use crate::resolve;
use crate::types::Snapshot;

/// What is remembered about one request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Habit {
    /// The request in plain words (see `request_key`).
    pub key: String,
    /// The lines of the first reply that ran, free of element ids.
    pub lines: Vec<String>,
    /// How many leading lines can run from any screen.
    pub launch: usize,
    /// The screen the reply was written for (see `screen_print`). Zero: it may have depended
    /// on a picture, so no screen counts as the same.
    pub screen: u64,
    /// How often it has been used since it was learned.
    #[serde(default)]
    pub uses: u32,
}

impl Habit {
    /// The lines to run now, given the screen as it is (zero when a picture would be needed
    /// to know it).
    pub fn lines_for(&self, screen: u64) -> &[String] {
        if self.screen != 0 && self.screen == screen {
            &self.lines
        } else {
            &self.lines[..self.launch.min(self.lines.len())]
        }
    }
}

/// Where habits are kept.
pub trait HabitStore: Send + Sync + 'static {
    fn find(&self, key: &str) -> Option<Habit>;
    fn save(&self, habit: Habit);
    fn forget(&self, key: &str);
}

/// Habits kept for as long as the program runs. For tests and demonstrations.
#[derive(Default)]
pub struct MemoryHabits(Mutex<Vec<Habit>>);

impl MemoryHabits {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn all(&self) -> Vec<Habit> {
        self.0.lock().clone()
    }
}

impl HabitStore for MemoryHabits {
    fn find(&self, key: &str) -> Option<Habit> {
        self.0.lock().iter().find(|h| h.key == key).cloned()
    }

    fn save(&self, habit: Habit) {
        let mut all = self.0.lock();
        all.retain(|h| h.key != habit.key);
        all.push(habit);
    }

    fn forget(&self, key: &str) {
        self.0.lock().retain(|h| h.key != key);
    }
}

/// Lower case, letters and digits only, single spaces: "Open Safari." and "open safari" are
/// the same words.
pub fn plain_words(text: &str) -> String {
    let mut out = String::new();
    for word in text
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
    {
        let word = word.to_lowercase().replace('\'', "");
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&word);
    }
    out
}

/// Words that point at something outside the request: what it means depends on what came
/// before, so the same words are not the same request.
const POINTING: &[&str] = &[
    "it", "its", "that", "this", "these", "those", "them", "they", "one", "ones", "other",
    "others", "another", "again", "same", "back", "continue", "more", "undo", "redo", "instead",
    "too", "also", "rest",
];

/// The name a request is remembered under, or `None` when it must not be remembered: it is
/// empty, or it points at something.
pub fn request_key(task: &str) -> Option<String> {
    let words = plain_words(task);
    if words.is_empty() || words.split(' ').any(|w| POINTING.contains(&w)) {
        return None;
    }
    Some(words)
}

/// A number that is the same for two screens exactly when the model would be told the same
/// about them: the app, the window, and every element's kind, name, value and state. Where
/// things are on the display does not count. Never zero.
pub fn screen_print(snap: &Snapshot) -> u64 {
    // FNV-1a, so the number means the same in every build and on every run.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    eat(snap.app.as_bytes());
    eat(snap.window.as_bytes());
    for e in &snap.elements {
        eat(e.role.code().as_bytes());
        eat(e.label.as_bytes());
        eat(e.value.as_deref().unwrap_or("\u{1}").as_bytes());
        eat(&e.flags.0.to_le_bytes());
    }
    h.max(1)
}

/// Write text as the action language reads it back.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A target as it can be written down for another day, or `None` when it cannot: an element
/// id becomes the element's kind and name if that names exactly one thing on this screen; a
/// position is never kept.
fn portable_target(target: &Target, snap: &Snapshot) -> Option<Option<String>> {
    match target {
        // Already by name: the line can stay as it is.
        Target::Label { .. } => Some(None),
        Target::At(_) | Target::Image(_) => None,
        Target::Id(id) => {
            let e = snap.elements.iter().find(|e| e.id == *id)?;
            let name = e.label.trim();
            if name.is_empty() {
                return None;
            }
            let same = snap
                .elements
                .iter()
                .filter(|o| o.role == e.role && o.label.trim() == name)
                .count();
            (same == 1).then(|| Some(format!("{} {}", e.role.code(), quoted(name))))
        }
    }
}

/// The line as it can be run again on another day, or `None` when it must not be kept.
/// `snap` is the screen the line was written for.
pub fn portable(raw: &str, action: &Action, snap: &Snapshot) -> Option<String> {
    let raw = raw.trim();
    let target = match action {
        Action::Open { .. }
        | Action::Url { .. }
        | Action::Key { .. }
        | Action::Wait { .. }
        | Action::WaitFor { .. }
        | Action::Say { .. }
        | Action::Done { .. } => return Some(raw.to_string()),
        Action::Type { target: None, .. } | Action::Scroll { target: None, .. } => {
            return Some(raw.to_string())
        }
        // A question, a request for approval or for a picture is asked afresh every time. So
        // is a mini app: the builder decides whether one that exists already will do.
        Action::Look | Action::Ask { .. } | Action::Confirm { .. } | Action::App { .. } => {
            return None
        }
        Action::Drag { from, to } => {
            let by_name = |t: &Target| matches!(t, Target::Label { .. });
            return (by_name(from) && by_name(to)).then(|| raw.to_string());
        }
        Action::Click { target, .. }
        | Action::Hover { target }
        | Action::Mark { target, .. }
        | Action::Type {
            target: Some(target),
            ..
        }
        | Action::Scroll {
            target: Some(target),
            ..
        } => target,
    };
    let line = match portable_target(target, snap)? {
        None => raw.to_string(),
        Some(by_name) => {
            // The id is the word after the verb: put the name in its place.
            let (verb, rest) = raw.split_once(char::is_whitespace)?;
            let rest = rest.trim_start();
            let (id, after) = match rest.split_once(char::is_whitespace) {
                Some((id, after)) => (id, after.trim_start()),
                None => (rest, ""),
            };
            if id.parse::<u32>().is_err() {
                return None;
            }
            if after.is_empty() {
                format!("{verb} {by_name}")
            } else {
                format!("{verb} {by_name} {after}")
            }
        }
    };
    // Keep it only if it reads back as one action of the same kind.
    let mut parser = ActionParser::new();
    let mut lines = parser.push(&format!("{line}\n"));
    match (lines.pop(), lines.is_empty()) {
        (Some(Line::Action { action: again, .. }), true) if again.verb() == action.verb() => {
            Some(line)
        }
        _ => None,
    }
}

/// How many of these steps, from the start, do not depend on the screen they were written
/// for. `picture` says the reply may have depended on a picture; then only opening things
/// counts.
pub fn launch_len(steps: &[Action], snap: &Snapshot, picture: bool) -> usize {
    let opens = |a: &Action| matches!(a, Action::Open { .. } | Action::Url { .. });
    if !steps.first().is_some_and(opens) {
        return 0;
    }
    let mut n = 0;
    for step in steps {
        let free = match step {
            Action::Open { .. } | Action::Url { .. } => true,
            _ if picture => false,
            Action::Key { .. } | Action::Wait { .. } | Action::WaitFor { .. } => true,
            // Typed words that were on the screen were read off it, not known beforehand.
            Action::Type {
                target: None, text, ..
            } => !resolve::text_on_screen(snap, text),
            _ => false,
        };
        if !free {
            break;
        }
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Element, Flags, Rect, Role};

    fn el(id: u32, role: Role, label: &str) -> Element {
        Element {
            id,
            role,
            label: label.into(),
            value: None,
            rect: Rect::new(10, 10 * id as i32, 100, 20),
            flags: Flags::default(),
            depth: 1,
        }
    }

    fn snap(elements: Vec<Element>) -> Snapshot {
        Snapshot {
            app: "Notes".into(),
            window: "All Notes".into(),
            elements,
            ..Snapshot::default()
        }
    }

    fn parse(line: &str) -> Action {
        let mut lines = ActionParser::new().push(&format!("{line}\n"));
        match lines.pop() {
            Some(Line::Action { action, .. }) => action,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn the_same_words_are_the_same_request_and_pointing_words_are_never_kept() {
        assert_eq!(request_key("Open Safari."), Some("open safari".into()));
        assert_eq!(request_key("  open   SAFARI "), Some("open safari".into()));
        assert_eq!(
            request_key("What's on my calendar today?"),
            Some("whats on my calendar today".into())
        );
        // "Last" and "next" are about what is on the screen, which is checked separately.
        assert!(request_key("first name Ada, last name Lovelace").is_some());
        for pointing in [
            "open it",
            "now the other one",
            "do that again",
            "close this window",
            "go back",
            "and the rest too",
            "",
            "...",
        ] {
            assert_eq!(request_key(pointing), None, "{pointing}");
        }
    }

    #[test]
    fn a_screen_is_the_same_only_when_the_model_would_be_told_the_same() {
        let a = snap(vec![
            el(1, Role::Button, "New Note"),
            el(2, Role::Row, "Ideas"),
        ]);
        // Other ids and other places: the same screen.
        let mut b = snap(vec![
            el(7, Role::Button, "New Note"),
            el(9, Role::Row, "Ideas"),
        ]);
        b.elements[0].rect = Rect::new(500, 400, 80, 30);
        assert_eq!(screen_print(&a), screen_print(&b));
        assert_ne!(screen_print(&a), 0);

        // Another row, another value, another state, another window: not the same.
        let mut other = a.clone();
        other.elements[1].label = "Shopping".into();
        assert_ne!(screen_print(&a), screen_print(&other));
        let mut other = a.clone();
        other.elements[1].value = Some("x".into());
        assert_ne!(screen_print(&a), screen_print(&other));
        let mut other = a.clone();
        other.elements[0].flags = Flags(1);
        assert_ne!(screen_print(&a), screen_print(&other));
        let mut other = a.clone();
        other.window = "Ideas".into();
        assert_ne!(screen_print(&a), screen_print(&other));
        // Where one name ends and the next begins counts.
        let x = snap(vec![el(1, Role::Button, "ab"), el(2, Role::Button, "c")]);
        let y = snap(vec![el(1, Role::Button, "a"), el(2, Role::Button, "bc")]);
        assert_ne!(screen_print(&x), screen_print(&y));
    }

    #[test]
    fn an_id_becomes_the_name_it_stood_for() {
        let s = snap(vec![
            el(1, Role::Button, "New Note"),
            el(2, Role::TextField, "Title"),
            el(3, Role::Button, "Say \"hi\""),
        ]);
        let keep = |line: &str| portable(line, &parse(line), &s);
        assert_eq!(keep("click 1"), Some("click btn \"New Note\"".into()));
        assert_eq!(
            keep("type 2 \"Groceries\" enter"),
            Some("type field \"Title\" \"Groceries\" enter".into())
        );
        assert_eq!(keep("click 3"), Some("click btn \"Say \\\"hi\\\"\"".into()));
        // Already by name, or with no target: kept as written.
        assert_eq!(
            keep("click \"New Note\""),
            Some("click \"New Note\"".into())
        );
        assert_eq!(keep("open \"Safari\""), Some("open \"Safari\"".into()));
        assert_eq!(keep("key cmd+l"), Some("key cmd+l".into()));
        assert_eq!(keep("done \"ok\""), Some("done \"ok\"".into()));
        // What was written reads back as the same action on the element with that name.
        assert!(matches!(
            parse("click btn \"Say \\\"hi\\\"\""),
            Action::Click { target: Target::Label { text, .. }, .. } if text == "Say \"hi\""
        ));
    }

    #[test]
    fn what_cannot_be_named_is_not_kept() {
        let s = snap(vec![
            el(1, Role::Button, "Delete"),
            el(2, Role::Button, "Delete"),
            el(3, Role::Image, ""),
        ]);
        let keep = |line: &str| portable(line, &parse(line), &s);
        assert_eq!(keep("click 1"), None, "two things have that name");
        assert_eq!(keep("click 3"), None, "it has no name");
        assert_eq!(keep("click 9"), None, "it is not on the screen");
        assert_eq!(keep("click @400,300"), None);
        assert_eq!(keep("click img@40,30"), None);
        assert_eq!(keep("look"), None);
        assert_eq!(keep("ask \"which one?\""), None);
    }

    #[test]
    fn only_steps_that_do_not_depend_on_the_screen_can_run_from_any_screen() {
        let s = snap(vec![
            el(1, Role::Button, "New Note"),
            el(2, Role::Row, "Ideas"),
        ]);
        let steps = |lines: &[&str]| lines.iter().map(|l| parse(l)).collect::<Vec<_>>();

        let web = steps(&[
            "open \"Safari\"",
            "key cmd+l",
            "type \"learn.example.edu\" enter",
            "click \"Courses\"",
            "done \"ok\"",
        ]);
        assert_eq!(launch_len(&web, &s, false), 3);
        // The reply may have depended on a picture: only the opening counts.
        assert_eq!(launch_len(&web, &s, true), 1);
        // It does not begin by opening something: nothing is known about where it starts.
        assert_eq!(
            launch_len(&steps(&["key cmd+n", "type \"x\""]), &s, false),
            0
        );
        assert_eq!(launch_len(&steps(&["click \"New Note\""]), &s, false), 0);
        // Words that were on the screen were read off it.
        let copy = steps(&["open \"Notes\"", "type \"Ideas\""]);
        assert_eq!(launch_len(&copy, &s, false), 1);
        assert_eq!(launch_len(&[], &s, false), 0);
    }

    #[test]
    fn a_habit_runs_whole_on_its_own_screen_and_only_its_start_elsewhere() {
        let h = Habit {
            key: "open the course page".into(),
            lines: vec![
                "url \"https://learn.example.edu\"".into(),
                "click \"Courses\"".into(),
            ],
            launch: 1,
            screen: 42,
            uses: 0,
        };
        assert_eq!(h.lines_for(42).len(), 2);
        assert_eq!(h.lines_for(43), &h.lines[..1]);
        assert_eq!(h.lines_for(0), &h.lines[..1]);
        // Learned from a reply that may have depended on a picture: never whole.
        let h = Habit { screen: 0, ..h };
        assert_eq!(h.lines_for(0).len(), 1);
    }

    #[test]
    fn the_store_keeps_one_habit_per_request() {
        let store = MemoryHabits::new();
        let habit = |uses| Habit {
            key: "open safari".into(),
            lines: vec!["open \"Safari\"".into()],
            launch: 1,
            screen: 7,
            uses,
        };
        store.save(habit(0));
        store.save(habit(3));
        assert_eq!(store.all().len(), 1);
        assert_eq!(store.find("open safari").unwrap().uses, 3);
        store.forget("open safari");
        assert!(store.find("open safari").is_none());
    }
}
