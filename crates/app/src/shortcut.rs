// The global shortcut that opens the prompt bar: parsing, the label people see, registering.
// Invariants: exactly one shortcut is registered at a time; a shortcut without a modifier key
// is refused (it would swallow ordinary typing) unless it is a function key; a failed change
// leaves the previous shortcut working.

use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Manager, Wry};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Shortcut, ShortcutState};

use crate::state::Shared;
use crate::windows;

/// Parse a shortcut as the settings file writes it ("Alt+Space", "Control+Shift+KeyK").
pub fn parse(text: &str) -> Result<Shortcut, String> {
    let shortcut: Shortcut = text
        .trim()
        .parse()
        .map_err(|_| format!("\"{}\" is not a shortcut OpenDive can use.", text.trim()))?;
    let function_key = matches!(
        shortcut.key,
        Code::F1
            | Code::F2
            | Code::F3
            | Code::F4
            | Code::F5
            | Code::F6
            | Code::F7
            | Code::F8
            | Code::F9
            | Code::F10
            | Code::F11
            | Code::F12
            | Code::F13
            | Code::F14
            | Code::F15
            | Code::F16
            | Code::F17
            | Code::F18
            | Code::F19
            | Code::F20
    );
    if shortcut.mods.is_empty() && !function_key {
        return Err("Add a modifier key such as Control, Option or Command.".into());
    }
    Ok(shortcut)
}

/// The shortcut as a person reads it: "⌥Space" on macOS, "Alt+Space" on Windows.
pub fn label(text: &str, mac: bool) -> String {
    let (mut ctrl, mut alt, mut shift, mut cmd) = (false, false, false, false);
    let mut key = String::new();
    for token in text.split('+').map(str::trim).filter(|t| !t.is_empty()) {
        match token.to_ascii_lowercase().as_str() {
            "control" | "ctrl" => ctrl = true,
            "alt" | "option" => alt = true,
            "shift" => shift = true,
            "super" | "cmd" | "command" | "meta" | "win" => cmd = true,
            "cmdorctrl" | "commandorcontrol" | "cmdorcontrol" | "commandorctrl" => {
                if mac {
                    cmd = true
                } else {
                    ctrl = true
                }
            }
            _ => key = key_label(token, mac),
        }
    }
    if mac {
        let mut out = String::new();
        for (on, glyph) in [(ctrl, '⌃'), (alt, '⌥'), (shift, '⇧'), (cmd, '⌘')] {
            if on {
                out.push(glyph);
            }
        }
        out.push_str(&key);
        out
    } else {
        let mut parts: Vec<&str> = Vec::new();
        for (on, name) in [(ctrl, "Ctrl"), (alt, "Alt"), (shift, "Shift"), (cmd, "Win")] {
            if on {
                parts.push(name);
            }
        }
        if !key.is_empty() {
            parts.push(&key);
        }
        parts.join("+")
    }
}

fn key_label(token: &str, mac: bool) -> String {
    if let Some(letter) = token.strip_prefix("Key").filter(|r| r.len() == 1) {
        return letter.to_ascii_uppercase();
    }
    if let Some(digit) = token.strip_prefix("Digit").filter(|r| r.len() == 1) {
        return digit.to_string();
    }
    match token {
        "ArrowUp" => "↑".into(),
        "ArrowDown" => "↓".into(),
        "ArrowLeft" => "←".into(),
        "ArrowRight" => "→".into(),
        "Enter" => if mac { "Return" } else { "Enter" }.into(),
        "Backquote" => "`".into(),
        "Minus" => "-".into(),
        "Equal" => "=".into(),
        "Comma" => ",".into(),
        "Period" => ".".into(),
        "Slash" => "/".into(),
        "Semicolon" => ";".into(),
        "Quote" => "'".into(),
        "BracketLeft" => "[".into(),
        "BracketRight" => "]".into(),
        "Backslash" => "\\".into(),
        other if other.len() == 1 => other.to_ascii_uppercase(),
        other => other.to_string(),
    }
}

/// The plugin, with the one handler every registered shortcut shares.
pub fn plugin() -> TauriPlugin<Wry> {
    tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, shortcut, event| {
            if is_talk(app, shortcut) {
                match event.state {
                    ShortcutState::Pressed => crate::talk::press(app),
                    ShortcutState::Released => crate::talk::release(app),
                }
            } else if event.state == ShortcutState::Pressed {
                windows::toggle_bar(app);
            }
        })
        .build()
}

/// The push-to-talk shortcut of these settings, when voice is on and it is usable.
fn talk_shortcut(cfg: &opendive_runtime::Config) -> Option<Shortcut> {
    if !cfg.voice.enabled || cfg.voice.talk_hotkey.trim().is_empty() {
        return None;
    }
    let talk = parse(&cfg.voice.talk_hotkey).ok()?;
    // The same keys cannot both open the bar and start listening: the bar keeps them.
    match parse(&cfg.hotkey) {
        Ok(bar) if bar == talk => None,
        _ => Some(talk),
    }
}

fn is_talk(app: &AppHandle, shortcut: &Shortcut) -> bool {
    let state = app.state::<Shared>();
    let cfg = state.cfg.lock();
    talk_shortcut(&cfg).is_some_and(|talk| talk == *shortcut)
}

/// Check the push-to-talk shortcut of these settings: usable keys, and not the bar's own.
pub fn check_talk(cfg: &opendive_runtime::Config) -> Result<(), String> {
    let text = cfg.voice.talk_hotkey.trim();
    if text.is_empty() {
        return Ok(());
    }
    let talk = parse(text)?;
    if parse(&cfg.hotkey).is_ok_and(|bar| bar == talk) {
        return Err(
            "Push-to-talk needs different keys from the shortcut that opens the bar.".into(),
        );
    }
    Ok(())
}

/// Register the shortcuts of `cfg`, replacing whatever was registered: the one that opens the
/// bar, and the one held to talk. A failure on the first is returned in plain words; the
/// second is an extra, and when another app has its keys the app still works by typing.
pub fn register(app: &AppHandle, cfg: &opendive_runtime::Config) -> Result<(), String> {
    let shortcut = parse(&cfg.hotkey)?;
    if crate::fake::quiet() {
        return Ok(());
    }
    let manager = app.global_shortcut();
    let _ = manager.unregister_all();
    manager.register(shortcut).map_err(|_| {
        format!(
            "{} is already used by another app. Pick a different shortcut.",
            label(&cfg.hotkey, cfg!(target_os = "macos"))
        )
    })?;
    if let Some(talk) = talk_shortcut(cfg) {
        if manager.register(talk).is_err() {
            crate::fake::trace("the push-to-talk shortcut is taken by another app");
        }
    }
    Ok(())
}

/// Stop listening (while the settings window records a new shortcut).
pub fn pause(app: &AppHandle) {
    let _ = app.global_shortcut().unregister_all();
}

/// Register the configured shortcut and remember whether it worked.
pub fn apply(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<Shared>();
    let cfg = state.cfg.lock().clone();
    let hotkey = cfg.hotkey.clone();
    if crate::fake::quiet() {
        crate::fake::trace(&format!("shortcut {hotkey} (not registered: quiet)"));
        crate::tray::set_shortcut(app, &hotkey);
        return parse(&hotkey).map(|_| ());
    }
    let result = register(app, &cfg);
    *state.hotkey_error.lock() = result.clone().err().unwrap_or_default();
    crate::tray::set_shortcut(app, &hotkey);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_to_talk_has_its_own_keys() {
        let mut cfg = opendive_runtime::Config::default();
        let talk = talk_shortcut(&cfg).expect("the default is usable");
        assert_ne!(talk, parse(&cfg.hotkey).unwrap());
        cfg.voice.talk_hotkey = cfg.hotkey.clone();
        assert!(talk_shortcut(&cfg).is_none(), "the bar keeps its keys");
        cfg.voice.talk_hotkey = "Control+Alt+Space".into();
        cfg.voice.enabled = false;
        assert!(talk_shortcut(&cfg).is_none(), "no listening with voice off");
        cfg.voice.enabled = true;
        cfg.voice.talk_hotkey = String::new();
        assert!(talk_shortcut(&cfg).is_none());
        assert!(
            check_talk(&cfg).is_ok(),
            "no push-to-talk shortcut is allowed"
        );
        cfg.voice.talk_hotkey = cfg.hotkey.clone();
        assert!(check_talk(&cfg).unwrap_err().contains("different keys"));
        cfg.voice.talk_hotkey = "Space".into();
        assert!(check_talk(&cfg).is_err(), "a bare key would swallow typing");
    }

    #[test]
    fn the_default_shortcut_parses_and_reads_naturally() {
        assert!(parse(opendive_runtime::config::default_hotkey()).is_ok());
        assert_eq!(label("Alt+Space", true), "⌥Space");
        assert_eq!(label("Alt+Space", false), "Alt+Space");
    }

    #[test]
    fn labels_order_modifiers_the_way_each_system_does() {
        assert_eq!(label("Shift+Control+KeyK", true), "⌃⇧K");
        assert_eq!(label("Shift+Control+KeyK", false), "Ctrl+Shift+K");
        assert_eq!(label("CmdOrCtrl+Digit1", true), "⌘1");
        assert_eq!(label("CmdOrCtrl+Digit1", false), "Ctrl+1");
        assert_eq!(label("Super+Alt+ArrowUp", true), "⌥⌘↑");
        assert_eq!(label("Control+Enter", true), "⌃Return");
        assert_eq!(label("F5", false), "F5");
    }

    #[test]
    fn every_key_the_recorder_can_send_is_understood() {
        // The settings window records `KeyboardEvent.code` behind Control, Alt, Shift and Super.
        let codes = [
            "KeyA",
            "KeyZ",
            "Digit0",
            "Digit9",
            "Space",
            "Enter",
            "Tab",
            "Backspace",
            "Delete",
            "Escape",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "ArrowUp",
            "ArrowDown",
            "ArrowLeft",
            "ArrowRight",
            "Backquote",
            "Minus",
            "Equal",
            "BracketLeft",
            "BracketRight",
            "Backslash",
            "Semicolon",
            "Quote",
            "Comma",
            "Period",
            "Slash",
            "F1",
            "F12",
            "Numpad0",
            "NumpadAdd",
        ];
        for code in codes {
            for mods in [
                "Control",
                "Alt",
                "Shift",
                "Super",
                "Control+Alt+Shift+Super",
            ] {
                let text = format!("{mods}+{code}");
                assert!(parse(&text).is_ok(), "{text}");
            }
        }
    }

    #[test]
    fn a_bare_key_is_refused_but_a_function_key_is_fine() {
        assert!(parse("KeyK").unwrap_err().contains("modifier"));
        assert!(parse("Space").is_err());
        assert!(parse("F8").is_ok());
        assert!(parse("Control+Shift+KeyK").is_ok());
        assert!(parse("Control+Nonsense")
            .unwrap_err()
            .contains("not a shortcut"));
        assert!(parse("").is_err());
    }
}
