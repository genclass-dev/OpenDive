// The mini apps on disk: one folder per app with `app.json` (what it is), `app.js` (the
// module) and an optional `files` folder for sound clips.
// Invariants: every name is checked before it becomes part of a path; nothing is read through
// a link that leads out of an app's own folder; a file is written under a temporary name and
// renamed, so a reader never sees half of one; files are created readable only by the user; a
// folder that cannot be read means there are no apps, never a crash; an `app.json` that was
// changed by hand is read through the same rules a saved one was written with (known needs,
// known permissions, one clipped line of text), or it is no app at all.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::maker::check_module;
use crate::names::{
    check_file_name, name_rule, plain_segment, valid_name, valid_need, ALLOWABLE, MAX_CODE_BYTES,
    MAX_FILE_BYTES,
};

/// The longest `about` line kept.
const ABOUT_MAX: usize = 200;
/// The longest request kept, in characters.
const REQUEST_MAX: usize = 2000;
/// The largest `app.json` read.
const MANIFEST_MAX: u64 = 64 * 1024;
/// The most apps listed.
const LIST_MAX: usize = 500;

/// What `app.json` holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub name: String,
    /// One line that says what the app does.
    pub about: String,
    /// The user's own words that it was made from.
    pub request: String,
    /// What it uses, from `names::NEEDS`.
    pub needs: Vec<String>,
    /// What the user allowed it to do, from `names::ALLOWABLE`.
    pub allowed: Vec<String>,
    /// When this version was saved: milliseconds since 1970.
    pub created_ms: u64,
    /// Starts at 1 and goes up each time the app is saved again.
    pub version: u32,
}

/// A mini app as it is on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub manifest: Manifest,
    /// The text of `app.js`.
    pub code: String,
}

/// A mini app the maker wrote, not saved yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub name: String,
    pub about: String,
    pub needs: Vec<String>,
    /// The module, starting with its three comment lines.
    pub code: String,
}

struct Inner {
    dir: PathBuf,
    /// One writer at a time within this process.
    lock: Mutex<()>,
}

/// The apps folder. Cheap to clone.
#[derive(Clone)]
pub struct Apps {
    inner: Arc<Inner>,
}

impl Apps {
    /// The apps kept in `dir`. The folder is created when the first app is saved.
    pub fn at(dir: PathBuf) -> Apps {
        Apps {
            inner: Arc::new(Inner {
                dir,
                lock: Mutex::new(()),
            }),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    /// Every app that can be read, the one saved last first.
    pub fn list(&self) -> Vec<Manifest> {
        let Ok(entries) = std::fs::read_dir(&self.inner.dir) else {
            return Vec::new();
        };
        let mut all: Vec<Manifest> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|name| valid_name(name))
            .take(LIST_MAX)
            .filter_map(|name| self.manifest(&name))
            .collect();
        all.sort_by(|a, b| {
            b.created_ms
                .cmp(&a.created_ms)
                .then_with(|| a.name.cmp(&b.name))
        });
        all
    }

    /// The app of this name, when it is there and whole.
    pub fn get(&self, name: &str) -> Option<App> {
        let manifest = self.manifest(name)?;
        let path = self.real_file(name, &["app.js"])?;
        let code = read_capped(&path, MAX_CODE_BYTES as u64)?;
        let code = String::from_utf8(code).ok()?;
        Some(App { manifest, code })
    }

    /// Save a new app, or a new version of the app that has this name: its version goes up by
    /// one and what the user allowed is kept.
    pub fn save(&self, made: &Made, request: &str) -> Result<Manifest, String> {
        if !valid_name(&made.name) {
            return Err(sentence(&name_rule(&made.name)));
        }
        let needs = clean_needs(&made.needs)?;
        check_module(&made.code).map_err(|why| sentence(&why))?;
        let about = one_line(&made.about, ABOUT_MAX);
        if about.is_empty() {
            return Err("A mini app needs one line that says what it does.".to_string());
        }

        let _guard = self.inner.lock.lock();
        let old = self.manifest(&made.name);
        let manifest = Manifest {
            name: made.name.clone(),
            about,
            request: clip(&visible(request.trim()), REQUEST_MAX),
            needs,
            allowed: old.as_ref().map(|m| m.allowed.clone()).unwrap_or_default(),
            created_ms: wall_ms(),
            version: old.map(|m| m.version.saturating_add(1)).unwrap_or(1),
        };
        let dir = self.app_dir(&made.name);
        make_dir(&self.inner.dir)?;
        refuse_link(&dir)?;
        make_dir(&dir)?;
        write_atomic(&dir.join("app.js"), made.code.as_bytes())?;
        self.write_manifest(&manifest)?;
        Ok(manifest)
    }

    /// Delete an app and its files. False when there was no app of this name.
    pub fn remove(&self, name: &str) -> Result<bool, String> {
        if !valid_name(name) {
            return Err(sentence(&name_rule(name)));
        }
        let _guard = self.inner.lock.lock();
        let dir = self.app_dir(name);
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            return Ok(false);
        };
        // A link is taken away itself; what it points at is never touched.
        let done = if meta.file_type().is_symlink() {
            std::fs::remove_file(&dir).or_else(|_| std::fs::remove_dir(&dir))
        } else if meta.is_dir() {
            std::fs::remove_dir_all(&dir)
        } else {
            std::fs::remove_file(&dir)
        };
        done.map(|_| true)
            .map_err(|e| format!("Could not delete {}: {e}", dir.display()))
    }

    /// Allow an app to do something, or take that back. Today the only thing is "computer":
    /// asking OpenDive to carry out a task.
    pub fn allow(&self, name: &str, what: &str, on: bool) -> Result<Manifest, String> {
        if !ALLOWABLE.contains(&what) {
            let shown: String = what.chars().take(40).collect();
            return Err(format!(
                "\"{shown}\" is not something a mini app can be allowed. The only choice is \
                 \"computer\"."
            ));
        }
        let _guard = self.inner.lock.lock();
        let mut manifest = self.manifest(name).ok_or_else(|| no_app(name))?;
        manifest.allowed.retain(|a| a != what);
        if on {
            manifest.allowed.push(what.to_string());
        }
        self.write_manifest(&manifest)?;
        Ok(manifest)
    }

    /// Put a sound file into an app's `files` folder, where the app plays it as
    /// "files/<file_name>". Sound files only, at most `MAX_FILE_BYTES`.
    pub fn add_file(&self, name: &str, file_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        check_file_name(file_name)?;
        if bytes.is_empty() {
            return Err("The file is empty.".to_string());
        }
        if bytes.len() > MAX_FILE_BYTES {
            return Err(format!(
                "The file is larger than {} MB.",
                MAX_FILE_BYTES / (1024 * 1024)
            ));
        }
        let _guard = self.inner.lock.lock();
        if self.manifest(name).is_none() {
            return Err(no_app(name));
        }
        let dir = self.app_dir(name).join("files");
        refuse_link(&dir)?;
        make_dir(&dir)?;
        let path = dir.join(file_name);
        refuse_link(&path)?;
        write_atomic(&path, bytes)?;
        Ok(path)
    }

    /// The names of the sound files an app has, in order.
    pub fn files(&self, name: &str) -> Vec<String> {
        if !valid_name(name) {
            return Vec::new();
        }
        let Ok(entries) = std::fs::read_dir(self.app_dir(name).join("files")) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| check_file_name(n).is_ok())
            .filter(|n| self.real_file(name, &["files", n]).is_some())
            .collect();
        names.sort();
        names
    }

    /// What `app.json` says, when the app is there. Cheaper than `get`.
    pub fn manifest(&self, name: &str) -> Option<Manifest> {
        let path = self.real_file(name, &["app.json"])?;
        let text = read_capped(&path, MANIFEST_MAX)?;
        let mut manifest: Manifest = serde_json::from_slice(&text).ok()?;
        // The folder's name is the app's name. A manifest that says otherwise is not trusted.
        if manifest.name != name {
            return None;
        }
        // The file may have been changed by hand. What comes out is held to the rules that
        // `save` and `allow` write by, so a list or a terminal can show it as it is.
        manifest.about = one_line(&manifest.about, ABOUT_MAX);
        manifest.request = clip(&visible(manifest.request.trim()), REQUEST_MAX);
        manifest.needs = known(&crate::names::NEEDS, &manifest.needs);
        manifest.allowed = known(&ALLOWABLE, &manifest.allowed);
        Some(manifest)
    }

    /// The real path of a file inside an app's own folder. None when it is missing, when a
    /// name is not plain, or when a link leads out of the folder.
    pub(crate) fn real_file(&self, name: &str, rel: &[&str]) -> Option<PathBuf> {
        if !valid_name(name) || rel.is_empty() || !rel.iter().all(|s| plain_segment(s)) {
            return None;
        }
        let root = std::fs::canonicalize(&self.inner.dir).ok()?.join(name);
        let mut path = self.app_dir(name);
        path.extend(rel);
        let real = std::fs::canonicalize(&path).ok()?;
        (real.starts_with(&root) && real.is_file()).then_some(real)
    }

    fn app_dir(&self, name: &str) -> PathBuf {
        self.inner.dir.join(name)
    }

    fn write_manifest(&self, manifest: &Manifest) -> Result<(), String> {
        let text = serde_json::to_string_pretty(manifest).unwrap_or_default();
        write_atomic(
            &self.app_dir(&manifest.name).join("app.json"),
            text.as_bytes(),
        )
    }
}

fn no_app(name: &str) -> String {
    let shown: String = name.chars().take(60).collect();
    format!("There is no mini app called \"{shown}\".")
}

/// An error that starts with a capital letter and ends with a full stop.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out: String = first.to_uppercase().chain(chars).collect();
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// The needs in a fixed order with nothing twice, or what is wrong with them.
fn clean_needs(needs: &[String]) -> Result<Vec<String>, String> {
    if let Some(bad) = needs.iter().find(|n| !valid_need(n)) {
        let shown: String = bad.chars().take(40).collect();
        return Err(format!(
            "\"{shown}\" is not something a mini app can need. The choices are camera, \
             microphone, sound, notify and computer."
        ));
    }
    Ok(known(&crate::names::NEEDS, needs))
}

/// The words of `given` that are in `choices`, in the order of `choices`, each once.
fn known(choices: &[&str], given: &[String]) -> Vec<String> {
    choices
        .iter()
        .filter(|choice| given.iter().any(|g| g == *choice))
        .map(|choice| choice.to_string())
        .collect()
}

/// At most `max` characters.
pub(crate) fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// True for a character that is not seen but changes how the text around it is shown or
/// read: control characters, the marks that turn the direction of writing, characters with no
/// width, line and paragraph separators, and the tag characters that can hide words from a
/// person while a model still reads them. The two joiners that real writing and emoji need
/// (U+200C, U+200D) are left alone.
pub(crate) fn unseen(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}'
        )
}

/// The text with every unseen character but line breaks and tabs turned into a space.
fn visible(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            c if unseen(c) => ' ',
            c => c,
        })
        .collect()
}

/// One line: line breaks, control characters and other unseen marks become spaces.
pub(crate) fn one_line(text: &str, max: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if unseen(c) { ' ' } else { c })
        .collect();
    let joined = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&joined, max)
}

/// The time on the wall clock, in milliseconds since 1970.
fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Read a file that is at most `max` bytes. None when it is larger or cannot be read.
pub(crate) fn read_capped(path: &Path, max: u64) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    std::fs::read(path).ok()
}

/// Create a folder (and its parents) that only the user can enter.
pub(crate) fn make_dir(dir: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| format!("Could not create {}: {e}", dir.display()))
}

/// Writing through a link could land outside the apps folder, so a link is an error.
fn refuse_link(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "{} is a link. Remove it and try again.",
            path.display()
        )),
        _ => Ok(()),
    }
}

/// Write a whole file: under a temporary name first, then renamed over the real one. The
/// temporary name starts with a dot, which no route of the server ever serves.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = write_private(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path));
    written.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Could not write {}: {e}", path.display())
    })
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_made_one_line_and_clipped() {
        assert_eq!(one_line("  a\n b\t\u{7}c  ", 99), "a b c");
        assert_eq!(one_line("abcdef", 3), "abc");
        assert_eq!(
            one_line("open\u{202e} the\u{200b}notes\u{2028}now\u{e0061}", 99),
            "open the notes now"
        );
        // The joiners that emoji and some scripts are written with stay.
        assert_eq!(one_line("a\u{200d}b\u{200c}c", 99), "a\u{200d}b\u{200c}c");
        assert_eq!(visible("a\u{1b}b\nc\td\u{feff}"), "a b\nc\td ");
        assert_eq!(clip("h\u{e9}llo", 2), "h\u{e9}");
    }

    #[test]
    fn an_error_reads_as_a_sentence() {
        assert_eq!(sentence("the name is bad"), "The name is bad.");
        assert_eq!(sentence("Done."), "Done.");
    }

    #[test]
    fn needs_come_out_in_one_order_without_repeats() {
        let needs = ["sound", "camera", "sound"].map(String::from);
        assert_eq!(clean_needs(&needs).unwrap(), ["camera", "sound"]);
        assert!(clean_needs(&["gps".to_string()]).is_err());
    }
}
