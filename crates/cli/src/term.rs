// Terminal output: colours when stdout is a terminal, plain text otherwise.

use std::io::IsTerminal;

use opendive_core::engine::{EngineEvent, Outcome, Status, TurnTiming, Who};
use opendive_core::overlay::Phase;

#[derive(Clone, Copy)]
pub struct Ui {
    pub color: bool,
    pub json: bool,
    pub timing: bool,
}

impl Ui {
    pub fn new(json: bool, timing: bool) -> Self {
        Self {
            color: std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
            json,
            timing,
        }
    }

    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    pub fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    pub fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
    pub fn green(&self, s: &str) -> String {
        self.paint("32", s)
    }
    pub fn red(&self, s: &str) -> String {
        self.paint("31", s)
    }
    pub fn amber(&self, s: &str) -> String {
        self.paint("33", s)
    }
    pub fn accent(&self, s: &str) -> String {
        self.paint("36", s)
    }

    pub fn ok(&self) -> String {
        self.green("✓")
    }
    pub fn bad(&self) -> String {
        self.red("✗")
    }

    /// Print one engine event. Returns whether a review prompt is now waiting for an answer.
    pub fn event(&self, ev: &EngineEvent, reviewing: bool) -> bool {
        if self.json {
            if let Ok(line) = serde_json::to_string(ev) {
                println!("{line}");
            }
            return match ev {
                EngineEvent::Review { .. } => true,
                EngineEvent::Action { .. } => false,
                EngineEvent::Phase(p) => reviewing && *p == Phase::Review,
                _ => reviewing,
            };
        }
        match ev {
            EngineEvent::Phase(p) => reviewing && *p == Phase::Review,
            EngineEvent::Say { who: Who::User, .. } => reviewing,
            EngineEvent::Say {
                who: Who::Agent,
                text,
            } => {
                println!("  {} {}", self.accent("◆"), text);
                reviewing
            }
            EngineEvent::Say {
                who: Who::System,
                text,
            } => {
                println!("  {} {}", self.amber("!"), self.amber(text));
                reviewing
            }
            EngineEvent::Note(n) => {
                println!("  {}", self.dim(&format!("# {n}")));
                reviewing
            }
            EngineEvent::Action {
                line,
                ok,
                detail,
                ms,
            } => {
                if *ok {
                    let pad = 58usize.saturating_sub(line.chars().count());
                    println!(
                        "  {} {}{} {}",
                        self.ok(),
                        line,
                        " ".repeat(pad),
                        self.dim(&format!("{ms:>5} ms"))
                    );
                } else {
                    println!(
                        "  {} {} {}",
                        self.bad(),
                        line,
                        self.dim(&format!("({detail})"))
                    );
                }
                false
            }
            EngineEvent::Review { prompt, seconds } => {
                let auto = if *seconds > 0 {
                    format!(" (goes ahead in {seconds} s)")
                } else {
                    String::new()
                };
                println!(
                    "  {} {}  {}",
                    self.amber("?"),
                    self.bold(prompt),
                    self.dim(&format!("Enter = yes, n = no{auto}"))
                );
                true
            }
            EngineEvent::Turn(t) => {
                if self.timing {
                    println!("  {}", self.dim(&turn_line(t)));
                }
                reviewing
            }
            EngineEvent::Finished(_) => reviewing,
        }
    }

    pub fn outcome(&self, o: &Outcome) {
        if self.json {
            return;
        }
        let stats = format!(
            "{} · {} turn{} · {} action{}",
            ms(o.total_ms as f32),
            o.turns,
            plural(o.turns),
            o.actions,
            plural(o.actions)
        );
        match o.status {
            Status::Done => println!("{} Done in {}", self.ok(), stats),
            Status::Stopped => println!("{} Stopped after {}", self.amber("■"), stats),
            Status::OutOfTurns => println!("{} Ran out of turns after {}", self.bad(), stats),
            Status::Failed => println!(
                "{} Failed after {}: {}",
                self.bad(),
                stats,
                with_flags(&o.summary)
            ),
        }
    }
}

fn plural(n: u32) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// A message from the model library, with the flag of this program named before the
/// environment variable the library speaks of: `--model NAME` for `OPENDIVE_MODEL`.
pub fn with_flags(message: &str) -> String {
    // The lower-case form first: its replacement holds "set OPENDIVE_MODEL" again, which the
    // second pass (capital S) does not match.
    message
        .replace(
            "set OPENDIVE_MODEL",
            "pass --model NAME (or set OPENDIVE_MODEL)",
        )
        .replace(
            "Set OPENDIVE_MODEL",
            "Pass --model NAME (or set OPENDIVE_MODEL)",
        )
}

/// A duration in the unit a person reads fastest.
pub fn ms(v: f32) -> String {
    if v >= 10_000.0 {
        format!("{:.0} s", v / 1000.0)
    } else if v >= 1000.0 {
        format!("{:.1} s", v / 1000.0)
    } else if v >= 10.0 {
        format!("{v:.0} ms")
    } else {
        format!("{v:.1} ms")
    }
}

pub fn turn_line(t: &TurnTiming) -> String {
    let cached = if t.cached_input_tokens > 0 {
        format!(" ({} cached)", t.cached_input_tokens)
    } else {
        String::new()
    };
    format!(
        "turn {}: read screen {} + encode {} ({} {} chars) · first text {} · first action {} · {} action{} in {} · turn {} · tokens in {}{} out {}",
        t.turn,
        ms(t.snapshot_ms),
        ms(t.encode_ms),
        t.observation,
        t.observation_chars,
        ms(t.first_text_ms),
        ms(t.first_action_ms),
        t.actions,
        plural(t.actions),
        ms(t.exec_ms),
        ms(t.turn_ms),
        t.input_tokens,
        cached,
        t.output_tokens
    )
}

pub fn exit_code(status: Status) -> i32 {
    match status {
        Status::Done => 0,
        Status::Failed => 1,
        Status::OutOfTurns => 3,
        Status::Stopped => 130,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_flag_is_named_before_its_variable() {
        assert_eq!(
            with_flags("ollama: the server lists no models. Load or pull one first, or set OPENDIVE_MODEL."),
            "ollama: the server lists no models. Load or pull one first, or pass --model NAME (or set OPENDIVE_MODEL)."
        );
        assert_eq!(
            with_flags("anthropic: no model. Set OPENDIVE_MODEL"),
            "anthropic: no model. Pass --model NAME (or set OPENDIVE_MODEL)"
        );
        assert_eq!(with_flags("nothing to change"), "nothing to change");
    }
}
