// A health check: permissions, displays, how fast the screen can be read, and whether the
// model answers. Used by `opendive doctor` and by the app's first-run screen.
// Invariant: nothing here moves the pointer, types, or prints a key.

use std::sync::Arc;

use opendive_core::clock::now_us;
use opendive_core::encode;
use opendive_core::model::{Message, ModelProvider, ModelRequest};
use opendive_core::platform::Platform;
use opendive_core::types::{Display, Permissions, SnapshotOpts};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Serialize)]
pub struct ScreenProbe {
    pub app: String,
    pub window: String,
    pub elements: usize,
    /// Reading the accessibility tree, median of the runs, in milliseconds.
    pub snapshot_ms: f32,
    /// Turning it into text.
    pub encode_ms: f32,
    /// Size of the text the model reads.
    pub chars: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelProbe {
    pub id: String,
    pub vision: bool,
    pub ok: bool,
    pub error: String,
    /// Request sent to first text back, in milliseconds.
    pub first_text_ms: f32,
    pub total_ms: f32,
    pub reply: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub os: &'static str,
    pub permissions: Permissions,
    pub displays: Vec<Display>,
    pub screen: Option<ScreenProbe>,
    pub screen_error: String,
    pub model: Option<ModelProbe>,
    /// What has to be fixed before OpenDive can work, in plain words.
    pub problems: Vec<String>,
}

/// Read the frontmost window a few times and time it.
pub fn probe_screen(platform: &dyn Platform, runs: usize) -> opendive_core::Result<ScreenProbe> {
    let opts = SnapshotOpts::default();
    let mut times = Vec::new();
    let mut last = None;
    for _ in 0..runs.max(1) {
        let t = now_us();
        let snap = platform.snapshot(&opts)?;
        times.push(now_us() - t);
        last = Some(snap);
    }
    times.sort_unstable();
    let snap = last.expect("at least one run");
    let t = now_us();
    let text = encode::full(platform.os(), &snap);
    let encode_us = now_us() - t;
    Ok(ScreenProbe {
        app: snap.app.clone(),
        window: snap.window.clone(),
        elements: snap.elements.len(),
        snapshot_ms: times[times.len() / 2] as f32 / 1000.0,
        encode_ms: encode_us as f32 / 1000.0,
        chars: text.len(),
    })
}

/// Ask the model for one word and time the answer.
pub async fn probe_model(model: Arc<dyn ModelProvider>) -> ModelProbe {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let req = ModelRequest {
        system: "You are a connection test. Reply with exactly one word: ready".into(),
        messages: vec![Message::user("ping")],
        max_tokens: 64,
        temperature: 0.0,
    };
    let id = model.id();
    let vision = model.supports_vision();
    model.warm().await;
    let t = now_us();
    let m = model.clone();
    let handle = tokio::spawn(async move { m.stream(req, tx, CancellationToken::new()).await });
    let mut first = None;
    let mut reply = String::new();
    while let Some(piece) = rx.recv().await {
        if first.is_none() {
            first = Some(now_us() - t);
        }
        reply.push_str(&piece);
    }
    let total = now_us() - t;
    let result = handle.await;
    let error = match result {
        Ok(Ok(_)) => String::new(),
        Ok(Err(e)) => e.to_string(),
        Err(e) => e.to_string(),
    };
    ModelProbe {
        id,
        vision,
        ok: error.is_empty() && !reply.trim().is_empty(),
        error,
        first_text_ms: first.unwrap_or(0) as f32 / 1000.0,
        total_ms: total as f32 / 1000.0,
        reply: reply.trim().chars().take(80).collect(),
    }
}

/// The whole check. `model` is `None` when none could be built; say why in `model_error`.
pub async fn run(
    platform: Arc<dyn Platform>,
    model: Option<Arc<dyn ModelProvider>>,
    model_error: Option<String>,
) -> Report {
    let permissions = platform.permissions();
    let displays = platform.displays();
    let mut problems = Vec::new();
    if !permissions.accessibility {
        problems.push("Accessibility permission is off: OpenDive cannot read or control apps. Turn it on in System Settings > Privacy & Security > Accessibility.".to_string());
    }
    if !permissions.screen_capture {
        problems.push("Screen Recording permission is off: OpenDive cannot see screen changes or take screenshots (it falls back to fixed waits and text only). Turn it on in System Settings > Privacy & Security > Screen & System Audio Recording.".to_string());
    }
    let p = platform.clone();
    let (screen, screen_error) =
        match tokio::task::spawn_blocking(move || probe_screen(p.as_ref(), 5)).await {
            Ok(Ok(s)) => (Some(s), String::new()),
            Ok(Err(e)) => (None, e.to_string()),
            Err(e) => (None, e.to_string()),
        };
    let model = match model {
        Some(m) => Some(probe_model(m).await),
        None => None,
    };
    if let Some(e) = model_error {
        problems.push(e);
    }
    if let Some(m) = &model {
        if !m.ok {
            problems.push(format!(
                "The model did not answer: {}",
                if m.error.is_empty() {
                    "empty reply"
                } else {
                    &m.error
                }
            ));
        }
    }
    Report {
        os: platform.os().code(),
        permissions,
        displays,
        screen,
        screen_error,
        model,
        problems,
    }
}
