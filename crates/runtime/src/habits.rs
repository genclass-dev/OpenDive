// What OpenDive remembers about requests it has carried out (see `opendive_core::habit`): one
// small file next to the settings, readable only by the user.
// Invariants: the file holds requests in plain words and the action lines that carried them
// out, never a screen listing, a picture or a key; it is created with owner-only permissions;
// a file that cannot be read or written means nothing is remembered, never an error for the
// task at hand.

use std::path::PathBuf;

use opendive_core::habit::{Habit, HabitStore};
use parking_lot::Mutex;

use crate::config::config_dir;

/// The most requests remembered. The one used longest ago goes first.
const KEPT: usize = 200;

pub struct FileHabits {
    path: PathBuf,
    /// One writer at a time within this process.
    lock: Mutex<()>,
}

impl FileHabits {
    /// The user's own file.
    pub fn open() -> Self {
        Self::at(config_dir().join("habits.json"))
    }

    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Everything remembered, the most recently used last.
    pub fn all(&self) -> Vec<Habit> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Forget everything. Returns how many requests were remembered.
    pub fn clear(&self) -> usize {
        let _guard = self.lock.lock();
        let n = self.all().len();
        let _ = std::fs::remove_file(&self.path);
        n
    }

    fn write(&self, all: &[Habit]) {
        if let Some(dir) = self.path.parent() {
            if std::fs::create_dir_all(dir).is_err() {
                return;
            }
        }
        let text = serde_json::to_string_pretty(all).unwrap_or_default();
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let Ok(mut f) = opts.open(&self.path) else {
            return;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
        use std::io::Write;
        let _ = f.write_all(text.as_bytes());
    }
}

impl HabitStore for FileHabits {
    fn find(&self, key: &str) -> Option<Habit> {
        self.all().into_iter().find(|h| h.key == key)
    }

    fn save(&self, habit: Habit) {
        let _guard = self.lock.lock();
        let mut all = self.all();
        all.retain(|h| h.key != habit.key);
        all.push(habit);
        if all.len() > KEPT {
            let extra = all.len() - KEPT;
            all.drain(..extra);
        }
        self.write(&all);
    }

    fn forget(&self, key: &str) {
        let _guard = self.lock.lock();
        let mut all = self.all();
        let before = all.len();
        all.retain(|h| h.key != key);
        if all.len() != before {
            self.write(&all);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn habit(key: &str) -> Habit {
        Habit {
            key: key.into(),
            lines: vec!["open \"Safari\"".into()],
            launch: 1,
            screen: 7,
            uses: 0,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("opendive-habits-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("nested").join("habits.json")
    }

    #[test]
    fn habits_survive_on_disk_and_only_the_user_can_read_them() {
        let path = scratch("survive");
        let store = FileHabits::at(path.clone());
        assert!(store.find("open safari").is_none());
        store.save(habit("open safari"));
        store.save(habit("open mail"));
        store.save(Habit {
            uses: 2,
            ..habit("open safari")
        });

        // Another program run reads the same file.
        let again = FileHabits::at(path.clone());
        assert_eq!(again.find("open safari").unwrap().uses, 2);
        let keys: Vec<String> = again.all().into_iter().map(|h| h.key).collect();
        assert_eq!(
            keys,
            ["open mail", "open safari"],
            "the one used last is last"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        again.forget("open mail");
        assert!(store.find("open mail").is_none());
        assert_eq!(store.clear(), 1);
        assert!(store.all().is_empty());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn only_so_many_are_kept_and_a_broken_file_means_nothing_is_remembered() {
        let path = scratch("cap");
        let store = FileHabits::at(path.clone());
        for i in 0..KEPT + 5 {
            store.save(habit(&format!("request {i}")));
        }
        let all = store.all();
        assert_eq!(all.len(), KEPT);
        assert_eq!(all[0].key, "request 5");

        std::fs::write(&path, "not json").unwrap();
        assert!(store.all().is_empty());
        assert!(store.find("request 9").is_none());
        // And it heals on the next save.
        store.save(habit("open safari"));
        assert_eq!(store.all().len(), 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }
}
