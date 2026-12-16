// Mini apps for a running engine: has them written by the configured model, keeps them next
// to the settings, and puts their page in front of the user (see `opendive_apps`).
// Invariants: a mini app is only ever written because the user asked (through the agent's
// `app` action or a command); one that is written anew never inherits the right to operate
// the computer from an older app of the same name; nothing here opens a camera or a
// microphone, the page does that after the user presses Start.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use opendive_apps::{Apps, Fix, Made, Manifest, Runner, Running, ServeOpts, Server};
use opendive_core::apps::AppBuilder;
use opendive_core::model::ModelProvider;

use crate::config::config_dir;

/// The folder the user's mini apps are kept in.
pub fn apps_dir() -> PathBuf {
    config_dir().join("apps")
}

/// Where the MediaPipe files are kept once they have been fetched.
pub fn vendor_dir() -> PathBuf {
    config_dir().join("cache").join("vendor")
}

/// The user's mini apps.
pub fn user_apps() -> Apps {
    Apps::at(apps_dir())
}

/// Where the pages of mini apps are served from.
#[derive(Clone)]
pub enum Host {
    /// Nowhere: apps are written and kept, not shown (practice desktops and tests).
    Nowhere,
    /// A process of its own, started with this command when none is running. It outlives the
    /// caller, so a page stays usable after a one-off command has ended.
    Process { exe: PathBuf, args: Vec<String> },
    /// This process, for a host that stays open. `runner` carries out what a mini app asks
    /// to have done on the computer; without one every such request is refused.
    Here { runner: Option<Arc<dyn Runner>> },
}

impl Host {
    /// The server as its own process, run by the program that is running now with `args`.
    pub fn own_process(args: &[&str]) -> Host {
        match std::env::current_exe() {
            Ok(exe) => Host::Process {
                exe,
                args: args.iter().map(|a| a.to_string()).collect(),
            },
            Err(_) => Host::Nowhere,
        }
    }
}

type Opener = Arc<dyn Fn(&str) -> std::result::Result<(), String> + Send + Sync>;

/// Writes, changes and shows mini apps.
pub struct Maker {
    model: Arc<dyn ModelProvider>,
    apps: Apps,
    host: Host,
    cache: PathBuf,
    /// The server, when it lives in this process.
    here: tokio::sync::Mutex<Option<Server>>,
    open: Opener,
}

impl Maker {
    pub fn new(model: Arc<dyn ModelProvider>, apps: Apps, host: Host) -> Self {
        Self {
            model,
            apps,
            host,
            cache: vendor_dir(),
            here: tokio::sync::Mutex::new(None),
            open: Arc::new(opendive_apps::open_in_browser),
        }
    }

    /// Keep fetched MediaPipe files in `dir` instead of the user's cache.
    pub fn caching_in(mut self, dir: PathBuf) -> Self {
        self.cache = dir;
        self
    }

    /// Show pages with `open` instead of the default browser.
    pub fn opening_with(
        mut self,
        open: impl Fn(&str) -> std::result::Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.open = Arc::new(open);
        self
    }

    pub fn apps(&self) -> &Apps {
        &self.apps
    }

    /// The app that was written for exactly these words before, if it is still there.
    pub fn made_for(&self, request: &str) -> Option<Manifest> {
        let want = plain(request);
        if want.is_empty() {
            return None;
        }
        self.apps
            .list()
            .into_iter()
            .find(|m| plain(&m.request) == want)
    }

    /// Have a new mini app written for `request` and keep it.
    pub async fn make(&self, request: &str) -> std::result::Result<Manifest, String> {
        let request = request.trim();
        if request.is_empty() {
            return Err("say what the mini app should do".into());
        }
        let made = opendive_apps::make(self.model.clone(), request, None).await?;
        // The name may be taken by an app that was written for something else. The new
        // program replaces it, but it does not get to keep what that one was allowed to do.
        let replaced = self
            .apps
            .get(&made.name)
            .is_some_and(|old| plain(&old.manifest.request) != plain(request));
        let mut manifest = self.apps.save(&made, request)?;
        if replaced {
            for what in manifest.allowed.clone() {
                manifest = self.apps.allow(&manifest.name, &what, false)?;
            }
        }
        Ok(manifest)
    }

    /// Have the app `name` rewritten: `change` is what the user wants different, or what
    /// went wrong when it ran. The name, the request and what it is allowed stay.
    pub async fn change(&self, name: &str, change: &str) -> std::result::Result<Manifest, String> {
        let app = self
            .apps
            .get(name)
            .ok_or_else(|| format!("there is no mini app named {name}"))?;
        let made = opendive_apps::make(
            self.model.clone(),
            &app.manifest.request,
            Some(Fix {
                code: &app.code,
                problem: change.trim(),
            }),
        )
        .await?;
        let made = Made {
            name: app.manifest.name.clone(),
            ..made
        };
        self.apps.save(&made, &app.manifest.request)
    }

    /// The address of the app's page, with the server started when it has to be. `None`
    /// when this maker shows nothing.
    pub async fn address(&self, name: &str) -> std::result::Result<Option<String>, String> {
        if self.apps.get(name).is_none() {
            return Err(format!("there is no mini app named {name}"));
        }
        match &self.host {
            Host::Nowhere => Ok(None),
            Host::Process { exe, args } => {
                let running = ensure_server(self.apps.dir(), exe, args).await?;
                Ok(Some(opendive_apps::url_for(&running, name)))
            }
            Host::Here { runner } => {
                let mut here = self.here.lock().await;
                if here.is_none() {
                    // Another program may already be serving this folder: use that one.
                    if let Some(running) = opendive_apps::running(self.apps.dir()) {
                        return Ok(Some(opendive_apps::url_for(&running, name)));
                    }
                    let server = Server::start(
                        self.apps.clone(),
                        ServeOpts {
                            port: 0,
                            cache_dir: self.cache.clone(),
                            runner: runner.clone(),
                            offline: false,
                        },
                    )
                    .await?;
                    *here = Some(server);
                }
                Ok(here.as_ref().map(|s| s.url_of(name)))
            }
        }
    }

    /// Put the app's page in front of the user. Gives the address, or `None` when this
    /// maker shows nothing.
    pub async fn show(&self, name: &str) -> std::result::Result<Option<String>, String> {
        let Some(url) = self.address(name).await? else {
            return Ok(None);
        };
        let open = self.open.clone();
        let address = url.clone();
        tokio::task::spawn_blocking(move || open(&address))
            .await
            .map_err(|e| e.to_string())??;
        Ok(Some(url))
    }
}

#[async_trait]
impl AppBuilder for Maker {
    async fn build(&self, request: &str) -> std::result::Result<String, String> {
        let (app, fresh) = match self.made_for(request) {
            Some(app) => (app, false),
            None => (self.make(request).await?, true),
        };
        let mut line = if fresh {
            format!("made the mini app \"{}\" ({})", app.name, app.about)
        } else {
            format!(
                "the mini app \"{}\" ({}) was made for this before",
                app.name, app.about
            )
        };
        match self.show(&app.name).await {
            Ok(Some(_)) => line.push_str(
                " and opened its page in the browser; it starts when the user presses Start there",
            ),
            Ok(None) => line.push_str("; it is saved but its page was not opened here"),
            Err(why) => line.push_str(&format!("; it is saved but its page did not open: {why}")),
        }
        if wants_computer(&app) {
            line.push_str(&format!(
                "; it may not operate the computer until the user runs: opendive apps allow {} computer",
                app.name
            ));
        }
        Ok(line)
    }
}

/// True when the app asks to operate the computer and the user has not allowed that yet.
pub fn wants_computer(app: &Manifest) -> bool {
    app.needs.iter().any(|n| n == "computer") && !app.allowed.iter().any(|a| a == "computer")
}

/// The running server for the apps in `dir`, started as its own process with `exe args` when
/// there is none. Waits until it answers.
pub async fn ensure_server(
    dir: &Path,
    exe: &Path,
    args: &[String],
) -> std::result::Result<Running, String> {
    if let Some(running) = opendive_apps::running(dir) {
        return Ok(running);
    }
    start_detached(exe, args)
        .map_err(|e| format!("the mini app server could not be started: {e}"))?;
    for _ in 0..120 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Some(running) = opendive_apps::running(dir) {
            return Ok(running);
        }
    }
    Err("the mini app server did not come up; run `opendive apps serve` to see why".into())
}

/// Start a program that keeps running after this one has ended: no terminal, no shared
/// input or output, and not in this program's group, so Ctrl-C here does not end it.
fn start_detached(exe: &Path, args: &[String]) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        cmd.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    cmd.spawn().map(|_| ())
}

/// The words of a request, lower case, with nothing between them but single spaces.
fn plain(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendive_core::fake::ScriptModel;

    const FOCUS: &str = "// name: focus-guard\n// about: Says do your work when you look away\n// needs: camera sound\nexport default async function (od) {\n  od.status(\"watching\");\n}\n";
    const HANDS: &str = "// name: focus-guard\n// about: Opens Notes when you wave\n// needs: camera computer\nexport default async function (od) {\n  od.status(\"waving\");\n}\n";

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "opendive-apps-{tag}-{}-{}",
            std::process::id(),
            opendive_core::clock::now_us()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn maker(replies: &[&str], dir: &Path, host: Host) -> Maker {
        let model = Arc::new(ScriptModel::new(replies.iter().copied()));
        Maker::new(model, Apps::at(dir.join("apps")), host).caching_in(dir.join("cache"))
    }

    #[tokio::test]
    async fn the_agent_gets_an_app_written_once_and_finds_it_again() {
        let dir = scratch("once");
        let m = maker(&[FOCUS], &dir, Host::Nowhere);
        let said = m.build("Say do your work when I look away").await.unwrap();
        assert!(
            said.starts_with("made the mini app \"focus-guard\""),
            "{said}"
        );
        assert!(said.contains("not opened here"), "{said}");
        // The same words again: no second model call (the script has no second reply).
        let said = m
            .build("say do your work, when I look away!")
            .await
            .unwrap();
        assert!(said.contains("was made for this before"), "{said}");
        assert_eq!(m.apps().list().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_new_app_does_not_inherit_what_an_older_one_of_its_name_was_allowed() {
        let dir = scratch("inherit");
        let m = maker(&[HANDS, HANDS, FOCUS], &dir, Host::Nowhere);
        let first = m.make("open Notes when I wave").await.unwrap();
        assert!(wants_computer(&first));
        m.apps().allow("focus-guard", "computer", true).unwrap();
        // The same wish written again keeps the permission.
        let again = m.make("open Notes when I wave").await.unwrap();
        assert!(again.allowed.iter().any(|a| a == "computer"));
        assert_eq!(again.version, first.version + 1);
        // Another wish that lands on the same name does not.
        let other = m.make("say do your work when I look away").await.unwrap();
        assert!(other.allowed.is_empty(), "{:?}", other.allowed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_change_keeps_the_name_and_the_request() {
        let dir = scratch("change");
        let renamed = FOCUS.replace("focus-guard", "something-else");
        let m = maker(&[FOCUS, &renamed], &dir, Host::Nowhere);
        m.make("say do your work when I look away").await.unwrap();
        let changed = m
            .change("focus-guard", "wait two seconds first")
            .await
            .unwrap();
        assert_eq!(changed.name, "focus-guard");
        assert_eq!(changed.request, "say do your work when I look away");
        assert_eq!(changed.version, 2);
        assert!(m.change("nothing", "x").await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_host_that_stays_open_serves_the_page_itself_and_opens_it() {
        let dir = scratch("here");
        let opened: Arc<parking_lot::Mutex<Vec<String>>> = Arc::default();
        let seen = opened.clone();
        let m = maker(&[FOCUS], &dir, Host::Here { runner: None }).opening_with(move |url| {
            seen.lock().push(url.to_string());
            Ok(())
        });
        let said = m.build("say do your work when I look away").await.unwrap();
        assert!(said.contains("opened its page in the browser"), "{said}");
        let urls = opened.lock().clone();
        assert_eq!(urls.len(), 1);
        assert!(urls[0].starts_with("http://127.0.0.1:"), "{}", urls[0]);
        assert!(urls[0].contains("/a/focus-guard/"), "{}", urls[0]);
        // The page really is there.
        let body = reqwest::get(urls[0].as_str())
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.to_lowercase().contains("<!doctype html"), "{body}");
        // A second app is shown by the same server.
        let again = m.address("focus-guard").await.unwrap().unwrap();
        assert_eq!(again, urls[0]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
