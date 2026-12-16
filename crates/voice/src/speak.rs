// Saying the agent's words aloud with the system's own voice (no service, nothing sent).
// Invariants: `say` returns at once; a failure to speak is silent (speech is a convenience);
// `audible` is true from the first word until a moment after the last, so that a microphone
// can ignore the computer's own voice; dropping the speaker stops it.

use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use opendive_core::clock::now_ms;
use parking_lot::Mutex;

/// How long after the last word a room still carries it.
const ECHO_MS: u64 = 350;

#[derive(Default)]
pub struct Speaker {
    child: Arc<Mutex<Option<Child>>>,
    /// Counts what was said, so a watcher knows whether its speech is still the current one.
    turn: Arc<AtomicU64>,
    /// The speech (and its echo) is over at this time; `u64::MAX` while speaking.
    until_ms: Arc<AtomicU64>,
}

impl Speaker {
    /// Say `text` aloud, in place of whatever was being said.
    pub fn say(&self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.stop();
        let Some(mut command) = speak_command() else {
            return;
        };
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = command.spawn() else {
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            // Closing the pipe (the drop at the end of this block) starts the speech.
            let _ = stdin.write_all(text.as_bytes());
        }
        let turn = self.turn.fetch_add(1, Ordering::SeqCst) + 1;
        self.until_ms.store(u64::MAX, Ordering::SeqCst);
        *self.child.lock() = Some(child);

        // Notice when it has finished speaking.
        let (child, current, until) =
            (self.child.clone(), self.turn.clone(), self.until_ms.clone());
        let _ = std::thread::Builder::new()
            .name("opendive-speak".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_millis(40));
                if current.load(Ordering::SeqCst) != turn {
                    return;
                }
                let mut slot = child.lock();
                let over = match slot.as_mut() {
                    Some(c) => !matches!(c.try_wait(), Ok(None)),
                    None => true,
                };
                if over {
                    slot.take();
                    if current.load(Ordering::SeqCst) == turn {
                        until.store(now_ms() + ECHO_MS, Ordering::SeqCst);
                    }
                    return;
                }
            });
    }

    /// Stop speaking now.
    pub fn stop(&self) {
        self.turn.fetch_add(1, Ordering::SeqCst);
        if let Some(mut child) = self.child.lock().take() {
            let _ = child.kill();
            let _ = child.wait();
            self.until_ms.store(now_ms() + ECHO_MS, Ordering::SeqCst);
        }
    }

    /// The computer's voice can be heard right now (or could a moment ago).
    pub fn audible(&self) -> bool {
        now_ms() < self.until_ms.load(Ordering::SeqCst)
    }

    /// A cheap handle for asking `audible` from another thread.
    pub fn ears(&self) -> Audible {
        Audible(self.until_ms.clone())
    }
}

/// Answers whether the speaker it came from can be heard.
#[derive(Clone)]
pub struct Audible(Arc<AtomicU64>);

impl Audible {
    pub fn now(&self) -> bool {
        now_ms() < self.0.load(Ordering::SeqCst)
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The command that reads text on standard input and speaks it.
#[cfg(target_os = "macos")]
fn speak_command() -> Option<Command> {
    let mut c = Command::new("/usr/bin/say");
    // "-f -" reads the text to speak from standard input.
    c.args(["-f", "-"]);
    Some(c)
}

#[cfg(windows)]
fn speak_command() -> Option<Command> {
    use std::os::windows::process::CommandExt;
    /// CREATE_NO_WINDOW: no console window flashes up.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = Command::new("powershell.exe");
    c.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        // Standard input is read as UTF-8 whatever the console's code page is.
        "Add-Type -AssemblyName System.Speech; $r = New-Object System.IO.StreamReader([Console]::OpenStandardInput(), [System.Text.Encoding]::UTF8); $v = New-Object System.Speech.Synthesis.SpeechSynthesizer; $v.Speak($r.ReadToEnd())",
    ]);
    c.creation_flags(CREATE_NO_WINDOW);
    Some(c)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn speak_command() -> Option<Command> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_speaker_that_has_said_nothing_cannot_be_heard() {
        let s = Speaker::default();
        assert!(!s.audible());
        assert!(!s.ears().now());
        s.say("   ");
        assert!(!s.audible(), "nothing to say is not speech");
        s.stop();
        assert!(!s.audible());
    }
}
