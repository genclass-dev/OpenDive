// Starting the model before the request is final, safely.
// The rule: work may start early on words that are probably complete, but nothing acts until
// the recogniser's final text says the same thing. This module only decides; `Launcher` does.

/// What the decisions are carried out with.
pub trait Launcher {
    /// Work on `text` without acting or showing anything. Called again when the words change.
    fn launch(&mut self, text: &str);
    /// The words being worked on were the request: act.
    fn release(&mut self);
    /// The words being worked on are not the request (more are coming, or it was something
    /// else): stop working on them.
    fn cancel(&mut self);
    /// Carry out `text`, which is final.
    fn start(&mut self, text: &str);
}

/// How a spoken request ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The early start was on the right words and was released.
    Hit,
    /// An early start was made on other words; it was thrown away and a normal start made.
    Miss,
    /// No early start had been made.
    Plain,
    /// Nothing was said.
    Empty,
}

/// The words of `text` in lower case with punctuation dropped, for telling whether two
/// recognitions say the same thing ("Thirty-four." and "thirty four" do).
pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        for c in word.chars() {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// Early starts allowed on pauses in the middle of a request, unless the caller says
/// otherwise. Each one thrown away is a model request paid for, and someone who pauses often
/// is likely to pause again.
pub const MID_REQUEST_STARTS: u32 = 3;
/// Early starts allowed in all. After the request has ended the words only change as the
/// recogniser catches up, which takes a start or two.
const MAX_STARTS: u32 = 6;
/// How long the words must stay as they are, after the speaker stopped, before work starts
/// on them, unless they end a sentence (those start at once).
///
/// The recogniser's last words arrive up to half a second after the sound. Starting at once
/// on what is there and starting again when the rest arrives looks faster and is not:
/// measured against a hosted model, a request that follows another by 100 to 250 ms came
/// back about a second late roughly one time in six. One request, sent when the words look
/// finished, is as quick on average and does not stall. The wait is long on purpose: words
/// that neither end a sentence nor grow are usually settled by the second recogniser or the
/// final text first, and this is what is left for recognisers that do not punctuate.
pub const SETTLE_MS: u64 = 250;

pub struct Speculator {
    enabled: bool,
    partial: String,
    /// The normalised words the current early start was made on.
    launched: Option<String>,
    paused: bool,
    /// The speaker has finished (the key was released, or the silence was long enough).
    ended: bool,
    mid_starts: u32,
    settle_ms: u64,
    /// When the words last changed, and when the speaker last stopped.
    changed_ms: u64,
    stopped_ms: u64,
    /// When the words will have stayed the same for long enough.
    due: Option<u64>,
    /// Early starts made in this utterance.
    pub launches: u32,
}

/// Whether `text` reads as a finished sentence. Recognisers close a request with a full stop
/// or a question mark once they have heard its end.
fn ends_sentence(text: &str) -> bool {
    matches!(
        text.trim_end().chars().next_back(),
        Some('.' | '?' | '!' | '\u{3002}' | '\u{ff1f}' | '\u{ff01}')
    ) && !text.trim_end().ends_with("...")
}

impl Speculator {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            partial: String::new(),
            launched: None,
            paused: false,
            ended: false,
            mid_starts: MID_REQUEST_STARTS,
            settle_ms: SETTLE_MS,
            changed_ms: 0,
            stopped_ms: 0,
            due: None,
            launches: 0,
        }
    }

    /// Allow this many early starts on pauses before the speaker has finished.
    pub fn with_mid_starts(mut self, n: u32) -> Self {
        self.mid_starts = n;
        self
    }

    /// Wait this long for the words to stay as they are (see [`SETTLE_MS`]).
    pub fn with_settle(mut self, ms: u64) -> Self {
        self.settle_ms = ms;
        self
    }

    /// The latest partial text.
    pub fn partial(&self) -> &str {
        &self.partial
    }

    /// When [`Speculator::on_tick`] wants to be called, if at all.
    pub fn due(&self) -> Option<u64> {
        self.due
    }

    /// The recogniser has new partial text. `now` is in milliseconds on any steady clock.
    pub fn on_partial(&mut self, text: &str, now: u64, l: &mut dyn Launcher) {
        if normalize(text) != normalize(&self.partial) {
            self.changed_ms = now;
        }
        self.partial = text.to_string();
        self.consider(now, l);
    }

    /// The speaker seems to have stopped (a pause, or the key was released).
    pub fn on_pause(&mut self, now: u64, l: &mut dyn Launcher) {
        if !self.paused {
            self.stopped_ms = now;
        }
        self.paused = true;
        self.consider(now, l);
    }

    /// The speaker has finished; only the recogniser's last words are still to come.
    pub fn on_end(&mut self, now: u64, l: &mut dyn Launcher) {
        if !self.paused {
            self.stopped_ms = now;
        }
        self.ended = true;
        self.paused = true;
        self.consider(now, l);
    }

    /// The time [`Speculator::due`] gave has come.
    pub fn on_tick(&mut self, now: u64, l: &mut dyn Launcher) {
        if self.due.is_some_and(|due| now >= due) {
            self.consider(now, l);
        }
    }

    /// They are speaking again: what was started early is on words that are no longer all.
    pub fn on_speech(&mut self, l: &mut dyn Launcher) {
        self.paused = false;
        self.due = None;
        if self.launched.take().is_some() {
            l.cancel();
        }
    }

    /// The recogniser's final text.
    pub fn on_final(&mut self, text: &str, _now: u64, l: &mut dyn Launcher) -> Ending {
        self.due = None;
        let said = normalize(text);
        let launched = self.launched.take();
        if said.is_empty() {
            if launched.is_some() {
                l.cancel();
            }
            return Ending::Empty;
        }
        match launched {
            Some(early) if early == said => {
                l.release();
                Ending::Hit
            }
            Some(_) => {
                l.cancel();
                l.start(text.trim());
                Ending::Miss
            }
            None => {
                l.start(text.trim());
                Ending::Plain
            }
        }
    }

    /// A second recogniser's text for the whole utterance arrived before the final text.
    /// Returns true when it says the words the early start was made on: that start has been
    /// released and the request is settled. When it says something else, work moves to its
    /// words (it heard the whole request, the partial text may not have) and still waits for
    /// the final text.
    pub fn on_check(&mut self, text: &str, l: &mut dyn Launcher) -> bool {
        let said = normalize(text);
        if said.is_empty() {
            return false;
        }
        if self.launched.as_deref() == Some(said.as_str()) {
            self.launched = None;
            self.due = None;
            l.release();
            return true;
        }
        if self.enabled && self.launches < MAX_STARTS.max(self.mid_starts + 2) {
            self.due = None;
            self.partial = text.to_string();
            l.launch(text.trim());
            self.launched = Some(said);
            self.launches += 1;
        }
        false
    }

    /// Give up on the utterance.
    pub fn abandon(&mut self, l: &mut dyn Launcher) {
        self.due = None;
        if self.launched.take().is_some() {
            l.cancel();
        }
    }

    fn consider(&mut self, now: u64, l: &mut dyn Launcher) {
        if !self.enabled || !self.paused {
            return;
        }
        let words = normalize(&self.partial);
        if words.is_empty() || self.launched.as_deref() == Some(words.as_str()) {
            self.due = None;
            return;
        }
        // What is running, if anything, is on words that are no longer all.
        if self.launched.take().is_some() {
            l.cancel();
        }
        let cap = if self.ended {
            MAX_STARTS.max(self.mid_starts + 2)
        } else {
            self.mid_starts
        };
        if self.launches >= cap {
            self.due = None;
            return;
        }
        let settled = self.stopped_ms.max(self.changed_ms) + self.settle_ms;
        if now < settled && !ends_sentence(&self.partial) {
            self.due = Some(settled);
            return;
        }
        self.due = None;
        l.launch(self.partial.trim());
        self.launched = Some(words);
        self.launches += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log(Vec<String>);
    impl Launcher for Log {
        fn launch(&mut self, text: &str) {
            self.0.push(format!("launch {text}"));
        }
        fn release(&mut self) {
            self.0.push("release".into());
        }
        fn cancel(&mut self) {
            self.0.push("cancel".into());
        }
        fn start(&mut self, text: &str) {
            self.0.push(format!("start {text}"));
        }
    }

    #[test]
    fn the_same_words_are_the_same_request() {
        assert_eq!(
            normalize(" Open the calculator and work out twelve times thirty-four."),
            normalize("open the calculator and work out twelve times thirty four")
        );
        assert_eq!(normalize("Don't stop"), "don't stop");
        assert_ne!(normalize("delete the file"), normalize("delete the files"));
        assert_eq!(normalize("  ...  "), "");
    }

    #[test]
    fn an_early_start_on_the_right_words_is_released() {
        let mut log = Log::default();
        let mut s = Speculator::new(true);
        s.on_partial(" Turn on dark", 100, &mut log);
        s.on_partial(" Turn on dark mode in settings", 400, &mut log);
        assert!(log.0.is_empty(), "nothing starts while they are speaking");
        s.on_pause(700, &mut log);
        s.on_tick(700 + SETTLE_MS, &mut log);
        assert_eq!(
            s.on_final("Turn on dark mode in settings.", 1200, &mut log),
            Ending::Hit
        );
        assert_eq!(log.0, ["launch Turn on dark mode in settings", "release"]);
        assert_eq!(s.launches, 1);
    }

    #[test]
    fn words_that_do_not_end_a_sentence_are_given_time_to_grow() {
        let mut log = Log::default();
        let mut s = Speculator::new(true);
        s.on_partial("Create a new note titled Gro", 900, &mut log);
        s.on_pause(1000, &mut log);
        assert!(
            log.0.is_empty(),
            "the recogniser may not have caught up yet"
        );
        assert_eq!(s.due(), Some(1000 + SETTLE_MS));
        // The last word arrives after the pause was noticed, and the wait starts again.
        s.on_partial("Create a new note titled Groceries", 1060, &mut log);
        s.on_tick(1000 + SETTLE_MS, &mut log);
        assert!(log.0.is_empty());
        assert_eq!(s.due(), Some(1060 + SETTLE_MS));
        s.on_tick(1060 + SETTLE_MS, &mut log);
        assert_eq!(
            log.0,
            ["launch Create a new note titled Groceries"],
            "one request, on all the words"
        );
        assert_eq!(s.due(), None);
        // The same words again (only punctuation added) start nothing new.
        s.on_partial("Create a new note titled Groceries.", 1300, &mut log);
        assert_eq!(
            s.on_final("Create a new note titled Groceries.", 1500, &mut log),
            Ending::Hit
        );
        assert_eq!(
            log.0,
            ["launch Create a new note titled Groceries", "release"]
        );
        assert_eq!(s.launches, 1);
    }

    #[test]
    fn a_finished_sentence_starts_at_once() {
        let mut log = Log::default();
        let mut s = Speculator::new(true);
        s.on_partial("Turn on dark mode and turn off", 900, &mut log);
        s.on_end(1000, &mut log);
        assert!(log.0.is_empty());
        s.on_partial("Turn on dark mode and turn off Bluetooth.", 1040, &mut log);
        assert_eq!(log.0, ["launch Turn on dark mode and turn off Bluetooth."]);
        // A sentence that was already whole when they stopped does not wait either.
        let mut log = Log::default();
        let mut s = Speculator::new(true);
        s.on_partial("Open the calculator?", 900, &mut log);
        s.on_pause(1000, &mut log);
        assert_eq!(log.0, ["launch Open the calculator?"]);
        // Trailing dots are a recogniser saying there is more.
        let mut log = Log::default();
        let mut s = Speculator::new(true);
        s.on_partial("Open the...", 900, &mut log);
        s.on_pause(1000, &mut log);
        assert!(log.0.is_empty());
    }

    #[test]
    fn words_that_change_after_a_start_stop_it_and_wait_again() {
        let mut log = Log::default();
        let mut s = Speculator::new(true);
        s.on_partial("Add milk, eggs,", 900, &mut log);
        s.on_end(1000, &mut log);
        s.on_tick(1000 + SETTLE_MS, &mut log);
        s.on_partial("Add milk, eggs, bread,", 1300, &mut log);
        assert_eq!(log.0, ["launch Add milk, eggs,", "cancel"]);
        s.on_tick(1300 + SETTLE_MS, &mut log);
        assert_eq!(
            s.on_final("Add milk, eggs, bread.", 1700, &mut log),
            Ending::Hit
        );
        assert_eq!(
            log.0,
            [
                "launch Add milk, eggs,",
                "cancel",
                "launch Add milk, eggs, bread,",
                "release"
            ]
        );
    }

    #[test]
    fn a_wrong_early_start_is_thrown_away() {
        let mut log = Log::default();
        let mut s = Speculator::new(true).with_settle(0);
        s.on_partial("delete the file", 100, &mut log);
        s.on_pause(200, &mut log);
        assert_eq!(
            s.on_final("Delete the files in the trash.", 900, &mut log),
            Ending::Miss
        );
        assert_eq!(
            log.0,
            [
                "launch delete the file",
                "cancel",
                "start Delete the files in the trash."
            ]
        );
    }

    #[test]
    fn speaking_again_cancels_the_early_start() {
        let mut log = Log::default();
        let mut s = Speculator::new(true).with_settle(0);
        s.on_partial("open notes", 100, &mut log);
        s.on_pause(200, &mut log);
        s.on_speech(&mut log);
        s.on_partial("open notes and make a list", 600, &mut log);
        assert_eq!(
            log.0,
            ["launch open notes", "cancel"],
            "no new start while speaking"
        );
        s.on_pause(900, &mut log);
        assert_eq!(
            s.on_final("Open Notes and make a list", 1500, &mut log),
            Ending::Hit
        );
        assert_eq!(log.0.last().unwrap(), "release");
        assert_eq!(s.launches, 2);
    }

    #[test]
    fn speaking_again_also_drops_a_start_that_was_still_waiting() {
        let mut log = Log::default();
        let mut s = Speculator::new(true);
        s.on_partial("open notes", 100, &mut log);
        s.on_pause(200, &mut log);
        assert!(s.due().is_some());
        s.on_speech(&mut log);
        assert_eq!(s.due(), None);
        s.on_tick(1000, &mut log);
        assert!(log.0.is_empty());
    }

    #[test]
    fn someone_who_keeps_pausing_stops_getting_early_starts_until_they_finish() {
        let mut log = Log::default();
        let mut s = Speculator::new(true).with_settle(0);
        let mut said = String::from("add");
        let mut now = 0;
        for word in ["milk", "eggs", "bread", "rice", "tea"] {
            said.push(' ');
            said.push_str(word);
            now += 500;
            s.on_speech(&mut log);
            s.on_partial(&said, now, &mut log);
            s.on_pause(now + 200, &mut log);
        }
        assert_eq!(s.launches, 3, "{:?}", log.0);
        assert_eq!(
            log.0.last().unwrap(),
            "cancel",
            "nothing is being worked on by now"
        );
        assert_eq!(log.0.iter().filter(|l| l.starts_with("launch")).count(), 3);
        // Once they have finished, the last words get their head start after all.
        s.on_end(now + 400, &mut log);
        assert_eq!(log.0.last().unwrap(), "launch add milk eggs bread rice tea");
        assert_eq!(
            s.on_final("Add milk, eggs, bread, rice, tea.", now + 900, &mut log),
            Ending::Hit
        );
    }

    #[test]
    fn a_second_recogniser_that_agrees_confirms_early() {
        let mut log = Log::default();
        let mut s = Speculator::new(true).with_settle(0);
        s.on_partial("turn on dark mode", 100, &mut log);
        s.on_end(200, &mut log);
        assert!(s.on_check("Turn on Dark Mode.", &mut log));
        assert_eq!(log.0, ["launch turn on dark mode", "release"]);
        // With nothing started early there is nothing to confirm.
        let mut log = Log::default();
        let mut s = Speculator::new(false);
        s.on_partial("turn on dark mode", 100, &mut log);
        s.on_end(200, &mut log);
        assert!(!s.on_check("turn on dark mode", &mut log));
        assert!(log.0.is_empty());
    }

    #[test]
    fn a_second_recogniser_that_heard_more_moves_the_work_to_its_words() {
        let mut log = Log::default();
        let mut s = Speculator::new(true).with_settle(0);
        s.on_partial("turn on dark mode", 100, &mut log);
        s.on_end(200, &mut log);
        assert!(
            !s.on_check("Turn on dark mode in Settings.", &mut log),
            "it confirms nothing by itself"
        );
        assert_eq!(
            log.0,
            [
                "launch turn on dark mode",
                "launch Turn on dark mode in Settings."
            ]
        );
        // Only the final text lets it act.
        assert_eq!(
            s.on_final("Turn on dark mode in settings.", 900, &mut log),
            Ending::Hit
        );
        assert_eq!(log.0.last().unwrap(), "release");
        // And a final text that says something else again still wins.
        let mut log = Log::default();
        let mut s = Speculator::new(true).with_settle(0);
        s.on_partial("turn on dark mode", 100, &mut log);
        s.on_end(200, &mut log);
        s.on_check("Turn on dark mode in Settings.", &mut log);
        assert_eq!(
            s.on_final("Turn on dark mode.", 900, &mut log),
            Ending::Miss
        );
        assert_eq!(&log.0[2..], ["cancel", "start Turn on dark mode."]);
    }

    #[test]
    fn nothing_said_starts_nothing() {
        let mut log = Log::default();
        let mut s = Speculator::new(true);
        s.on_pause(100, &mut log);
        s.on_tick(900, &mut log);
        assert_eq!(s.on_final("", 1000, &mut log), Ending::Empty);
        assert!(log.0.is_empty());
    }

    #[test]
    fn switched_off_it_only_starts_on_the_final_text() {
        let mut log = Log::default();
        let mut s = Speculator::new(false);
        s.on_partial("open notes", 100, &mut log);
        s.on_pause(200, &mut log);
        s.on_tick(900, &mut log);
        assert_eq!(s.on_final("Open Notes.", 1000, &mut log), Ending::Plain);
        assert_eq!(log.0, ["start Open Notes."]);
    }
}
