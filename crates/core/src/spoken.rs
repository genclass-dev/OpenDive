// What spoken words are worth before anything acts on them: the sounds people make while they
// think, words that ask for nothing on their own, and sentences that are not finished yet.
// Invariants: pure functions of the text; the word lists are English (other languages pass
// through untouched, as a request); nothing here decides what a request means.

use crate::habit::plain_words;

/// Sounds, not words: never a request and never an answer.
const SOUNDS: &[&str] = &[
    "um", "umm", "uh", "uhm", "uhh", "hm", "hmm", "hmmm", "mm", "mmm", "mhm", "er", "erm", "ah",
    "ahh", "oh", "eh", "huh", "ugh", "aha", "oof", "phew",
];

/// Words that ask for nothing when they stand alone: a start that went nowhere ("okay, just"),
/// or what a recogniser writes when it is given noise ("thank you", "bye").
const EMPTY_ALONE: &[&str] = &[
    "okay", "ok", "so", "well", "like", "just", "yeah", "yep", "yes", "right", "alright", "and",
    "but", "the", "a", "i", "you", "thank", "thanks", "for", "watching", "bye", "now", "then",
    "anyway", "actually", "wait", "let", "me", "see", "think",
];

/// Words a finished request does not end on.
const DANGLING: &[&str] = &[
    "a", "an", "the", "to", "for", "from", "of", "at", "with", "into", "and", "or", "but", "um",
    "uh", "er", "my", "your", "is", "are", "if", "because", "called", "named", "about", "then",
    "can", "could", "would", "also",
];

fn all_in(text: &str, lists: &[&[&str]]) -> bool {
    plain_words(text)
        .split(' ')
        .filter(|w| !w.is_empty())
        .all(|w| lists.iter().any(|l| l.contains(&w)))
}

/// Nothing but thinking sounds (or nothing at all).
pub fn only_sounds(text: &str) -> bool {
    all_in(text, &[SOUNDS])
}

/// Words that ask for nothing: sounds, a false start, or what noise is transcribed as. A yes
/// counts as nothing here, so ask this only when no question is open.
pub fn not_a_request(text: &str) -> bool {
    all_in(text, &[SOUNDS, EMPTY_ALONE])
}

/// The speaker has probably not finished: the words trail off (a comma, a dash, three dots),
/// end on a word that needs another ("open the", "search for"), or are only a false start.
/// Text that ends a sentence (. ? !) is finished whatever its last word is.
pub fn looks_unfinished(text: &str) -> bool {
    let text = text.trim();
    let Some(last) = text.chars().last() else {
        return false;
    };
    if matches!(
        last,
        ',' | ';' | ':' | '-' | '\u{2013}' | '\u{2014}' | '\u{2026}'
    ) || text.ends_with("...")
    {
        return true;
    }
    if not_a_request(text) {
        return true;
    }
    if matches!(last, '.' | '?' | '!') {
        return false;
    }
    let words = plain_words(text);
    words
        .rsplit(' ')
        .next()
        .is_some_and(|w| DANGLING.contains(&w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_sounds_and_false_starts_are_not_requests() {
        for text in ["Hmm.", "um", "Uh, hmm", "", "  "] {
            assert!(only_sounds(text), "{text}");
            assert!(not_a_request(text), "{text}");
        }
        for text in ["Okay, just.", "Yeah,", "So, um, well", "Thank you.", "Bye."] {
            assert!(!only_sounds(text), "{text}");
            assert!(not_a_request(text), "{text}");
        }
        for text in [
            "Scroll down.",
            "Tab,",
            "Close Codex",
            "stop",
            "no",
            "Just scroll down",
            "Okay, open Mail",
            "Arr\u{ea}te",
        ] {
            assert!(!not_a_request(text), "{text}");
        }
    }

    #[test]
    fn a_sentence_that_trails_off_is_not_finished() {
        for text in [
            "Quite a bit,",
            "Open Learn, um, for",
            "Can you close the",
            "Search for",
            "open my",
            "Tab,",
            "Okay, just",
            "Okay, just.",
            "and then...",
            "Open the folder called",
        ] {
            assert!(looks_unfinished(text), "{text}");
        }
        for text in [
            "Scroll down",
            "Scroll down.",
            "Open a new tab",
            "Zoom in",
            "Turn it on",
            "Close the tab I opened for.",
            "What is this about?",
            "",
        ] {
            assert!(!looks_unfinished(text), "{text}");
        }
    }
}
