// Speech or silence, from loudness alone. Used to notice the pause at the end of a request:
// that pause starts the early model request, and in hands-free mode a longer one ends the turn.
// The recogniser, not this detector, decides what was said.

use crate::SAMPLE_RATE;

/// Samples in one 10 ms window.
const WINDOW: usize = (SAMPLE_RATE / 100) as usize;
/// Never treat anything quieter than this as speech (dB relative to full scale).
const FLOOR_DB: f32 = -48.0;
/// Speech is at least this much louder than the background.
const ABOVE_NOISE_DB: f32 = 12.0;
/// How fast the background estimate may rise: 4 dB a second.
const RISE_DB_PER_WINDOW: f32 = 0.04;
/// Windows in a row before sound counts as speech (a click or a key press is shorter).
const ONSET_WINDOWS: u32 = 3;

pub struct Vad {
    carry: Vec<i16>,
    noise_db: f32,
    run: u32,
    heard: bool,
    /// Samples seen so far.
    position: u64,
    /// Sample position just after the last window with speech.
    speech_end: u64,
}

impl Default for Vad {
    fn default() -> Self {
        Self::new()
    }
}

impl Vad {
    pub fn new() -> Self {
        Self {
            carry: Vec::with_capacity(WINDOW),
            noise_db: -60.0,
            run: 0,
            heard: false,
            position: 0,
            speech_end: 0,
        }
    }

    /// A detector that already knows how loud the room is (from `noise_db` of another one).
    /// A new detector takes a couple of seconds to learn that, and until it has, it takes a
    /// room that is not silent for a voice.
    pub fn knowing(noise_db: f32) -> Self {
        Self {
            noise_db: noise_db.clamp(-80.0, -20.0),
            ..Self::new()
        }
    }

    /// The background level it has settled on, in dB relative to full scale.
    pub fn noise_db(&self) -> f32 {
        self.noise_db
    }

    /// Start over on a new stretch of audio in the same room.
    pub fn rewind(&mut self) {
        *self = Self::knowing(self.noise_db);
    }

    /// Feed audio. Returns true when this piece contained speech.
    pub fn push(&mut self, samples: &[i16]) -> bool {
        let mut voiced = false;
        let mut rest = samples;
        while !rest.is_empty() {
            let take = (WINDOW - self.carry.len()).min(rest.len());
            self.carry.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.carry.len() < WINDOW {
                break;
            }
            let level = level_db(&self.carry);
            self.carry.clear();
            self.position += WINDOW as u64;
            let threshold = (self.noise_db + ABOVE_NOISE_DB).max(FLOOR_DB);
            if level > threshold {
                self.run += 1;
                if self.run >= ONSET_WINDOWS {
                    self.heard = true;
                    self.speech_end = self.position;
                    voiced = true;
                }
            } else {
                self.run = 0;
            }
            // Follow the background: down quickly (a gap between words shows it), up slowly
            // (a voice does not stay loud for seconds without a gap; a fan or a room does).
            let level = level.max(-80.0);
            if level < self.noise_db {
                self.noise_db = 0.7 * self.noise_db + 0.3 * level;
            } else {
                self.noise_db = (self.noise_db + RISE_DB_PER_WINDOW).min(level);
            }
        }
        voiced
    }

    /// True once speech has been heard at all.
    pub fn heard_speech(&self) -> bool {
        self.heard
    }

    /// Milliseconds of audio since the last speech. Zero before any speech.
    pub fn silence_ms(&self) -> u32 {
        if !self.heard {
            return 0;
        }
        ((self.position - self.speech_end) * 1000 / SAMPLE_RATE as u64) as u32
    }

    /// Where the last speech ended, in milliseconds of audio from the start.
    pub fn speech_end_ms(&self) -> u64 {
        self.speech_end * 1000 / SAMPLE_RATE as u64
    }

    /// Milliseconds of audio seen so far.
    pub fn position_ms(&self) -> u64 {
        self.position * 1000 / SAMPLE_RATE as u64
    }
}

fn level_db(window: &[i16]) -> f32 {
    let sum: f64 = window.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum / window.len() as f64).sqrt();
    if rms < 1.0 {
        return -90.0;
    }
    (20.0 * (rms / 32768.0).log10()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(ms: u32, amplitude: f32) -> Vec<i16> {
        let n = (SAMPLE_RATE * ms / 1000) as usize;
        (0..n)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                ((t * 220.0 * std::f32::consts::TAU).sin() * amplitude) as i16
            })
            .collect()
    }

    fn hiss(ms: u32, amplitude: i16) -> Vec<i16> {
        let n = (SAMPLE_RATE * ms / 1000) as usize;
        let mut x = 12345u32;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 16) as i16 % amplitude.max(1)
            })
            .collect()
    }

    #[test]
    fn speech_then_silence_is_timed_from_the_last_sound() {
        let mut vad = Vad::new();
        assert!(!vad.push(&hiss(300, 40)));
        assert!(!vad.heard_speech());
        assert_eq!(vad.silence_ms(), 0);
        assert!(vad.push(&tone(500, 6000.0)));
        assert!(vad.heard_speech());
        assert!(!vad.push(&hiss(200, 40)));
        assert_eq!(vad.silence_ms(), 200);
        assert_eq!(vad.speech_end_ms(), 800);
        // Speaking again resets the pause.
        assert!(vad.push(&tone(100, 6000.0)));
        assert_eq!(vad.silence_ms(), 0);
    }

    #[test]
    fn a_click_is_not_speech() {
        let mut vad = Vad::new();
        vad.push(&hiss(200, 40));
        assert!(!vad.push(&tone(20, 20000.0)));
        vad.push(&hiss(100, 40));
        assert!(!vad.heard_speech());
    }

    #[test]
    fn steady_background_noise_is_not_speech() {
        let mut vad = Vad::new();
        // A loud room: the detector settles on it instead of calling it speech for ever.
        let mut any = false;
        for _ in 0..100 {
            any = vad.push(&hiss(100, 900));
        }
        assert!(!any, "after ten seconds the background is known");
        // A voice clearly above it still counts.
        assert!(vad.push(&tone(200, 9000.0)));
    }

    #[test]
    fn long_speech_with_gaps_stays_speech() {
        let mut vad = Vad::new();
        vad.push(&hiss(200, 40));
        // Half a minute of talking: bursts of sound with short gaps between them.
        for _ in 0..60 {
            assert!(vad.push(&tone(420, 5000.0)));
            vad.push(&hiss(80, 40));
        }
        assert!(vad.silence_ms() <= 80);
    }

    #[test]
    fn audio_may_arrive_in_any_piece_size() {
        let mut a = Vad::new();
        let mut b = Vad::new();
        let mut audio = hiss(100, 40);
        audio.extend(tone(300, 6000.0));
        audio.extend(hiss(250, 40));
        a.push(&audio);
        for piece in audio.chunks(77) {
            b.push(piece);
        }
        assert_eq!(a.heard_speech(), b.heard_speech());
        assert_eq!(a.speech_end_ms(), b.speech_end_ms());
    }
}
