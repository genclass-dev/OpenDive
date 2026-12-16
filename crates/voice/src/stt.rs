// The recogniser interface: audio in, text events out.

use async_trait::async_trait;
use tokio::sync::mpsc;

/// What a recogniser reports about the utterance in progress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SttEvent {
    /// Everything recognised so far (replaces the previous partial).
    Partial(String),
    /// The utterance is complete. Sent once, after `Utterance::finish`.
    Final(String),
    /// A second recogniser's text for the whole utterance, which may arrive before `Final`.
    /// If it says the same words that work was started on, that is confirmation enough.
    Check(String),
    /// The utterance cannot be recognised; no `Final` follows.
    Error(String),
}

/// A speech recogniser.
#[async_trait]
pub trait Transcriber: Send + Sync {
    /// A short name for logs and settings, for example "openai gpt-live-transcribe".
    fn name(&self) -> String;

    /// True when partial text arrives while the person is still speaking.
    fn streams(&self) -> bool;

    /// Open what can be opened ahead of the first utterance (a connection, a model).
    async fn warm(&self) {}

    /// Start one utterance. Never blocks: a failure to connect arrives as `SttEvent::Error`.
    /// Must be called inside a tokio runtime.
    fn begin(&self, events: mpsc::UnboundedSender<SttEvent>) -> Box<dyn Utterance>;
}

/// One utterance being recognised.
pub trait Utterance: Send {
    /// More audio: mono 16-bit samples at `SAMPLE_RATE`, any length.
    fn push(&mut self, samples: &[i16]);
    /// The speaker paused. A recogniser that can confirms what was said up to here, so the
    /// final text is ready sooner; the utterance goes on.
    fn pause(&mut self) {}
    /// The speaker has stopped: recognise what is left and send `Final`.
    fn finish(&mut self);
    /// Drop the utterance without a result.
    fn cancel(&mut self);
}

/// Two recognisers on the same audio. `first` streams text while the person speaks. `second`
/// needs nothing until the end (an upload), so keeping it ready costs nothing:
/// - if `first` fails before its final text, `second` recognises the utterance instead;
/// - with `race`, `second` is also asked at the end of every utterance, and its text is
///   passed on as `SttEvent::Check`. A complete recognition often arrives before the streaming
///   recogniser's own final text, which confirms the words sooner and trims the slow cases.
pub struct Paired {
    pub first: std::sync::Arc<dyn Transcriber>,
    pub second: std::sync::Arc<dyn Transcriber>,
    pub race: bool,
}

enum Relay {
    Push(Vec<i16>),
    Pause,
    Finish,
    Cancel,
}

struct RelayHandle(mpsc::UnboundedSender<Relay>);

impl Utterance for RelayHandle {
    fn push(&mut self, samples: &[i16]) {
        let _ = self.0.send(Relay::Push(samples.to_vec()));
    }
    fn pause(&mut self) {
        let _ = self.0.send(Relay::Pause);
    }
    fn finish(&mut self) {
        let _ = self.0.send(Relay::Finish);
    }
    fn cancel(&mut self) {
        let _ = self.0.send(Relay::Cancel);
    }
}

#[async_trait]
impl Transcriber for Paired {
    fn name(&self) -> String {
        if self.race {
            format!("{} + {}", self.first.name(), self.second.name())
        } else {
            self.first.name()
        }
    }

    fn streams(&self) -> bool {
        self.first.streams()
    }

    async fn warm(&self) {
        if self.race {
            tokio::join!(self.first.warm(), self.second.warm());
        } else {
            self.first.warm().await;
        }
    }

    fn begin(&self, events: mpsc::UnboundedSender<SttEvent>) -> Box<dyn Utterance> {
        let (a_tx, mut a_rx) = mpsc::unbounded_channel();
        let (b_tx, mut b_rx) = mpsc::unbounded_channel();
        let mut a = self.first.begin(a_tx);
        let mut b = self.second.begin(b_tx);
        let race = self.race;
        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            // Why the first recogniser gave up, once it has.
            let mut a_failed: Option<String> = None;
            // What the second one said, once it has.
            let mut b_result: Option<Result<String, ()>> = None;
            let mut b_asked = false;
            let mut finishing = false;
            let mut open = true;
            loop {
                tokio::select! {
                    cmd = rx.recv(), if open => match cmd {
                        Some(Relay::Push(samples)) => {
                            if a_failed.is_none() {
                                a.push(&samples);
                            }
                            b.push(&samples);
                        }
                        Some(Relay::Pause) => {
                            if a_failed.is_none() {
                                a.pause();
                            }
                        }
                        Some(Relay::Finish) => {
                            finishing = true;
                            if a_failed.is_none() {
                                a.finish();
                            }
                            if race || a_failed.is_some() {
                                b.finish();
                                b_asked = true;
                            }
                        }
                        Some(Relay::Cancel) => break,
                        // The handle is gone: carry on only if the end was asked for.
                        None if finishing => open = false,
                        None => break,
                    },
                    ev = a_rx.recv(), if a_failed.is_none() => match ev {
                        Some(ev @ SttEvent::Final(_)) => {
                            b.cancel();
                            let _ = events.send(ev);
                            return;
                        }
                        Some(SttEvent::Error(_)) | None => {
                            a_failed = Some(match ev {
                                Some(SttEvent::Error(e)) => e,
                                _ => "the recogniser stopped".into(),
                            });
                            match b_result.take() {
                                Some(Ok(text)) => {
                                    let _ = events.send(SttEvent::Final(text));
                                    return;
                                }
                                Some(Err(())) => {
                                    let _ = events.send(SttEvent::Error(a_failed.take().unwrap()));
                                    return;
                                }
                                None if finishing && !b_asked => {
                                    b.finish();
                                    b_asked = true;
                                }
                                None => {}
                            }
                        }
                        Some(ev) => {
                            let _ = events.send(ev);
                        }
                    },
                    ev = b_rx.recv(), if b_asked && b_result.is_none() => {
                        let said = match ev {
                            Some(SttEvent::Final(text)) => Ok(text),
                            Some(SttEvent::Partial(_)) | Some(SttEvent::Check(_)) => continue,
                            Some(SttEvent::Error(_)) | None => Err(()),
                        };
                        match (said, a_failed.take()) {
                            (Ok(text), Some(_)) => {
                                let _ = events.send(SttEvent::Final(text));
                                return;
                            }
                            // Both failed: the first one's reason is the one worth showing.
                            (Err(()), Some(e)) => {
                                let _ = events.send(SttEvent::Error(e));
                                return;
                            }
                            (Ok(text), None) => {
                                let _ = events.send(SttEvent::Check(text.clone()));
                                b_result = Some(Ok(text));
                            }
                            (Err(()), None) => b_result = Some(Err(())),
                        }
                    }
                }
            }
            a.cancel();
            b.cancel();
        });
        Box::new(RelayHandle(tx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::sync::Arc;

    /// A recogniser the test speaks for.
    #[derive(Default)]
    struct Puppet {
        tap: Mutex<Option<mpsc::UnboundedSender<SttEvent>>>,
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    struct PuppetUtt(Arc<Mutex<Vec<&'static str>>>);

    impl Utterance for PuppetUtt {
        fn push(&mut self, _: &[i16]) {
            let mut calls = self.0.lock();
            if calls.last() != Some(&"push") {
                calls.push("push");
            }
        }
        fn pause(&mut self) {
            self.0.lock().push("pause");
        }
        fn finish(&mut self) {
            self.0.lock().push("finish");
        }
        fn cancel(&mut self) {
            self.0.lock().push("cancel");
        }
    }

    #[async_trait]
    impl Transcriber for Puppet {
        fn name(&self) -> String {
            "puppet".into()
        }
        fn streams(&self) -> bool {
            true
        }
        fn begin(&self, events: mpsc::UnboundedSender<SttEvent>) -> Box<dyn Utterance> {
            *self.tap.lock() = Some(events);
            Box::new(PuppetUtt(self.calls.clone()))
        }
    }

    impl Puppet {
        fn says(&self, ev: SttEvent) {
            let _ = self.tap.lock().as_ref().unwrap().send(ev);
        }
        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().clone()
        }
    }

    fn pair(race: bool) -> (Arc<Puppet>, Arc<Puppet>, Paired) {
        let a = Arc::new(Puppet::default());
        let b = Arc::new(Puppet::default());
        let paired = Paired {
            first: a.clone(),
            second: b.clone(),
            race,
        };
        (a, b, paired)
    }

    async fn next(rx: &mut mpsc::UnboundedReceiver<SttEvent>) -> SttEvent {
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("no event")
            .expect("closed")
    }

    async fn tick() {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    #[tokio::test]
    async fn the_second_recogniser_is_left_alone_while_the_first_works() {
        let (a, b, paired) = pair(false);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = paired.begin(tx);
        utt.push(&[1, 2, 3]);
        utt.pause();
        a.says(SttEvent::Partial("open".into()));
        utt.finish();
        tick().await;
        a.says(SttEvent::Final("open notes".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Partial("open".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Final("open notes".into()));
        tick().await;
        assert_eq!(a.calls(), ["push", "pause", "finish"]);
        assert_eq!(b.calls(), ["push", "cancel"], "it only kept the audio");
    }

    #[tokio::test]
    async fn when_the_first_fails_the_second_recognises_the_same_audio() {
        // It fails while the person is still speaking.
        let (a, b, paired) = pair(false);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = paired.begin(tx);
        utt.push(&[1]);
        a.says(SttEvent::Error("cannot reach the recogniser".into()));
        tick().await;
        utt.push(&[2]);
        utt.finish();
        tick().await;
        assert_eq!(b.calls(), ["push", "finish"]);
        b.says(SttEvent::Final("open notes".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Final("open notes".into()));

        // It fails after the end, while its final text is awaited.
        let (a, b, paired) = pair(false);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = paired.begin(tx);
        utt.push(&[1]);
        utt.finish();
        tick().await;
        assert_eq!(b.calls(), ["push"]);
        a.says(SttEvent::Error(
            "the recogniser did not answer in time".into(),
        ));
        tick().await;
        assert_eq!(b.calls(), ["push", "finish"]);
        b.says(SttEvent::Final("open notes".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Final("open notes".into()));
    }

    #[tokio::test]
    async fn when_both_fail_the_first_reason_is_reported() {
        let (a, b, paired) = pair(false);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = paired.begin(tx);
        utt.push(&[1]);
        utt.finish();
        a.says(SttEvent::Error("first reason".into()));
        tick().await;
        b.says(SttEvent::Error("second reason".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Error("first reason".into()));
    }

    #[tokio::test]
    async fn in_a_race_the_second_text_is_a_check_and_the_first_stays_the_final() {
        let (a, b, paired) = pair(true);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = paired.begin(tx);
        utt.push(&[1]);
        utt.finish();
        tick().await;
        assert_eq!(a.calls(), ["push", "finish"]);
        assert_eq!(b.calls(), ["push", "finish"], "both are asked at the end");
        b.says(SttEvent::Final("Open Notes.".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Check("Open Notes.".into()));
        a.says(SttEvent::Final("open notes".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Final("open notes".into()));
    }

    #[tokio::test]
    async fn in_a_race_the_second_text_becomes_the_final_if_the_first_then_fails() {
        let (a, b, paired) = pair(true);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = paired.begin(tx);
        utt.push(&[1]);
        utt.finish();
        tick().await;
        b.says(SttEvent::Final("open notes".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Check("open notes".into()));
        a.says(SttEvent::Error("lost".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Final("open notes".into()));
        // And a failed check changes nothing.
        let (a, b, paired) = pair(true);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = paired.begin(tx);
        utt.push(&[1]);
        utt.finish();
        tick().await;
        b.says(SttEvent::Error("upload refused".into()));
        tick().await;
        a.says(SttEvent::Final("open notes".into()));
        assert_eq!(next(&mut rx).await, SttEvent::Final("open notes".into()));
    }

    #[tokio::test]
    async fn a_cancel_reaches_both() {
        let (a, b, paired) = pair(true);
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut utt = paired.begin(tx);
        utt.push(&[1]);
        utt.cancel();
        tick().await;
        assert_eq!(a.calls(), ["push", "cancel"]);
        assert_eq!(b.calls(), ["push", "cancel"]);
    }
}
