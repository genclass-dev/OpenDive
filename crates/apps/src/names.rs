// The names a mini app, its needs and its files may have. One place, so the store, the maker
// and the server agree.
// Invariants: a name that passes here is safe as one path segment on macOS, Linux and Windows:
// plain ASCII, no dot at the start, no separator, not a Windows device name. Nothing here
// touches the disk.

/// What a mini app may say it needs.
pub const NEEDS: [&str; 5] = ["camera", "microphone", "sound", "notify", "computer"];

/// What the user can allow a mini app to do. Today only this.
pub const ALLOWABLE: [&str; 1] = ["computer"];

/// The largest module a mini app may be.
pub const MAX_CODE_BYTES: usize = 64 * 1024;

/// The largest sound file `Apps::add_file` takes.
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

/// The file types `Apps::add_file` takes: sound only.
pub const AUDIO_TYPES: [&str; 10] = [
    "mp3", "wav", "ogg", "oga", "opus", "m4a", "aac", "flac", "weba", "webm",
];

/// Names Windows keeps for devices. A folder or file cannot be called this there.
fn is_device_name(stem: &str) -> bool {
    let s = stem.to_ascii_lowercase();
    if matches!(s.as_str(), "con" | "prn" | "aux" | "nul") {
        return true;
    }
    let numbered = s.strip_prefix("com").or_else(|| s.strip_prefix("lpt"));
    numbered.is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
}

/// True for a mini app's name: 2 to 40 characters, lower case letters, digits and hyphens,
/// starting with a letter or a digit.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (2..=40).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && !is_device_name(name)
}

/// The rule in plain words, for an error or for the model.
pub(crate) fn name_rule(name: &str) -> String {
    let shown: String = name.chars().take(60).collect();
    format!(
        "the name \"{shown}\" cannot be used: a name is 2 to 40 characters, lower case \
         letters, digits and hyphens, starting with a letter or a digit"
    )
}

/// True for one of the words in `NEEDS`.
pub fn valid_need(need: &str) -> bool {
    NEEDS.contains(&need)
}

/// One plain path segment: letters, digits, dot, underscore and hyphen, starting with a letter
/// or a digit and not ending in a dot. This rules out "..", hidden files, separators, drive
/// letters and anything that would need escaping in a URL.
pub(crate) fn plain_segment(seg: &str) -> bool {
    let b = seg.as_bytes();
    if b.is_empty() || b.len() > 100 || !b[0].is_ascii_alphanumeric() || b[b.len() - 1] == b'.' {
        return false;
    }
    let plain = b
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
    let stem = seg.split('.').next().unwrap_or(seg);
    plain && !is_device_name(stem)
}

/// The type of a file name: the letters after the last dot, lower case.
pub(crate) fn file_type(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ext)) => ext.to_ascii_lowercase(),
        None => String::new(),
    }
}

/// Whether `Apps::add_file` takes a file of this name: a plain name of at most 64 characters
/// that ends in one of `AUDIO_TYPES`. The error says what is wrong in plain words.
pub fn check_file_name(name: &str) -> Result<(), String> {
    if name.len() > 64 || !plain_segment(name) {
        return Err(
            "A file name is at most 64 characters: letters, digits, dot, underscore and \
             hyphen, starting with a letter or a digit."
                .to_string(),
        );
    }
    if !AUDIO_TYPES.contains(&file_type(name).as_str()) {
        return Err(format!(
            "Only sound files can be added ({}).",
            AUDIO_TYPES.join(", ")
        ));
    }
    Ok(())
}

/// A file name `Apps::add_file` takes, made from any name a file has on the user's disk:
/// "Do Your Work!.MP3" becomes "do-your-work.mp3". None when it is not a sound file or
/// nothing usable is left.
pub fn file_name_from(original: &str) -> Option<String> {
    let last = original.rsplit(['/', '\\']).next().unwrap_or(original);
    let (stem, ext) = last.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    let mut out = String::new();
    for c in stem.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let stem: String = out.trim_end_matches('-').chars().take(50).collect();
    let name = format!("{}.{ext}", stem.trim_end_matches('-'));
    check_file_name(&name).ok().map(|_| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_contract() {
        for good in ["focus-guard", "ab", "a1", "9lives", &"a".repeat(40)] {
            assert!(valid_name(good), "{good}");
        }
        for bad in [
            "",
            "a",
            "-ab",
            "Focus",
            "focus guard",
            "focus_guard",
            "focus.guard",
            "../etc",
            "a/b",
            "caf\u{e9}",
            &"a".repeat(41),
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn windows_device_names_are_refused_everywhere() {
        for bad in ["con", "nul", "aux", "prn", "com1", "lpt9"] {
            assert!(!valid_name(bad), "{bad}");
            assert!(!plain_segment(&format!("{bad}.mp3")), "{bad}.mp3");
        }
        assert!(valid_name("console"));
        assert!(valid_name("com10"));
    }

    #[test]
    fn a_plain_segment_cannot_climb_or_hide() {
        for good in ["a.mp3", "vision_bundle.mjs", "A-b_c.1.wasm"] {
            assert!(plain_segment(good), "{good}");
        }
        for bad in [
            "", ".", "..", ".env", "a/b", "a\\b", "a b", "a%2f", "a:b", "a.", "~a", "-a",
        ] {
            assert!(!plain_segment(bad), "{bad}");
        }
        assert!(!plain_segment(&"a".repeat(101)));
    }

    #[test]
    fn only_sound_files_with_plain_names_are_taken() {
        assert!(check_file_name("do-your-work.mp3").is_ok());
        assert!(check_file_name("Clip_2.WAV").is_ok());
        for bad in [
            "page.html",
            "app.js",
            "clip",
            "../clip.mp3",
            "a b.mp3",
            ".mp3",
            "nul.mp3",
        ] {
            assert!(check_file_name(bad).is_err(), "{bad}");
        }
        assert!(check_file_name(&format!("{}.mp3", "a".repeat(61))).is_err());
    }

    #[test]
    fn a_name_from_the_users_disk_is_made_plain() {
        assert_eq!(
            file_name_from("/Users/me/Downloads/Do Your Work!.MP3").as_deref(),
            Some("do-your-work.mp3")
        );
        assert_eq!(
            file_name_from("C:\\clips\\a__b.wav").as_deref(),
            Some("a-b.wav")
        );
        assert_eq!(file_name_from("notes.txt"), None);
        assert_eq!(file_name_from("???.mp3"), None);
        assert_eq!(file_name_from("noext"), None);
    }
}
