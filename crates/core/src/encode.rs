// Turns accessibility snapshots into the compact text a model reads. The first observation is
// the full listing; later ones are deltas (what appeared, changed, vanished), so the model reads
// only what is new and the request stays small and fast.
// Invariants: deterministic (same snapshots in, same text out); never emits the value of a
// secure field; coordinates are view coordinates (desktop minus the display origin).

use std::collections::HashMap;
use std::fmt::Write;

use crate::types::{Element, ElementId, Flags, Os, Point, Snapshot};

const LABEL_MAX: usize = 72;
const VALUE_MAX: usize = 96;
/// A position change smaller than this is not worth telling the model about.
const MOVE_TOLERANCE: i32 = 6;
/// When more than this share of the listing changed, a full listing is clearer than a delta.
const FULL_THRESHOLD: f32 = 0.5;

/// What kind of observation was produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObsKind {
    Full,
    Delta,
    Same,
}

pub struct Observation {
    pub text: String,
    pub kind: ObsKind,
}

struct Seen {
    /// The element's line without its position.
    body: String,
    pos: Point,
}

pub struct Encoder {
    os: Os,
    seen: HashMap<ElementId, Seen>,
    app: String,
    window: String,
    primed: bool,
}

impl Encoder {
    pub fn new(os: Os) -> Self {
        Self {
            os,
            seen: HashMap::new(),
            app: String::new(),
            window: String::new(),
            primed: false,
        }
    }

    /// Forget what the model has been told, so the next observation is a full listing.
    pub fn reset(&mut self) {
        self.seen.clear();
        self.primed = false;
    }

    /// Encode `snap` relative to what was encoded before.
    pub fn observe(&mut self, snap: &Snapshot) -> Observation {
        let origin = Point::new(snap.screen.x, snap.screen.y);
        let mut now: HashMap<ElementId, Seen> = HashMap::with_capacity(snap.elements.len());
        let mut added: Vec<&Element> = Vec::new();
        let mut changed: Vec<&Element> = Vec::new();
        for e in &snap.elements {
            let body = body(e);
            let pos = view_pos(e, origin);
            match self.seen.get(&e.id) {
                None => added.push(e),
                Some(old) => {
                    if old.body != body
                        || (old.pos.x - pos.x).abs() > MOVE_TOLERANCE
                        || (old.pos.y - pos.y).abs() > MOVE_TOLERANCE
                    {
                        changed.push(e);
                    }
                }
            }
            now.insert(e.id, Seen { body, pos });
        }
        let mut removed: Vec<ElementId> = self
            .seen
            .keys()
            .copied()
            .filter(|id| !now.contains_key(id))
            .collect();
        removed.sort_unstable();

        let window_changed = self.app != snap.app || self.window != snap.window;
        let churn = added.len() + changed.len() + removed.len();
        let total = snap.elements.len().max(1);
        let kind = if !self.primed || (window_changed && self.app != snap.app) {
            ObsKind::Full
        } else if churn == 0 && !window_changed {
            ObsKind::Same
        } else if churn as f32 > total as f32 * FULL_THRESHOLD {
            ObsKind::Full
        } else {
            ObsKind::Delta
        };

        let mut text = String::with_capacity(64 + snap.elements.len() * 48);
        let _ = write!(
            text,
            "@screen seq={} os={} app={} win={} view={}x{}",
            snap.seq,
            self.os.code(),
            quote(&snap.app, 40),
            quote(&snap.window, 60),
            snap.screen.w,
            snap.screen.h
        );
        if let Some(f) = snap.focused {
            let _ = write!(text, " focus={f}");
        }
        if snap.truncated {
            text.push_str(" more=yes");
        }
        match kind {
            ObsKind::Full => {
                text.push_str(" full\n");
                for e in &snap.elements {
                    line(&mut text, e, origin);
                    text.push('\n');
                }
            }
            ObsKind::Delta => {
                text.push_str(" delta\n");
                for e in added {
                    text.push_str("+ ");
                    line(&mut text, e, origin);
                    text.push('\n');
                }
                for e in changed {
                    text.push_str("~ ");
                    line(&mut text, e, origin);
                    text.push('\n');
                }
                if !removed.is_empty() {
                    text.push('-');
                    for id in &removed {
                        let _ = write!(text, " {id}");
                    }
                    text.push('\n');
                }
            }
            ObsKind::Same => text.push_str(" same\n"),
        }

        self.seen = now;
        self.app = snap.app.clone();
        self.window = snap.window.clone();
        self.primed = true;
        Observation { text, kind }
    }
}

/// Encode a snapshot in full, without any history.
pub fn full(os: Os, snap: &Snapshot) -> String {
    Encoder::new(os).observe(snap).text
}

fn view_pos(e: &Element, origin: Point) -> Point {
    let c = e.rect.center();
    Point::new(c.x - origin.x, c.y - origin.y)
}

fn line(out: &mut String, e: &Element, origin: Point) {
    let p = view_pos(e, origin);
    let _ = write!(out, "{} {} @{},{}", e.id, body(e), p.x, p.y);
}

/// Everything about an element except its id and position.
fn body(e: &Element) -> String {
    let mut s = String::with_capacity(32);
    s.push_str(e.role.code());
    s.push(' ');
    s.push_str(&quote(&e.label, LABEL_MAX));
    if !e.flags.has(Flags::SECURE) {
        if let Some(v) = &e.value {
            if !v.is_empty() && v != &e.label {
                s.push_str(" val=");
                s.push_str(&quote(v, VALUE_MAX));
            }
        }
    }
    for (bit, word) in [
        (Flags::DISABLED, " off"),
        (Flags::FOCUSED, " focus"),
        (Flags::SELECTED, " sel"),
        (Flags::CHECKED, " on"),
        (Flags::EXPANDED, " open"),
        (Flags::SECURE, " secure"),
    ] {
        if e.flags.has(bit) {
            s.push_str(word);
        }
    }
    s
}

/// Quote text for one line: collapse whitespace, replace double quotes, cut to `max` characters.
pub fn quote(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max) + 2);
    out.push('"');
    let mut n = 0;
    let mut last_space = true;
    for c in s.chars() {
        let c = match c {
            '"' => '\'',
            c if c.is_whitespace() || c.is_control() => ' ',
            c => c,
        };
        if c == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        if n >= max {
            while out.ends_with(' ') {
                out.pop();
            }
            out.push('\u{2026}');
            break;
        }
        out.push(c);
        n += 1;
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Rect, Role};

    fn el(id: u32, role: Role, label: &str, x: i32, y: i32) -> Element {
        Element {
            id,
            role,
            label: label.into(),
            value: None,
            rect: Rect::new(x, y, 20, 10),
            flags: Flags::default(),
            depth: 1,
        }
    }

    fn snap(seq: u64, els: Vec<Element>) -> Snapshot {
        Snapshot {
            seq,
            app: "Notes".into(),
            window: "All Notes".into(),
            screen: Rect::new(0, 0, 1512, 982),
            scale: 2.0,
            elements: els,
            ..Default::default()
        }
    }

    #[test]
    fn first_is_full_then_delta_then_same() {
        let mut enc = Encoder::new(Os::MacOs);
        let a = snap(
            1,
            vec![
                el(1, Role::Button, "New", 10, 10),
                el(2, Role::TextField, "Search", 100, 10),
                el(3, Role::Text, "Hello", 10, 60),
            ],
        );
        let o = enc.observe(&a);
        assert_eq!(o.kind, ObsKind::Full);
        assert_eq!(
            o.text,
            "@screen seq=1 os=macos app=\"Notes\" win=\"All Notes\" view=1512x982 full\n1 btn \"New\" @20,15\n2 field \"Search\" @110,15\n3 text \"Hello\" @20,65\n"
        );

        let mut b = snap(
            2,
            vec![
                el(1, Role::Button, "New", 10, 10),
                el(2, Role::TextField, "Search", 100, 10),
                el(4, Role::Button, "Delete", 200, 10),
            ],
        );
        b.elements[1].value = Some("cats".into());
        b.elements[1].flags = Flags::default().with(Flags::FOCUSED);
        b.focused = Some(2);
        // Three of three lines differ here, so make the listing bigger to stay under the threshold.
        for i in 10..20 {
            b.elements
                .push(el(i, Role::Row, "row", 10, 100 + i as i32 * 12));
        }
        let mut a2 = a.clone();
        for i in 10..20 {
            a2.elements
                .push(el(i, Role::Row, "row", 10, 100 + i as i32 * 12));
        }
        let mut enc = Encoder::new(Os::MacOs);
        enc.observe(&a2);
        let o = enc.observe(&b);
        assert_eq!(o.kind, ObsKind::Delta);
        assert_eq!(
            o.text,
            "@screen seq=2 os=macos app=\"Notes\" win=\"All Notes\" view=1512x982 focus=2 delta\n+ 4 btn \"Delete\" @210,15\n~ 2 field \"Search\" val=\"cats\" focus @110,15\n- 3\n"
        );

        let mut c = b.clone();
        c.seq = 3;
        let o = enc.observe(&c);
        assert_eq!(o.kind, ObsKind::Same);
        assert!(o.text.ends_with(" same\n"));
    }

    #[test]
    fn secure_values_never_leave() {
        let mut e = el(1, Role::TextField, "Password", 0, 0);
        e.flags = Flags::default().with(Flags::SECURE);
        e.value = Some("hunter2".into());
        let text = full(Os::MacOs, &snap(1, vec![e]));
        assert!(!text.contains("hunter2"));
        assert!(text.contains("secure"));
    }

    #[test]
    fn small_moves_are_ignored_and_big_change_goes_full() {
        let mut enc = Encoder::new(Os::MacOs);
        let a = snap(
            1,
            (0..10)
                .map(|i| el(i, Role::Row, "r", 0, i as i32 * 20))
                .collect(),
        );
        enc.observe(&a);
        let b = snap(
            2,
            (0..10)
                .map(|i| el(i, Role::Row, "r", 3, i as i32 * 20 + 2))
                .collect(),
        );
        assert_eq!(enc.observe(&b).kind, ObsKind::Same);
        let c = snap(
            3,
            (0..10)
                .map(|i| el(i, Role::Row, "r", 0, i as i32 * 20 + 200))
                .collect(),
        );
        assert_eq!(enc.observe(&c).kind, ObsKind::Full);
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("a \"b\"\n c", 50), "\"a 'b' c\"");
        assert_eq!(quote("abcdefghij", 4), "\"abcd\u{2026}\"");
        assert_eq!(quote("  spaced   out  ", 50), "\"spaced out\"");
    }

    #[test]
    fn view_coordinates_are_relative_to_the_display() {
        let mut s = snap(1, vec![el(1, Role::Button, "B", 1600, -500)]);
        s.screen = Rect::new(1512, -600, 1920, 1080);
        let text = full(Os::MacOs, &s);
        assert!(text.contains("@98,105"), "{text}");
    }
}
