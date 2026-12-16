// Name matching for opening applications and identifying displays.
// Invariants: an application name is only ever treated as a display name, never as a path, a
// URL or a command line; matching ignores case. Pure, so it is unit-tested on any host.

/// True when `name` is a plain application name: something a person would call an app, not a
/// path, a URL, a network location or a command with arguments or shell metacharacters.
pub fn is_plain_app_name(name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return false;
    }
    !name.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\\' | '/' | ':' | '"' | '<' | '>' | '|' | '*' | '?' | '%'
            )
    })
}

/// True when `url` is safe to hand to the shell's "open" verb as a URL. The shell runs
/// programs and opens documents just as readily as it opens links, so everything that it
/// would treat as a file is refused: text without a scheme, drive letters (`C:\...`), network
/// paths, and the `file:` and `shell:` schemes. Which web schemes are allowed is the caller's
/// decision, not this function's.
pub fn is_openable_url(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() || url.len() > 8192 || url.chars().any(|c| c.is_control() || c == '"') {
        return false;
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    // One letter before the colon is a drive, not a scheme.
    let well_formed = scheme.len() >= 2
        && scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !well_formed || rest.is_empty() {
        return false;
    }
    !(scheme.eq_ignore_ascii_case("file") || scheme.eq_ignore_ascii_case("shell"))
}

/// How well an installed application's display name matches the name asked for: 3 exact,
/// 2 the display name starts with it as whole words, 1 contains it as whole words.
/// `None` when it does not match.
pub fn match_score(display_name: &str, wanted: &str) -> Option<u8> {
    let d = display_name.trim().to_lowercase();
    let w = wanted.trim().to_lowercase();
    if d.is_empty() || w.is_empty() {
        return None;
    }
    if d == w {
        return Some(3);
    }
    let boundary = |s: &str, at: usize| -> bool {
        at == 0
            || at >= s.len()
            || !s[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric())
            || !s[at..].chars().next().is_some_and(|c| c.is_alphanumeric())
    };
    let mut best = None;
    let mut from = 0;
    while let Some(i) = d[from..].find(&w) {
        let start = from + i;
        let end = start + w.len();
        if boundary(&d, start) && boundary(&d, end) {
            let score = if start == 0 { 2 } else { 1 };
            if best.is_none_or(|b| score > b) {
                best = Some(score);
            }
        }
        from = start + d[start..].chars().next().map_or(1, |c| c.len_utf8());
        if from >= d.len() {
            break;
        }
    }
    best
}

/// True when a window title says the window belongs to the application `name`: the title is
/// the name itself or ends with it after a dash, the way Windows applications title their
/// windows ("report.txt - Notepad").
pub fn title_is_app(title: &str, name: &str) -> bool {
    let t = title.trim().to_lowercase();
    let n = name.trim().to_lowercase();
    if t.is_empty() || n.is_empty() {
        return false;
    }
    if t == n {
        return true;
    }
    let Some(head) = t.strip_suffix(&n) else {
        return false;
    };
    let head = head.trim_end();
    head.ends_with('-') || head.ends_with('\u{2013}') || head.ends_with('\u{2014}')
}

/// A stable small id for a display from its device name (`\\.\DISPLAY2` gives 2). Falls back
/// to the position in the enumeration, counted from 1.
pub fn display_id(device: &str, index: usize) -> u32 {
    let digits: String = device
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    match digits.parse::<u32>() {
        Ok(n) if n > 0 => n,
        _ => index as u32 + 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names_are_accepted() {
        for ok in [
            "Notepad",
            "Google Chrome",
            "Visual Studio Code",
            "calc",
            "7-Zip",
            "Word 2024",
        ] {
            assert!(is_plain_app_name(ok), "{ok}");
        }
    }

    #[test]
    fn paths_urls_and_commands_are_rejected() {
        for bad in [
            "",
            "   ",
            "C:\\Windows\\System32\\cmd.exe",
            "\\\\server\\share\\tool.exe",
            "https://example.com",
            "ms-settings:privacy",
            "../evil",
            "cmd /c del",
            "a\"b",
            "x|y",
            "%TEMP%",
            "a\nb",
        ] {
            assert!(!is_plain_app_name(bad), "{bad:?}");
        }
        assert!(!is_plain_app_name(&"a".repeat(81)));
    }

    #[test]
    fn links_can_be_opened_but_files_and_programs_cannot() {
        for ok in [
            "https://example.com/a?b=c#d",
            "http://localhost:8080",
            "mailto:someone@example.com",
            "ms-settings:privacy-microphone",
            "  https://example.com  ",
        ] {
            assert!(is_openable_url(ok), "{ok}");
        }
        for bad in [
            "",
            "example.com",
            "C:\\Windows\\System32\\cmd.exe",
            "c:/windows/notepad.exe",
            "\\\\server\\share\\tool.exe",
            "file:///C:/Windows/System32/calc.exe",
            "FILE://server/share/a.exe",
            "shell:AppsFolder\\Some.App!App",
            "https:",
            "1http://example.com",
            "ht tp://example.com",
            "https://example.com/\nnotepad",
            "https://example.com/\" & calc",
            "notepad.exe",
        ] {
            assert!(!is_openable_url(bad), "{bad:?}");
        }
    }

    #[test]
    fn exact_match_beats_prefix_beats_inner_word() {
        assert_eq!(match_score("Notepad", "notepad"), Some(3));
        assert_eq!(match_score("Visual Studio Code", "visual studio"), Some(2));
        assert_eq!(match_score("Microsoft Edge", "Edge"), Some(1));
        assert_eq!(match_score("Google Chrome", "chrome"), Some(1));
        assert_eq!(match_score("Notepad++", "notepad"), Some(2));
    }

    #[test]
    fn partial_words_do_not_match() {
        assert_eq!(match_score("Notepad", "note"), None);
        assert_eq!(match_score("Wordpad", "word"), None);
        assert_eq!(match_score("Password Manager", "word"), None);
        assert_eq!(match_score("Paint", "Photos"), None);
        assert_eq!(match_score("", "x"), None);
        assert_eq!(match_score("x", ""), None);
    }

    #[test]
    fn match_score_handles_non_ascii_names() {
        assert_eq!(match_score("Калькулятор", "калькулятор"), Some(3));
        assert_eq!(match_score("Éditeur de texte", "éditeur"), Some(2));
    }

    #[test]
    fn window_titles_name_their_application_after_a_dash() {
        assert!(title_is_app("Notepad", "notepad"));
        assert!(title_is_app("report.txt - Notepad", "Notepad"));
        assert!(title_is_app("Inbox \u{2013} Outlook", "outlook"));
        assert!(title_is_app("New Tab - Google Chrome", "Google Chrome"));
        assert!(!title_is_app("How to use Notepad", "Notepad"));
        assert!(!title_is_app("Notepad tips - Google Chrome", "Notepad"));
        assert!(!title_is_app("", "Notepad"));
        assert!(!title_is_app("Notepad", ""));
    }

    #[test]
    fn display_ids_come_from_the_device_name() {
        assert_eq!(display_id("\\\\.\\DISPLAY1", 0), 1);
        assert_eq!(display_id("\\\\.\\DISPLAY12", 3), 12);
        assert_eq!(display_id("WinDisc", 2), 3);
        assert_eq!(display_id("", 0), 1);
        assert_eq!(display_id("\\\\.\\DISPLAY0", 4), 5);
    }
}
