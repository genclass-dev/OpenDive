// API keys saved by `opendive key set`: one small file readable only by the user.
// Invariants: the file is created with owner-only permissions; keys are never printed or logged.

use std::collections::BTreeMap;
use std::path::PathBuf;

use opendive_core::{Error, Result};
use opendive_model::Service;

use crate::config::config_dir;

fn path() -> PathBuf {
    config_dir().join("keys.json")
}

fn read() -> BTreeMap<String, String> {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write(map: &BTreeMap<String, String>) -> Result<()> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).map_err(|e| Error::Os(format!("{}: {e}", dir.display())))?;
    let p = path();
    let text = serde_json::to_string_pretty(map).unwrap_or_default();
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&p)
        .map_err(|e| Error::Os(format!("{}: {e}", p.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
    use std::io::Write;
    f.write_all(text.as_bytes())
        .map_err(|e| Error::Os(format!("{}: {e}", p.display())))
}

/// The saved key for a service ("openai", "anthropic", ...).
pub fn get(service: &str) -> Option<String> {
    read()
        .get(service)
        .cloned()
        .filter(|k| !k.trim().is_empty())
}

pub fn set(service: &str, key: &str) -> Result<()> {
    let mut map = read();
    map.insert(service.to_string(), key.trim().to_string());
    write(&map)
}

pub fn remove(service: &str) -> Result<bool> {
    let mut map = read();
    let had = map.remove(service).is_some();
    if had {
        write(&map)?;
    }
    Ok(had)
}

/// The services that have a saved key.
pub fn services() -> Vec<String> {
    read().into_keys().collect()
}

/// The service a saved key makes the default when neither the settings file nor the
/// environment names one: the only service with a saved key, or with several the first in the
/// order of the service table (the order `opendive models` prints).
pub fn default_service() -> Option<Service> {
    default_service_of(&read())
}

/// `default_service` for the given key file contents. A key saved for `custom` does not count:
/// it names no server, so it cannot be used without a base URL.
fn default_service_of(saved: &BTreeMap<String, String>) -> Option<Service> {
    Service::all()
        .filter(|s| !matches!(s, Service::Custom | Service::Mock))
        .find(|s| saved.get(s.name()).is_some_and(|k| !k.trim().is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(names: &[&str]) -> BTreeMap<String, String> {
        names
            .iter()
            .map(|n| (n.to_string(), "not-a-real-key".to_string()))
            .collect()
    }

    #[test]
    fn one_saved_key_names_the_default_service() {
        assert_eq!(default_service_of(&saved(&[])), None);
        assert_eq!(
            default_service_of(&saved(&["openai"])),
            Some(Service::OpenAi)
        );
        assert_eq!(default_service_of(&saved(&["groq"])), Some(Service::Groq));
    }

    #[test]
    fn several_saved_keys_take_the_first_in_table_order() {
        // The key file is sorted by name; the service table is not.
        assert_eq!(
            default_service_of(&saved(&["anthropic", "groq", "openai"])),
            Some(Service::OpenAi)
        );
        assert_eq!(
            default_service_of(&saved(&["mistral", "gemini", "ollama"])),
            Some(Service::Gemini)
        );
    }

    #[test]
    fn empty_unknown_and_custom_entries_do_not_count() {
        let mut map = saved(&["custom", "mock", "no-such-service"]);
        map.insert("openai".into(), "   ".into());
        assert_eq!(default_service_of(&map), None);
        map.insert("deepseek".into(), "not-a-real-key".into());
        assert_eq!(default_service_of(&map), Some(Service::DeepSeek));
    }
}
