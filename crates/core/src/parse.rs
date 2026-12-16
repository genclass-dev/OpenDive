// Streaming parser for the action language. Text arrives in arbitrary pieces from the model;
// every completed line becomes an action immediately, so the first action can run while the
// model is still writing the rest.
// Invariants: never panics on any input; a malformed line is reported, not dropped silently.

use crate::action::{Action, ScrollDir, Target};
use crate::types::{Key, Mods, MouseButton, Point, Role};

/// One completed line of model output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Action {
        text: String,
        action: Action,
    },
    /// A `#` note from the model: shown in the transcript, never executed.
    Note(String),
    /// A line that is not valid action language.
    Invalid {
        text: String,
        reason: String,
    },
}

#[derive(Default)]
pub struct ActionParser {
    buf: String,
    in_fence: bool,
}

impl ActionParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a piece of model output; returns every line it completed.
    pub fn push(&mut self, chunk: &str) -> Vec<Line> {
        let mut out = Vec::new();
        self.buf.push_str(chunk);
        while let Some(nl) = self.buf.find('\n') {
            let raw: String = self.buf.drain(..=nl).collect();
            self.line(raw.trim_end_matches(['\n', '\r']), &mut out);
        }
        out
    }

    /// The stream ended: flush the last line even without a newline.
    pub fn finish(&mut self) -> Vec<Line> {
        let mut out = Vec::new();
        let rest = std::mem::take(&mut self.buf);
        self.line(&rest, &mut out);
        out
    }

    fn line(&mut self, raw: &str, out: &mut Vec<Line>) {
        let mut s = raw.trim();
        if s.is_empty() {
            return;
        }
        if s.starts_with("```") {
            self.in_fence = !self.in_fence;
            return;
        }
        // Tolerate list markers some models add: "- click 3", "* click 3", "1. click 3".
        if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
            s = rest.trim_start();
        } else if let Some(dot) = s.find(". ") {
            if dot <= 3 && s[..dot].chars().all(|c| c.is_ascii_digit()) {
                s = s[dot + 2..].trim_start();
            }
        }
        if let Some(note) = s.strip_prefix('#').or_else(|| s.strip_prefix("//")) {
            out.push(Line::Note(note.trim().to_string()));
            return;
        }
        match parse_line(s) {
            Ok(action) => out.push(Line::Action {
                text: s.to_string(),
                action,
            }),
            Err(reason) => out.push(Line::Invalid {
                text: s.to_string(),
                reason,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Str(String),
    Num(i64),
    At(i32, i32),
    Img(i32, i32),
    Nth(u32),
    Arrow,
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '"' || c == '\u{201c}' {
            let close = if c == '"' { '"' } else { '\u{201d}' };
            let mut v = String::new();
            i += 1;
            let mut closed = false;
            while i < cs.len() {
                let d = cs[i];
                if d == '\\' && i + 1 < cs.len() {
                    i += 1;
                    match cs[i] {
                        'n' => v.push('\n'),
                        't' => v.push('\t'),
                        other => v.push(other),
                    }
                } else if d == close || (close == '\u{201d}' && d == '"') {
                    closed = true;
                    i += 1;
                    break;
                } else {
                    v.push(d);
                }
                i += 1;
            }
            if !closed {
                return Err("unterminated string".into());
            }
            toks.push(Tok::Str(v));
            continue;
        }
        if c == '-' && i + 1 < cs.len() && cs[i + 1] == '>' {
            toks.push(Tok::Arrow);
            i += 2;
            continue;
        }
        let start = i;
        while i < cs.len() && !cs[i].is_whitespace() && cs[i] != '"' {
            i += 1;
        }
        let w: String = cs[start..i].iter().collect();
        if let Some(rest) = w.strip_prefix("img@") {
            let (x, y) = rest
                .split_once(',')
                .ok_or_else(|| format!("bad position {w}"))?;
            let x: i32 = x.trim().parse().map_err(|_| format!("bad position {w}"))?;
            let y: i32 = y.trim().parse().map_err(|_| format!("bad position {w}"))?;
            toks.push(Tok::Img(x, y));
        } else if let Some(rest) = w.strip_prefix('@') {
            let (x, y) = rest
                .split_once(',')
                .ok_or_else(|| format!("bad position {w}"))?;
            let x: i32 = x.trim().parse().map_err(|_| format!("bad position {w}"))?;
            let y: i32 = y.trim().parse().map_err(|_| format!("bad position {w}"))?;
            toks.push(Tok::At(x, y));
        } else if let Some(rest) = w.strip_prefix('#') {
            let n: u32 = rest.parse().map_err(|_| format!("bad match number {w}"))?;
            toks.push(Tok::Nth(n.max(1)));
        } else if let Ok(n) = w.parse::<i64>() {
            toks.push(Tok::Num(n));
        } else if w == "\u{2192}" {
            toks.push(Tok::Arrow);
        } else {
            toks.push(Tok::Word(w));
        }
    }
    Ok(toks)
}

struct Cur {
    toks: Vec<Tok>,
    pos: usize,
}

impl Cur {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }
    fn done(&self) -> bool {
        self.pos >= self.toks.len()
    }
    fn word_is(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w))
    }
    fn str(&mut self) -> Option<String> {
        if let Some(Tok::Str(_)) = self.peek() {
            if let Some(Tok::Str(s)) = self.next() {
                return Some(s);
            }
        }
        None
    }
    fn num(&mut self) -> Option<i64> {
        if let Some(Tok::Num(n)) = self.peek() {
            let n = *n;
            self.pos += 1;
            return Some(n);
        }
        None
    }

    /// A target: `12`, `"Save"`, `btn "Save"`, `"Save" #2`, `@400,300`.
    fn target(&mut self) -> Result<Target, String> {
        match self.peek().cloned() {
            Some(Tok::Num(n)) if n >= 0 => {
                self.pos += 1;
                Ok(Target::Id(n as u32))
            }
            Some(Tok::At(x, y)) => {
                self.pos += 1;
                Ok(Target::At(Point::new(x, y)))
            }
            Some(Tok::Img(x, y)) => {
                self.pos += 1;
                Ok(Target::Image(Point::new(x, y)))
            }
            Some(Tok::Str(text)) => {
                self.pos += 1;
                Ok(Target::Label {
                    role: None,
                    text,
                    nth: self.nth(),
                })
            }
            Some(Tok::Word(w)) => {
                let role = Role::from_code(&w.to_ascii_lowercase())
                    .ok_or_else(|| format!("expected a target, found {w}"))?;
                self.pos += 1;
                match self.next() {
                    Some(Tok::Str(text)) => Ok(Target::Label {
                        role: Some(role),
                        text,
                        nth: self.nth(),
                    }),
                    _ => Err(format!("expected a quoted name after {w}")),
                }
            }
            _ => Err("expected a target (an id, a quoted name, or @x,y)".into()),
        }
    }

    fn nth(&mut self) -> u32 {
        if let Some(Tok::Nth(n)) = self.peek() {
            let n = *n;
            self.pos += 1;
            n
        } else {
            1
        }
    }

    fn has_target(&self) -> bool {
        match self.peek() {
            Some(Tok::Num(_)) | Some(Tok::At(..)) | Some(Tok::Img(..)) | Some(Tok::Str(_)) => true,
            Some(Tok::Word(w)) => Role::from_code(&w.to_ascii_lowercase()).is_some(),
            _ => false,
        }
    }
}

/// Parse `cmd+shift+t`, `enter`, `ctrl+c`, `f5`, `a`.
pub fn parse_combo(s: &str) -> Result<(Key, Mods), String> {
    let mut mods = Mods::NONE;
    let mut key = None;
    let lower = s.to_ascii_lowercase();
    // "+" on its own (as in "cmd++") means the plus key.
    let parts: Vec<&str> = if lower == "+" {
        vec!["+"]
    } else {
        lower.split('+').collect()
    };
    let mut i = 0;
    while i < parts.len() {
        let mut p = parts[i];
        if p.is_empty() {
            // An empty piece comes from "++": the plus key itself.
            p = "+";
            if i + 1 < parts.len() && parts[i + 1].is_empty() {
                i += 1;
            }
        }
        match p {
            "cmd" | "command" | "meta" | "win" | "super" => mods = mods.with(Mods::META),
            "ctrl" | "control" => mods = mods.with(Mods::CTRL),
            "alt" | "opt" | "option" => mods = mods.with(Mods::ALT),
            "shift" => mods = mods.with(Mods::SHIFT),
            other => {
                if key.is_some() {
                    return Err(format!("more than one key in {s}"));
                }
                key = Some(named_key(other).ok_or_else(|| format!("unknown key {other}"))?);
            }
        }
        i += 1;
    }
    key.map(|k| (k, mods))
        .ok_or_else(|| format!("no key in {s}"))
}

fn named_key(s: &str) -> Option<Key> {
    Some(match s {
        "enter" | "return" => Key::Enter,
        "tab" => Key::Tab,
        "esc" | "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "space" => Key::Space,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        _ => {
            if let Some(n) = s.strip_prefix('f') {
                if let Ok(n) = n.parse::<u8>() {
                    if (1..=24).contains(&n) {
                        return Some(Key::F(n));
                    }
                }
            }
            let mut cs = s.chars();
            let c = cs.next()?;
            if cs.next().is_some() {
                return None;
            }
            Key::Char(c)
        }
    })
}

fn parse_line(s: &str) -> Result<Action, String> {
    let toks = lex(s)?;
    let mut c = Cur { toks, pos: 0 };
    let verb = match c.next() {
        Some(Tok::Word(w)) => w.to_ascii_lowercase(),
        _ => return Err("a line must start with an action word".into()),
    };
    let action = match verb.as_str() {
        "click" | "dclick" | "tclick" | "rclick" | "mclick" => {
            let target = c.target()?;
            let mut mods = Mods::NONE;
            // Optional held modifiers: `click 12 shift`, `click 12 cmd+shift`.
            if let Some(Tok::Word(w)) = c.peek().cloned() {
                for p in w.to_ascii_lowercase().split('+') {
                    mods = match p {
                        "cmd" | "command" | "meta" | "win" => mods.with(Mods::META),
                        "ctrl" | "control" => mods.with(Mods::CTRL),
                        "alt" | "opt" | "option" => mods.with(Mods::ALT),
                        "shift" => mods.with(Mods::SHIFT),
                        _ => return Err(format!("unknown modifier {p}")),
                    };
                }
                c.pos += 1;
            }
            let (button, count) = match verb.as_str() {
                "dclick" => (MouseButton::Left, 2),
                "tclick" => (MouseButton::Left, 3),
                "rclick" => (MouseButton::Right, 1),
                "mclick" => (MouseButton::Middle, 1),
                _ => (MouseButton::Left, 1),
            };
            Action::Click {
                target,
                button,
                count,
                mods,
            }
        }
        "hover" => Action::Hover {
            target: c.target()?,
        },
        "type" => {
            // `type "text"`, `type 17 "text"`, `type field "Name" "text"`, optional `enter`.
            let mut target = None;
            let text;
            if let Some(Tok::Str(_)) = c.peek() {
                let first = c.str().unwrap_or_default();
                if let Some(Tok::Str(_)) = c.peek() {
                    // Two strings: the first names the target.
                    target = Some(Target::Label {
                        role: None,
                        text: first,
                        nth: 1,
                    });
                    text = c.str().unwrap_or_default();
                } else if let Some(Tok::Nth(n)) = c.peek().cloned() {
                    c.pos += 1;
                    target = Some(Target::Label {
                        role: None,
                        text: first,
                        nth: n,
                    });
                    text = c.str().ok_or("expected the text to type")?;
                } else {
                    text = first;
                }
            } else {
                target = Some(c.target()?);
                text = c.str().ok_or("expected the text to type in quotes")?;
            }
            let enter = c.word_is("enter") || c.word_is("return");
            if enter {
                c.pos += 1;
            }
            Action::Type {
                target,
                text,
                enter,
            }
        }
        "key" | "press" => {
            let combo = match c.next() {
                Some(Tok::Word(w)) => w,
                Some(Tok::Num(n)) => n.to_string(),
                Some(Tok::Str(s)) => s,
                _ => return Err("expected a key such as enter or cmd+s".into()),
            };
            let (key, mods) = parse_combo(&combo)?;
            let mut times = 1u8;
            if let Some(Tok::Word(w)) = c.peek().cloned() {
                if let Some(n) = w.strip_prefix('x').and_then(|n| n.parse::<u8>().ok()) {
                    times = n.clamp(1, 50);
                    c.pos += 1;
                }
            }
            Action::Key { key, mods, times }
        }
        "scroll" => {
            let target = if c.has_target() && !is_dir(c.peek()) {
                Some(c.target()?)
            } else {
                None
            };
            let dir = match c.next() {
                Some(Tok::Word(w)) => match w.to_ascii_lowercase().as_str() {
                    "up" => ScrollDir::Up,
                    "down" => ScrollDir::Down,
                    "left" => ScrollDir::Left,
                    "right" => ScrollDir::Right,
                    other => return Err(format!("unknown scroll direction {other}")),
                },
                _ => return Err("expected up, down, left or right".into()),
            };
            let lines = c.num().unwrap_or(5).clamp(1, 200) as u16;
            Action::Scroll { target, dir, lines }
        }
        "drag" => {
            let from = c.target()?;
            match c.next() {
                Some(Tok::Arrow) => {}
                Some(Tok::Word(w)) if w.eq_ignore_ascii_case("to") => {}
                _ => return Err("expected -> between the two drag targets".into()),
            }
            Action::Drag {
                from,
                to: c.target()?,
            }
        }
        "open" | "launch" => Action::Open {
            app: c.str().ok_or("expected an app name in quotes")?,
        },
        "url" | "goto" => Action::Url {
            url: c.str().ok_or("expected an address in quotes")?,
        },
        "app" | "miniapp" => Action::App {
            request: c
                .str()
                .filter(|r| !r.trim().is_empty())
                .ok_or("expected what the mini app should do, in quotes")?,
        },
        "wait" => Action::Wait {
            ms: c.num().unwrap_or(300).clamp(0, 30_000) as u32,
        },
        "waitfor" => {
            let text = c.str().ok_or("expected text in quotes")?;
            let timeout_ms = c.num().unwrap_or(5_000).clamp(100, 60_000) as u32;
            Action::WaitFor { text, timeout_ms }
        }
        "look" => Action::Look,
        "say" => Action::Say {
            text: c.str().ok_or("expected text in quotes")?,
        },
        "mark" => {
            let target = c.target()?;
            Action::Mark {
                target,
                label: c.str(),
            }
        }
        "ask" => Action::Ask {
            question: c.str().ok_or("expected a question in quotes")?,
        },
        "confirm" => Action::Confirm {
            prompt: c.str().ok_or("expected a prompt in quotes")?,
        },
        "done" => Action::Done {
            summary: c.str().unwrap_or_default(),
        },
        other => return Err(format!("unknown action {other}")),
    };
    if !c.done() {
        return Err("unexpected text after the action".into());
    }
    Ok(action)
}

fn is_dir(t: Option<&Tok>) -> bool {
    matches!(t, Some(Tok::Word(w)) if matches!(w.to_ascii_lowercase().as_str(), "up" | "down" | "left" | "right"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(s: &str) -> Action {
        let mut p = ActionParser::new();
        let mut lines = p.push(s);
        lines.extend(p.finish());
        match lines.into_iter().next() {
            Some(Line::Action { action, .. }) => action,
            other => panic!("not an action: {other:?}"),
        }
    }

    #[test]
    fn a_mini_app_is_asked_for_in_words() {
        assert_eq!(
            one("app \"Say do your work when I look away\""),
            Action::App {
                request: "Say do your work when I look away".into()
            }
        );
        let mut p = ActionParser::new();
        let mut lines = p.push("app \"\"\n");
        lines.extend(p.finish());
        assert!(
            !matches!(lines.first(), Some(Line::Action { .. })),
            "an app with no wish is not an action: {lines:?}"
        );
    }

    #[test]
    fn clicks() {
        assert_eq!(
            one("click 12"),
            Action::Click {
                target: Target::Id(12),
                button: MouseButton::Left,
                count: 1,
                mods: Mods::NONE
            }
        );
        assert_eq!(
            one("dclick btn \"Save\" #2"),
            Action::Click {
                target: Target::Label {
                    role: Some(Role::Button),
                    text: "Save".into(),
                    nth: 2
                },
                button: MouseButton::Left,
                count: 2,
                mods: Mods::NONE
            }
        );
        assert_eq!(
            one("rclick @400,300"),
            Action::Click {
                target: Target::At(Point::new(400, 300)),
                button: MouseButton::Right,
                count: 1,
                mods: Mods::NONE
            }
        );
        assert_eq!(
            one("click 3 cmd+shift"),
            Action::Click {
                target: Target::Id(3),
                button: MouseButton::Left,
                count: 1,
                mods: Mods::NONE.with(Mods::META).with(Mods::SHIFT)
            }
        );
    }

    #[test]
    fn typing() {
        assert_eq!(
            one("type \"hello \\\"you\\\"\""),
            Action::Type {
                target: None,
                text: "hello \"you\"".into(),
                enter: false
            }
        );
        assert_eq!(
            one("type 17 \"a b\" enter"),
            Action::Type {
                target: Some(Target::Id(17)),
                text: "a b".into(),
                enter: true
            }
        );
        assert_eq!(
            one("type \"Search\" \"cats\""),
            Action::Type {
                target: Some(Target::Label {
                    role: None,
                    text: "Search".into(),
                    nth: 1
                }),
                text: "cats".into(),
                enter: false
            }
        );
        assert_eq!(
            one("type field \"To\" \"dana\""),
            Action::Type {
                target: Some(Target::Label {
                    role: Some(Role::TextField),
                    text: "To".into(),
                    nth: 1
                }),
                text: "dana".into(),
                enter: false
            }
        );
    }

    #[test]
    fn keys() {
        assert_eq!(
            one("key cmd+shift+t"),
            Action::Key {
                key: Key::Char('t'),
                mods: Mods::NONE.with(Mods::META).with(Mods::SHIFT),
                times: 1
            }
        );
        assert_eq!(
            one("key down x3"),
            Action::Key {
                key: Key::Down,
                mods: Mods::NONE,
                times: 3
            }
        );
        assert_eq!(
            one("key f5"),
            Action::Key {
                key: Key::F(5),
                mods: Mods::NONE,
                times: 1
            }
        );
        assert_eq!(
            one("key cmd++"),
            Action::Key {
                key: Key::Char('+'),
                mods: Mods::NONE.with(Mods::META),
                times: 1
            }
        );
        assert_eq!(
            one("key 1"),
            Action::Key {
                key: Key::Char('1'),
                mods: Mods::NONE,
                times: 1
            }
        );
    }

    #[test]
    fn others() {
        assert_eq!(
            one("scroll down 3"),
            Action::Scroll {
                target: None,
                dir: ScrollDir::Down,
                lines: 3
            }
        );
        assert_eq!(
            one("scroll 9 up"),
            Action::Scroll {
                target: Some(Target::Id(9)),
                dir: ScrollDir::Up,
                lines: 5
            }
        );
        assert_eq!(
            one("click img@640,400"),
            Action::Click {
                target: Target::Image(Point::new(640, 400)),
                button: MouseButton::Left,
                count: 1,
                mods: Mods::NONE
            }
        );
        assert_eq!(
            one("drag 4 -> @10,20"),
            Action::Drag {
                from: Target::Id(4),
                to: Target::At(Point::new(10, 20))
            }
        );
        assert_eq!(
            one("open \"Safari\""),
            Action::Open {
                app: "Safari".into()
            }
        );
        assert_eq!(
            one("done"),
            Action::Done {
                summary: String::new()
            }
        );
        assert_eq!(
            one("done \"all set\""),
            Action::Done {
                summary: "all set".into()
            }
        );
        assert_eq!(
            one("mark 5 \"click here\""),
            Action::Mark {
                target: Target::Id(5),
                label: Some("click here".into())
            }
        );
    }

    #[test]
    fn streaming_splits_anywhere() {
        let text =
            "# plan\nclick 1\ntype \"héllo wörld\" enter\n```\nkey enter\n```\n- done \"ok\"";
        for cut in 1..text.len() {
            if !text.is_char_boundary(cut) {
                continue;
            }
            let mut p = ActionParser::new();
            let mut lines = p.push(&text[..cut]);
            lines.extend(p.push(&text[cut..]));
            lines.extend(p.finish());
            assert_eq!(lines.len(), 5, "cut at {cut}: {lines:?}");
            assert!(matches!(lines[0], Line::Note(_)));
            assert!(matches!(
                lines[4],
                Line::Action {
                    action: Action::Done { .. },
                    ..
                }
            ));
        }
    }

    #[test]
    fn invalid_lines_are_reported() {
        let mut p = ActionParser::new();
        let lines = p.push("clack 3\nclick\ntype 4\nclick 3 extra words\n");
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().all(|l| matches!(l, Line::Invalid { .. })));
    }

    #[test]
    fn first_action_is_ready_before_the_reply_ends() {
        let mut p = ActionParser::new();
        assert!(p.push("click 4").is_empty());
        let got = p.push("2\ntype \"par");
        assert_eq!(got.len(), 1);
        assert!(matches!(
            &got[0],
            Line::Action {
                action: Action::Click {
                    target: Target::Id(42),
                    ..
                },
                ..
            }
        ));
    }
}
