// A scripted provider for tests and benchmarks.
//
// Role: answer each request with the next reply from a list, streamed in pieces with a
// configurable delay before the first piece and between pieces, and record every request.
// Invariants:
// - No network, no clock other than tokio's timer (so `tokio::time::pause` works in tests).
// - Cancellation is honoured between pieces and during every delay; the statistics returned
//   then count only what was actually sent.
// - When the script runs out the provider either starts again from the first reply
//   (`cycle(true)`, the default for benchmarks built with `Mock::repeating`) or returns
//   `Error::Model`.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use opendive_core::clock::now_ms;
use opendive_core::model::{ModelProvider, ModelRequest, ModelStats};
use opendive_core::{Error, Result};
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

/// One scripted reply.
#[derive(Clone, Debug, Default)]
pub struct MockReply {
    /// The pieces, sent in order. Their concatenation is the reply.
    pub pieces: Vec<String>,
    /// Wait before the first piece (the model's time to first token).
    pub first_delay: Duration,
    /// Wait before every later piece.
    pub piece_delay: Duration,
    /// Statistics to report. When `None`, tokens are estimated as one per four bytes.
    pub stats: Option<ModelStats>,
    /// When set, the stream fails with this message after all pieces were sent.
    pub error: Option<String>,
}

impl MockReply {
    /// A reply sent as one piece with no delay.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            pieces: vec![text.into()],
            ..Self::default()
        }
    }

    /// A reply cut into pieces of about `piece_chars` characters (never inside a character).
    pub fn chunked(text: &str, piece_chars: usize) -> Self {
        let n = piece_chars.max(1);
        let mut pieces = Vec::new();
        let mut cur = String::new();
        let mut count = 0;
        for ch in text.chars() {
            cur.push(ch);
            count += 1;
            if count == n {
                pieces.push(std::mem::take(&mut cur));
                count = 0;
            }
        }
        if !cur.is_empty() {
            pieces.push(cur);
        }
        Self {
            pieces,
            ..Self::default()
        }
    }

    /// Set both delays.
    pub fn with_delays(mut self, first: Duration, between: Duration) -> Self {
        self.first_delay = first;
        self.piece_delay = between;
        self
    }

    /// Report these statistics instead of an estimate.
    pub fn with_stats(mut self, stats: ModelStats) -> Self {
        self.stats = Some(stats);
        self
    }

    /// Fail with this message after the pieces.
    pub fn with_error(mut self, message: impl Into<String>) -> Self {
        self.error = Some(message.into());
        self
    }

    /// The whole reply text.
    pub fn full_text(&self) -> String {
        self.pieces.concat()
    }
}

/// A request the mock received, with the time it arrived.
#[derive(Clone, Debug)]
pub struct RecordedRequest {
    /// `opendive_core::clock::now_ms()` when `stream` was called.
    pub at_ms: u64,
    pub request: ModelRequest,
}

struct State {
    replies: Vec<MockReply>,
    next: usize,
    requests: Vec<RecordedRequest>,
    warmed: u32,
}

/// The scripted provider. Cheap to clone: clones share the script and the recording.
#[derive(Clone)]
pub struct Mock {
    state: Arc<Mutex<State>>,
    name: String,
    vision: bool,
    cycle: bool,
}

impl Default for Mock {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl Mock {
    /// A provider that plays `replies` once, in order.
    pub fn new(replies: Vec<MockReply>) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                replies,
                next: 0,
                requests: Vec::new(),
                warmed: 0,
            })),
            name: "mock".to_string(),
            vision: false,
            cycle: false,
        }
    }

    /// A provider that plays `replies` over and over.
    pub fn repeating(replies: Vec<MockReply>) -> Self {
        Self::new(replies).cycle(true)
    }

    /// A provider whose replies are whole texts with no delay.
    pub fn from_texts<I, S>(texts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::new(texts.into_iter().map(MockReply::text).collect())
    }

    /// Start again from the first reply when the script runs out.
    pub fn cycle(mut self, on: bool) -> Self {
        self.cycle = on;
        self
    }

    /// What `supports_vision` reports.
    pub fn vision(mut self, on: bool) -> Self {
        self.vision = on;
        self
    }

    /// The name after "mock:" in `id()`.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Add a reply to the end of the script.
    pub fn push(&self, reply: MockReply) {
        self.state.lock().replies.push(reply);
    }

    /// Every request received so far, oldest first.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().requests.clone()
    }

    /// How many requests were received.
    pub fn request_count(&self) -> usize {
        self.state.lock().requests.len()
    }

    /// How many times `warm` was called.
    pub fn warm_count(&self) -> u32 {
        self.state.lock().warmed
    }

    fn next_reply(&self, req: ModelRequest) -> Result<MockReply> {
        let mut st = self.state.lock();
        st.requests.push(RecordedRequest {
            at_ms: now_ms(),
            request: req,
        });
        if st.replies.is_empty() {
            return Err(Error::Model("mock: no replies were scripted".to_string()));
        }
        if st.next >= st.replies.len() {
            if !self.cycle {
                return Err(Error::Model(format!(
                    "mock: the script has {} replies and all were used",
                    st.replies.len()
                )));
            }
            st.next = 0;
        }
        let reply = st.replies[st.next].clone();
        st.next += 1;
        Ok(reply)
    }
}

/// Rough token count for text: one token per four bytes, at least one for non-empty text.
pub(crate) fn estimate_tokens(bytes: usize) -> u32 {
    if bytes == 0 {
        0
    } else {
        (bytes.div_ceil(4)).min(u32::MAX as usize) as u32
    }
}

fn request_bytes(req: &ModelRequest) -> usize {
    let mut n = req.system.len();
    for m in &req.messages {
        for p in &m.parts {
            if let opendive_core::model::Part::Text(t) = p {
                n += t.len();
            }
        }
    }
    n
}

#[async_trait]
impl ModelProvider for Mock {
    fn id(&self) -> String {
        format!("mock:{}", self.name)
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
        let input_bytes = request_bytes(&req);
        let reply = self.next_reply(req)?;
        let mut sent_bytes = 0usize;
        let mut stopped = false;
        for (i, piece) in reply.pieces.iter().enumerate() {
            let delay = if i == 0 {
                reply.first_delay
            } else {
                reply.piece_delay
            };
            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => { stopped = true; }
                    _ = tokio::time::sleep(delay) => {}
                }
            } else if cancel.is_cancelled() {
                stopped = true;
            }
            if stopped || out.send(piece.clone()).is_err() {
                stopped = true;
                break;
            }
            sent_bytes += piece.len();
        }
        if !stopped {
            if let Some(message) = &reply.error {
                return Err(Error::Model(message.clone()));
            }
            if let Some(stats) = reply.stats {
                return Ok(stats);
            }
        }
        Ok(ModelStats {
            input_tokens: estimate_tokens(input_bytes),
            cached_input_tokens: 0,
            output_tokens: estimate_tokens(sent_bytes),
        })
    }

    async fn warm(&self) {
        self.state.lock().warmed += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendive_core::model::Message;
    use tokio::sync::mpsc::unbounded_channel;

    fn req(text: &str) -> ModelRequest {
        ModelRequest {
            system: "sys".into(),
            messages: vec![Message::user(text)],
            max_tokens: 64,
            temperature: 0.0,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn streams_pieces_with_delays_and_records_requests() {
        let mock = Mock::new(vec![MockReply::chunked("click 12\ndone", 4)
            .with_delays(Duration::from_millis(300), Duration::from_millis(20))]);
        let (tx, mut rx) = unbounded_channel();
        let started = tokio::time::Instant::now();
        let stats = mock
            .stream(req("hello"), tx, CancellationToken::new())
            .await
            .unwrap();
        // 4 pieces: one first delay and three gaps.
        assert_eq!(started.elapsed(), Duration::from_millis(360));
        let mut got = Vec::new();
        while let Ok(p) = rx.try_recv() {
            got.push(p);
        }
        assert_eq!(got, vec!["clic", "k 12", "\ndon", "e"]);
        assert_eq!(stats.output_tokens, 4);
        let seen = mock.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].request.messages[0].text(), "hello");
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_stops_between_pieces() {
        let mock = Mock::new(vec![MockReply::chunked("abcdefgh", 2)
            .with_delays(Duration::from_millis(10), Duration::from_millis(100))]);
        let (tx, mut rx) = unbounded_channel();
        let cancel = CancellationToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            c2.cancel();
        });
        let stats = mock.stream(req("x"), tx, cancel).await.unwrap();
        let mut got = String::new();
        while let Ok(p) = rx.try_recv() {
            got.push_str(&p);
        }
        assert_eq!(got, "abcd");
        assert_eq!(stats.output_tokens, 1);
    }

    #[tokio::test]
    async fn script_end_is_an_error_unless_cycling() {
        let once = Mock::from_texts(["a"]);
        let (tx, _rx) = unbounded_channel();
        once.stream(req("1"), tx.clone(), CancellationToken::new())
            .await
            .unwrap();
        let err = once
            .stream(req("2"), tx.clone(), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Model(_)));
        assert_eq!(once.request_count(), 2);

        let looped = Mock::repeating(vec![MockReply::text("a"), MockReply::text("b")]);
        let (tx, mut rx) = unbounded_channel();
        for _ in 0..3 {
            looped
                .stream(req("q"), tx.clone(), CancellationToken::new())
                .await
                .unwrap();
        }
        let mut got = String::new();
        while let Ok(p) = rx.try_recv() {
            got.push_str(&p);
        }
        assert_eq!(got, "aba");
    }

    #[tokio::test]
    async fn scripted_error_and_stats() {
        let mock = Mock::new(vec![
            MockReply::text("ok").with_stats(ModelStats {
                input_tokens: 100,
                cached_input_tokens: 80,
                output_tokens: 7,
            }),
            MockReply::text("partial").with_error("boom"),
        ]);
        let (tx, _rx) = unbounded_channel();
        let stats = mock
            .stream(req("1"), tx.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            (
                stats.input_tokens,
                stats.cached_input_tokens,
                stats.output_tokens
            ),
            (100, 80, 7)
        );
        let err = mock
            .stream(req("2"), tx, CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "model error: boom");
    }
}
