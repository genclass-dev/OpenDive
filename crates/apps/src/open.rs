// Opening a mini app's page in the user's default browser.
// Invariants: only an http or https address made of plain characters is handed to the system,
// so nothing in it can be read as an option or as a second command; the opener is started
// directly, never through a shell that would interpret the address (on Windows the address is
// quoted for `start`, and the characters that could end the quote are refused above).

use std::process::{Command, Stdio};

/// Open `url` in the default browser: `open` on macOS, the shell's `start` on Windows,
/// `xdg-open` elsewhere.
pub fn open_in_browser(url: &str) -> Result<(), String> {
    let url = url.trim();
    if !openable(url) {
        return Err("That is not a web address that can be opened.".to_string());
    }
    let mut command = opener(url);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|e| format!("The browser could not be opened: {e}"))?;
    // The opener hands the address over and ends. Waiting on another thread collects it
    // without holding the caller up when it is slow (xdg-open can stay until the browser ends).
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// An http or https address with a host, made only of letters, digits and `-._~:/?#&=+`.
/// That is enough for every address this crate makes, and leaves out quotes, spaces, percent
/// signs and everything else a command line could trip over.
fn openable(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    url.len() <= 2000
        && rest.starts_with(|c: char| c.is_ascii_alphanumeric())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~:/?#&=+".contains(&b))
}

#[cfg(target_os = "macos")]
fn opener(url: &str) -> Command {
    let mut command = Command::new("open");
    command.arg(url);
    command
}

#[cfg(windows)]
fn opener(url: &str) -> Command {
    use std::os::windows::process::CommandExt;
    /// Do not flash a console window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new("cmd");
    // `start` takes its first quoted word as a window title, so an empty one comes first. The
    // address is quoted by hand so that `&` in it is not read as the end of the command.
    command
        .arg("/C")
        .arg("start")
        .raw_arg("\"\"")
        .raw_arg(format!("\"{url}\""))
        .creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(not(any(target_os = "macos", windows)))]
fn opener(url: &str) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(url);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_web_addresses_are_opened() {
        for good in [
            "http://127.0.0.1:47800/a/focus-guard/?k=0123abcd",
            "http://localhost:47801/a/x1/?k=ff&autostart=1",
            "https://example.com/path#part",
        ] {
            assert!(openable(good), "{good}");
        }
        for bad in [
            "",
            "focus-guard",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "http://",
            "http://-option",
            "http://a b",
            "http://a\"b",
            "http://a%20b",
            "http://a/$(id)",
            "http://a/`id`",
            "http://a/;id",
            "http://a/|id",
            "http://a/^b",
            "http://a/\nb",
            "-a http://a",
            "HTTP://A",
        ] {
            assert!(!openable(bad), "{bad:?}");
        }
        assert!(!openable(&format!("http://a/{}", "b".repeat(2000))));
    }

    #[test]
    fn a_refused_address_starts_nothing() {
        assert!(open_in_browser("file:///etc/passwd").is_err());
        assert!(open_in_browser("http://a b").is_err());
    }

    #[test]
    fn the_opener_is_the_systems_own() {
        let command = opener("http://127.0.0.1:47800/a/x1/?k=ab");
        let program = command.get_program().to_string_lossy().to_string();
        if cfg!(target_os = "macos") {
            assert_eq!(program, "open");
        } else if cfg!(windows) {
            assert_eq!(program, "cmd");
        } else {
            assert_eq!(program, "xdg-open");
        }
    }
}
