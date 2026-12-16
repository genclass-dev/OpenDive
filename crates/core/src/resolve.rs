// Resolves an action's target against the current snapshot: an id, a visible name, or a
// position becomes a point on the desktop (and the element, when there is one).
// Invariant: pure; the same snapshot and target always resolve the same way.

use crate::action::Target;
use crate::types::{Element, Point, Role, Snapshot};

#[derive(Clone, Debug)]
pub struct Resolved {
    /// Where to act, in desktop units.
    pub point: Point,
    /// The element, when the target named one.
    pub element: Option<Element>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Miss {
    /// Nothing matches right now; it may still appear.
    NotFound(String),
    /// Several elements match equally well and no match number was given.
    Ambiguous(String),
}

impl Miss {
    pub fn text(&self) -> &str {
        match self {
            Miss::NotFound(s) | Miss::Ambiguous(s) => s,
        }
    }
}

pub fn resolve(target: &Target, snap: &Snapshot) -> Result<Resolved, Miss> {
    match target {
        Target::Id(id) => match snap.get(*id) {
            Some(e) => Ok(Resolved {
                point: e.rect.center(),
                element: Some(e.clone()),
            }),
            None => Err(Miss::NotFound(format!("no element {id} on screen"))),
        },
        Target::At(p) => Ok(Resolved {
            point: Point::new(p.x + snap.screen.x, p.y + snap.screen.y),
            element: None,
        }),
        Target::Image(_) => Err(Miss::NotFound(
            "no screenshot to take that position from; use look first".into(),
        )),
        Target::Label { role, text, nth } => {
            let found = find_by_label(snap, *role, text);
            if found.is_empty() {
                return Err(Miss::NotFound(match role {
                    Some(r) => format!("no {} named \"{text}\" on screen", r.code()),
                    None => format!("nothing named \"{text}\" on screen"),
                }));
            }
            let pick = (*nth as usize).saturating_sub(1);
            match found.get(pick) {
                Some(e) => Ok(Resolved {
                    point: e.rect.center(),
                    element: Some((*e).clone()),
                }),
                None => Err(Miss::NotFound(format!(
                    "only {} match(es) for \"{text}\", asked for #{nth}",
                    found.len()
                ))),
            }
        }
    }
}

/// Elements matching a name, best matches first. Within the best quality tier, order is reading
/// order, so `#2` means the second one on screen.
pub fn find_by_label<'a>(snap: &'a Snapshot, role: Option<Role>, text: &str) -> Vec<&'a Element> {
    let want = normalise(text);
    if want.is_empty() {
        return Vec::new();
    }
    let mut best_rank = u8::MAX;
    let mut out: Vec<&Element> = Vec::new();
    for e in &snap.elements {
        if let Some(r) = role {
            if !role_matches(r, e.role) {
                continue;
            }
        }
        let Some(rank) = match_rank(e, &want, role.is_some()) else {
            continue;
        };
        if rank < best_rank {
            best_rank = rank;
            out.clear();
        }
        if rank == best_rank {
            out.push(e);
        }
    }
    out
}

/// Lower is better. `None` = no match.
fn match_rank(e: &Element, want: &str, role_given: bool) -> Option<u8> {
    let label = normalise(&e.label);
    let quality = if label == want {
        0
    } else if label.starts_with(want) {
        2
    } else if label.contains(want) {
        4
    } else if e.value.as_deref().map(normalise).is_some_and(|v| v == want) {
        5
    } else {
        return None;
    };
    // Prefer things a user can act on, and enabled ones, unless a role was asked for.
    let mut rank = quality;
    if !role_given && !e.role.interactive() {
        rank += 1;
    }
    if !e.enabled() {
        rank += 6;
    }
    Some(rank)
}

/// A requested role also accepts its close relatives, because apps label controls loosely.
fn role_matches(want: Role, have: Role) -> bool {
    if want == have {
        return true;
    }
    matches!(
        (want, have),
        (Role::TextField, Role::TextArea)
            | (Role::TextField, Role::ComboBox)
            | (Role::TextArea, Role::TextField)
            | (Role::MenuItem, Role::MenuBarItem)
            | (Role::MenuBarItem, Role::MenuItem)
            | (Role::Button, Role::Link)
            | (Role::Link, Role::Button)
            | (Role::Row, Role::Cell)
            | (Role::Cell, Role::Row)
            | (Role::Text, Role::Heading)
    )
}

fn normalise(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for c in s.chars() {
        // Menu items often end in an ellipsis; names are compared without it.
        if c == '\u{2026}' {
            continue;
        }
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            for l in c.to_lowercase() {
                out.push(l);
            }
            last_space = false;
        }
    }
    let trimmed = out.trim_end_matches(['.', ' ']).trim();
    trimmed.to_string()
}

/// True when an element whose name contains `text` is on screen.
pub fn text_on_screen(snap: &Snapshot, text: &str) -> bool {
    let want = normalise(text);
    !want.is_empty()
        && snap.elements.iter().any(|e| {
            normalise(&e.label).contains(&want)
                || e.value
                    .as_deref()
                    .is_some_and(|v| normalise(v).contains(&want))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Flags, Rect};

    fn el(id: u32, role: Role, label: &str) -> Element {
        Element {
            id,
            role,
            label: label.into(),
            value: None,
            rect: Rect::new(id as i32 * 10, 0, 10, 10),
            flags: Flags::default(),
            depth: 0,
        }
    }

    fn snap(els: Vec<Element>) -> Snapshot {
        Snapshot {
            screen: Rect::new(100, 50, 800, 600),
            elements: els,
            ..Default::default()
        }
    }

    #[test]
    fn by_id_and_position() {
        let s = snap(vec![el(7, Role::Button, "OK")]);
        assert_eq!(
            resolve(&Target::Id(7), &s).unwrap().point,
            Point::new(75, 5)
        );
        assert!(matches!(
            resolve(&Target::Id(8), &s),
            Err(Miss::NotFound(_))
        ));
        // Positions are view coordinates: the display origin is added back.
        assert_eq!(
            resolve(&Target::At(Point::new(10, 20)), &s).unwrap().point,
            Point::new(110, 70)
        );
    }

    #[test]
    fn exact_beats_prefix_beats_contains() {
        let s = snap(vec![
            el(1, Role::Button, "Save As…"),
            el(2, Role::Button, "Save"),
            el(3, Role::Text, "Auto Save is on"),
        ]);
        let t = Target::Label {
            role: None,
            text: "save".into(),
            nth: 1,
        };
        assert_eq!(resolve(&t, &s).unwrap().element.unwrap().id, 2);
        let t = Target::Label {
            role: None,
            text: "Save As".into(),
            nth: 1,
        };
        assert_eq!(resolve(&t, &s).unwrap().element.unwrap().id, 1);
    }

    #[test]
    fn interactive_and_enabled_are_preferred() {
        let mut off = el(1, Role::Button, "Send");
        off.flags = Flags::default().with(Flags::DISABLED);
        let s = snap(vec![
            off,
            el(2, Role::Text, "Send"),
            el(3, Role::Button, "Send"),
        ]);
        let t = Target::Label {
            role: None,
            text: "Send".into(),
            nth: 1,
        };
        assert_eq!(resolve(&t, &s).unwrap().element.unwrap().id, 3);
    }

    #[test]
    fn nth_and_roles() {
        let s = snap(vec![
            el(1, Role::Link, "More"),
            el(2, Role::Button, "More"),
            el(3, Role::TextArea, "Body"),
        ]);
        let t = Target::Label {
            role: None,
            text: "More".into(),
            nth: 2,
        };
        assert_eq!(resolve(&t, &s).unwrap().element.unwrap().id, 2);
        let t = Target::Label {
            role: Some(Role::TextField),
            text: "Body".into(),
            nth: 1,
        };
        assert_eq!(resolve(&t, &s).unwrap().element.unwrap().id, 3);
        let t = Target::Label {
            role: None,
            text: "More".into(),
            nth: 3,
        };
        assert!(resolve(&t, &s).is_err());
        assert!(text_on_screen(&s, "bod"));
        assert!(!text_on_screen(&s, "nothing"));
    }
}
