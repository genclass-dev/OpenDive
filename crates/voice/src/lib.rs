// OpenDive's speech path: from a voice to the first action as fast as possible.
//
// How the time is won:
// 1. The recogniser streams: words arrive while the person is still speaking (`stt`,
//    `realtime`), so nothing is uploaded and transcribed after the fact.
// 2. The moment the speaker pauses, the model is started on the words heard so far, in a
//    session that may not act yet (`spec`, `opendive_core::engine::Hold`). When the recogniser
//    confirms the final text and it is the same, the session is released and its first action
//    runs at once. When it differs, the early work is thrown away unseen and a normal session
//    starts on the real text.
// 3. Connections to the recogniser and to the model are opened before they are needed.
//
// Invariants: nothing acts on words that were not confirmed as the final text; audio goes only
// to the recogniser the caller configured; keys never appear in errors or logs.

pub mod audio;
pub mod batch;
pub mod mic;
pub mod pipeline;
pub mod realtime;
pub mod setup;
pub mod speak;
pub mod spec;
pub mod stt;
pub mod vad;

/// All audio inside OpenDive is mono, 16-bit, at this rate (what streaming recognisers take).
pub const SAMPLE_RATE: u32 = 24_000;
/// Samples in one 20 ms frame.
pub const FRAME: usize = 480;

pub use pipeline::{AudioSink, Turn, TurnOpts, TurnResult, TurnTiming, VoiceEvent};
pub use spec::Ending;
pub use stt::{Paired, SttEvent, Transcriber, Utterance};
