// A virtual desktop and a scripted model, so the whole loop can be run and timed on any OS
// without touching a real screen or a paid model.
// Invariants: nothing here reads the real screen or posts real input; the scene only changes
// through `input()`, `open_app()` and the test's own handler.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::clock::now_ms;
use crate::error::{Error, Result};
use crate::model::{ModelProvider, ModelRequest, ModelStats};
use crate::platform::{ElementAction, Guard, Platform};
use crate::types::{
    Display, Element, ElementId, Flags, Input, Os, PermissionKind, Permissions, Point, Rect, Role,
    ScreenChange, Shot, ShotOpts, Snapshot, SnapshotOpts, UserEvent, UserEventKind,
};

/// What the fake screen shows.
#[derive(Clone, Debug, Default)]
pub struct Scene {
    pub app: String,
    pub window: String,
    pub elements: Vec<Element>,
    pub focused: Option<ElementId>,
    pub secure_input: bool,
}

impl Scene {
    pub fn new(app: &str, window: &str) -> Self {
        Self {
            app: app.into(),
            window: window.into(),
            ..Default::default()
        }
    }

    /// Add an element laid out in a simple vertical list. Returns its id.
    pub fn add(&mut self, role: Role, label: &str) -> ElementId {
        let id = self.elements.iter().map(|e| e.id).max().unwrap_or(0) + 1;
        let y = 40 + self.elements.len() as i32 * 30;
        self.elements.push(Element {
            id,
            role,
            label: label.into(),
            value: None,
            rect: Rect::new(40, y, 200, 24),
            flags: Flags::default(),
            depth: 1,
        });
        id
    }

    pub fn get_mut(&mut self, id: ElementId) -> Option<&mut Element> {
        self.elements.iter_mut().find(|e| e.id == id)
    }

    pub fn remove(&mut self, id: ElementId) {
        self.elements.retain(|e| e.id != id);
        if self.focused == Some(id) {
            self.focused = None;
        }
    }

    pub fn at(&self, p: Point) -> Option<ElementId> {
        self.elements
            .iter()
            .rev()
            .find(|e| e.rect.contains(p))
            .map(|e| e.id)
    }

    fn focus(&mut self, id: Option<ElementId>) {
        for e in &mut self.elements {
            e.flags.set(Flags::FOCUSED, Some(e.id) == id);
        }
        self.focused = id;
    }
}

/// What a test's handler is told about an input, after the built-in behaviour ran.
pub struct Hit<'a> {
    pub input: &'a Input,
    /// The element under the pointer for pointer input.
    pub element: Option<ElementId>,
}

type Handler = Box<dyn FnMut(&mut Scene, &Hit) + Send>;

struct State {
    scene: Scene,
    seq: u64,
    inputs: Vec<Input>,
    opened: Vec<String>,
    urls: Vec<String>,
    handler: Option<Handler>,
    cursor: Point,
    /// What a screenshot returns, when this desktop has been given pixels: a JPEG and its size.
    pixels: Option<(Vec<u8>, u32, u32)>,
    /// Every screenshot asked for.
    shots: Vec<ShotOpts>,
}

type ScreenSink = Arc<dyn Fn(ScreenChange) + Send + Sync>;
type UserSink = Arc<dyn Fn(UserEvent) + Send + Sync>;

struct Shared {
    state: Mutex<State>,
    screen_sinks: Mutex<Vec<(u64, ScreenSink)>>,
    user_sinks: Mutex<Vec<(u64, UserSink)>>,
    next_sink: Mutex<u64>,
    /// How long the fake screen takes to show the effect of an input.
    react_ms: u64,
    /// How long a snapshot takes, to model a slow accessibility tree.
    snapshot_ms: u64,
    snapshots: std::sync::atomic::AtomicU32,
}

/// A `Platform` over a `Scene`. Built-in behaviour: clicking an editable element focuses it,
/// typing appends to the focused element's value, Enter and other keys do nothing unless the
/// handler reacts.
#[derive(Clone)]
pub struct FakePlatform {
    shared: Arc<Shared>,
}

struct SinkGuard {
    shared: Arc<Shared>,
    id: u64,
    user: bool,
}

impl Drop for SinkGuard {
    fn drop(&mut self) {
        if self.user {
            self.shared
                .user_sinks
                .lock()
                .retain(|(id, _)| *id != self.id);
        } else {
            self.shared
                .screen_sinks
                .lock()
                .retain(|(id, _)| *id != self.id);
        }
    }
}

impl FakePlatform {
    pub fn new(scene: Scene) -> Self {
        Self::with_timing(scene, 6, 0)
    }

    /// `react_ms`: delay between an input and the screen change it causes. `snapshot_ms`: time
    /// a snapshot takes.
    pub fn with_timing(scene: Scene, react_ms: u64, snapshot_ms: u64) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    scene,
                    seq: 0,
                    inputs: Vec::new(),
                    opened: Vec::new(),
                    urls: Vec::new(),
                    handler: None,
                    cursor: Point::default(),
                    pixels: None,
                    shots: Vec::new(),
                }),
                screen_sinks: Mutex::new(Vec::new()),
                user_sinks: Mutex::new(Vec::new()),
                next_sink: Mutex::new(1),
                react_ms,
                snapshot_ms,
                snapshots: std::sync::atomic::AtomicU32::new(0),
            }),
        }
    }

    /// React to inputs: called after the built-in behaviour, free to change the scene.
    pub fn on_input(&self, f: impl FnMut(&mut Scene, &Hit) + Send + 'static) {
        self.shared.state.lock().handler = Some(Box::new(f));
    }

    /// Give this desktop pixels: every screenshot from now on returns this JPEG, whatever
    /// part of the screen was asked for.
    pub fn set_pixels(&self, jpeg: Vec<u8>, width: u32, height: u32) {
        self.shared.state.lock().pixels = Some((jpeg, width, height));
    }

    /// Every screenshot that was asked for, in order.
    pub fn shots(&self) -> Vec<ShotOpts> {
        self.shared.state.lock().shots.clone()
    }

    /// How many times the screen was read.
    pub fn snapshots(&self) -> u32 {
        self.shared
            .snapshots
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn inputs(&self) -> Vec<Input> {
        self.shared.state.lock().inputs.clone()
    }

    pub fn opened(&self) -> Vec<String> {
        self.shared.state.lock().opened.clone()
    }

    pub fn urls(&self) -> Vec<String> {
        self.shared.state.lock().urls.clone()
    }

    pub fn scene(&self) -> Scene {
        self.shared.state.lock().scene.clone()
    }

    /// Change the scene from outside (as if another program did) and report the change.
    pub fn edit(&self, f: impl FnOnce(&mut Scene)) {
        f(&mut self.shared.state.lock().scene);
        self.changed();
    }

    /// Simulate real user input.
    pub fn user(&self, kind: UserEventKind) {
        let ev = UserEvent {
            kind,
            ts_ms: now_ms(),
        };
        let sinks: Vec<UserSink> = self
            .shared
            .user_sinks
            .lock()
            .iter()
            .map(|(_, s)| s.clone())
            .collect();
        for s in sinks {
            s(ev);
        }
    }

    fn changed(&self) {
        let shared = self.shared.clone();
        let delay = shared.react_ms;
        std::thread::spawn(move || {
            if delay > 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }
            let sinks: Vec<ScreenSink> = shared
                .screen_sinks
                .lock()
                .iter()
                .map(|(_, s)| s.clone())
                .collect();
            let ev = ScreenChange {
                ts_ms: now_ms(),
                dirty: None,
            };
            for s in sinks {
                s(ev);
            }
        });
    }

    fn sink_id(&self) -> u64 {
        let mut n = self.shared.next_sink.lock();
        *n += 1;
        *n
    }
}

impl Platform for FakePlatform {
    fn os(&self) -> Os {
        Os::Fake
    }

    fn permissions(&self) -> Permissions {
        Permissions {
            accessibility: true,
            screen_capture: true,
            microphone: true,
        }
    }

    fn request_permission(&self, _kind: PermissionKind) {}

    fn displays(&self) -> Vec<Display> {
        vec![Display {
            id: 1,
            bounds: Rect::new(0, 0, 1440, 900),
            scale: 1.0,
            refresh_hz: 60.0,
            main: true,
        }]
    }

    fn cursor(&self) -> Point {
        self.shared.state.lock().cursor
    }

    fn snapshot(&self, opts: &SnapshotOpts) -> Result<Snapshot> {
        self.shared
            .snapshots
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.shared.snapshot_ms > 0 {
            std::thread::sleep(Duration::from_millis(self.shared.snapshot_ms));
        }
        let mut st = self.shared.state.lock();
        st.seq += 1;
        let mut elements = st.scene.elements.clone();
        let truncated = elements.len() > opts.max_elements;
        elements.truncate(opts.max_elements);
        Ok(Snapshot {
            seq: st.seq,
            ts_ms: now_ms(),
            app: st.scene.app.clone(),
            window: st.scene.window.clone(),
            window_rect: Rect::new(20, 20, 1000, 700),
            screen: Rect::new(0, 0, 1440, 900),
            scale: 1.0,
            cursor: st.cursor,
            focused: st.scene.focused,
            elements,
            truncated,
            took_us: (self.shared.snapshot_ms * 1000) as u32,
        })
    }

    fn screenshot(&self, opts: &ShotOpts) -> Result<Shot> {
        let mut state = self.shared.state.lock();
        state.shots.push(opts.clone());
        let region = opts.region.unwrap_or(Rect::new(0, 0, 1440, 900));
        match &state.pixels {
            // Pixels it was given stand for whatever region was asked for.
            Some((jpeg, width, height)) => Ok(Shot {
                jpeg: jpeg.clone(),
                width: *width,
                height: *height,
                region,
            }),
            // A tiny valid-looking payload; the fake has no pixels.
            None => Ok(Shot {
                jpeg: vec![0xFF, 0xD8, 0xFF, 0xD9],
                width: 1440,
                height: 900,
                region: Rect::new(0, 0, 1440, 900),
            }),
        }
    }

    fn has_pixels(&self) -> bool {
        self.shared.state.lock().pixels.is_some()
    }

    fn watch_screen(&self, sink: Arc<dyn Fn(ScreenChange) + Send + Sync>) -> Result<Guard> {
        let id = self.sink_id();
        self.shared.screen_sinks.lock().push((id, sink));
        Ok(Box::new(SinkGuard {
            shared: self.shared.clone(),
            id,
            user: false,
        }))
    }

    fn watch_user(&self, sink: Arc<dyn Fn(UserEvent) + Send + Sync>) -> Result<Guard> {
        let id = self.sink_id();
        self.shared.user_sinks.lock().push((id, sink));
        Ok(Box::new(SinkGuard {
            shared: self.shared.clone(),
            id,
            user: true,
        }))
    }

    fn input(&self, input: &Input) -> Result<()> {
        {
            let mut st = self.shared.state.lock();
            st.inputs.push(input.clone());
            let mut element = None;
            match input {
                Input::Move { to } => st.cursor = *to,
                Input::Click { at, .. } => {
                    st.cursor = *at;
                    element = st.scene.at(*at);
                    let editable = element
                        .and_then(|id| st.scene.elements.iter().find(|e| e.id == id))
                        .is_some_and(|e| e.role.editable());
                    if editable {
                        st.scene.focus(element);
                    }
                }
                Input::Drag { to, .. } => st.cursor = *to,
                Input::Scroll { at, .. } => element = st.scene.at(*at),
                Input::Text { text } => {
                    if let Some(id) = st.scene.focused {
                        if let Some(e) = st.scene.get_mut(id) {
                            let mut v = e.value.take().unwrap_or_default();
                            v.push_str(text);
                            e.value = Some(v);
                        }
                    }
                }
                Input::KeyPress { .. } => {}
            }
            let st = &mut *st;
            if let Some(h) = st.handler.as_mut() {
                h(&mut st.scene, &Hit { input, element });
            }
        }
        self.changed();
        Ok(())
    }

    fn element_action(&self, id: ElementId, action: ElementAction) -> Result<()> {
        let center = {
            let st = self.shared.state.lock();
            st.scene
                .elements
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.rect.center())
        };
        let Some(at) = center else {
            return Err(Error::NotFound(format!("element {id}")));
        };
        match action {
            ElementAction::Press => self.input(&Input::Click {
                at,
                button: crate::types::MouseButton::Left,
                count: 1,
                mods: crate::types::Mods::NONE,
            }),
            ElementAction::Focus => {
                self.shared.state.lock().scene.focus(Some(id));
                self.changed();
                Ok(())
            }
            ElementAction::ShowMenu => Err(Error::Unsupported("menus in the fake backend")),
        }
    }

    fn secure_input(&self) -> bool {
        self.shared.state.lock().scene.secure_input
    }

    fn open_app(&self, name: &str) -> Result<()> {
        {
            let mut st = self.shared.state.lock();
            st.opened.push(name.to_string());
            st.scene.app = name.to_string();
        }
        self.changed();
        Ok(())
    }

    fn open_url(&self, url: &str) -> Result<()> {
        self.shared.state.lock().urls.push(url.to_string());
        self.changed();
        Ok(())
    }
}

/// A model that replies from a script, one reply per request, streamed in pieces.
pub struct ScriptModel {
    replies: Mutex<std::collections::VecDeque<String>>,
    requests: Mutex<Vec<ModelRequest>>,
    /// Delay before the first piece, in milliseconds.
    pub first_ms: u64,
    /// Delay between pieces.
    pub piece_ms: u64,
    /// Characters per piece.
    pub piece_len: usize,
    pub vision: bool,
}

impl ScriptModel {
    pub fn new<S: Into<String>>(replies: impl IntoIterator<Item = S>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().map(Into::into).collect()),
            requests: Mutex::new(Vec::new()),
            first_ms: 0,
            piece_ms: 0,
            piece_len: 7,
            vision: false,
        }
    }

    pub fn with_timing(mut self, first_ms: u64, piece_ms: u64) -> Self {
        self.first_ms = first_ms;
        self.piece_ms = piece_ms;
        self
    }

    /// Every request received so far.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().clone()
    }
}

#[async_trait]
impl ModelProvider for ScriptModel {
    fn id(&self) -> String {
        "script".into()
    }

    fn supports_vision(&self) -> bool {
        self.vision
    }

    async fn stream(
        &self,
        req: ModelRequest,
        out: UnboundedSender<String>,
        cancel: CancellationToken,
    ) -> Result<ModelStats> {
        let input_chars: usize =
            req.messages.iter().map(|m| m.text().len()).sum::<usize>() + req.system.len();
        self.requests.lock().push(req);
        let reply = self
            .replies
            .lock()
            .pop_front()
            .unwrap_or_else(|| "done \"script ended\"\n".to_string());
        if self.first_ms > 0 {
            tokio::select! {
                _ = cancel.cancelled() => return Err(Error::Cancelled),
                _ = tokio::time::sleep(Duration::from_millis(self.first_ms)) => {}
            }
        }
        let chars: Vec<char> = reply.chars().collect();
        let mut sent = 0usize;
        for piece in chars.chunks(self.piece_len.max(1)) {
            if cancel.is_cancelled() {
                break;
            }
            let s: String = piece.iter().collect();
            sent += s.len();
            if out.send(s).is_err() {
                break;
            }
            if self.piece_ms > 0 {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_millis(self.piece_ms)) => {}
                }
            } else {
                tokio::task::yield_now().await;
            }
        }
        Ok(ModelStats {
            input_tokens: (input_chars / 4) as u32,
            cached_input_tokens: 0,
            output_tokens: (sent / 4) as u32,
        })
    }
}
