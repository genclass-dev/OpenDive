// Audio helpers: reading test recordings, converting to the internal format (mono, 16-bit,
// `SAMPLE_RATE`), and packing audio for an upload.

use std::path::Path;

use crate::SAMPLE_RATE;

/// Read a recording as internal samples. `.wav` files (16-bit PCM, any rate, any channel
/// count) are converted; any other file is taken as raw mono 16-bit little-endian samples
/// already at `SAMPLE_RATE`.
pub fn read_file(path: &Path) -> Result<Vec<i16>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let is_wav = bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE";
    if is_wav {
        parse_wav(&bytes)
    } else {
        Ok(bytes_to_samples(&bytes))
    }
}

pub fn bytes_to_samples(bytes: &[u8]) -> Vec<i16> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs.iter().map(|b| i16::from_le_bytes(*b)).collect()
}

pub fn samples_to_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// A complete WAV file holding `samples`.
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    out.extend_from_slice(&samples_to_bytes(samples));
    out
}

fn parse_wav(bytes: &[u8]) -> Result<Vec<i16>, String> {
    let mut at = 12;
    let mut format: Option<(u16, u16, u32, u16)> = None;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32::from_le_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]])
            as usize;
        let body = at + 8;
        let end = body.saturating_add(len).min(bytes.len());
        if id == b"fmt " && end - body >= 16 {
            let b = &bytes[body..end];
            format = Some((
                u16::from_le_bytes([b[0], b[1]]),
                u16::from_le_bytes([b[2], b[3]]),
                u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
                u16::from_le_bytes([b[14], b[15]]),
            ));
        } else if id == b"data" {
            let (kind, channels, rate, bits) =
                format.ok_or("the WAV file has no format before its data")?;
            if !(kind == 1 || kind == 0xFFFE) || bits != 16 || channels == 0 || rate == 0 {
                return Err(format!(
                    "only 16-bit PCM WAV files are read (this one: format {kind}, {bits} bits)"
                ));
            }
            let interleaved = bytes_to_samples(&bytes[body..end]);
            let mono = downmix(&interleaved, channels as usize);
            return Ok(Resampler::new(rate).run(&mono));
        }
        at = body.saturating_add(len).saturating_add(len & 1);
    }
    Err("the WAV file has no audio data".into())
}

/// Average the channels of interleaved audio into one.
pub fn downmix(interleaved: &[i16], channels: usize) -> Vec<i16> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks_exact(channels)
        .map(|f| (f.iter().map(|&s| s as i32).sum::<i32>() / channels as i32) as i16)
        .collect()
}

/// Converts mono audio at any rate to `SAMPLE_RATE`, piece by piece.
///
/// A windowed-sinc filter: everything above half the lower of the two rates is removed before
/// the samples are taken, so the highs of a 48 kHz microphone neither fold back into the
/// speech band (which a recogniser hears as noise on every consonant) nor get dulled along
/// with it. The output runs `reach` source samples (about a millisecond) behind the input.
pub struct Resampler {
    from: u32,
    /// Source samples per output sample.
    step: f64,
    /// How far the filter reaches to each side, in source samples.
    reach: usize,
    /// Filter weights for `PHASES + 1` positions between two source samples, `2 * reach + 1`
    /// weights each.
    table: Vec<f32>,
    /// Source samples still within reach, after `reach` zeros that stand for the time before
    /// the first one.
    buf: Vec<f32>,
    /// Where the next output sample lies, in source samples from the start of `buf`.
    pos: f64,
}

/// Zero crossings of the filter to each side: more is a sharper cut and more work.
const ZEROS: f64 = 12.0;
/// Filter positions kept between two source samples; positions in between are interpolated.
const PHASES: usize = 64;

impl Resampler {
    pub fn new(from: u32) -> Self {
        let from = from.max(1);
        let step = from as f64 / SAMPLE_RATE as f64;
        // The cut, in cycles per source sample: just under half the lower rate.
        let cut = 0.5 * (1.0 / step).min(1.0) * 0.94;
        let reach = (ZEROS / (2.0 * cut)).ceil() as usize;
        let taps = 2 * reach + 1;
        let mut table = Vec::with_capacity((PHASES + 1) * taps);
        for phase in 0..=PHASES {
            let offset = phase as f64 / PHASES as f64;
            let row: Vec<f64> = (0..taps)
                .map(|j| {
                    // Distance of this source sample from the output position.
                    let t = j as f64 - reach as f64 - offset;
                    let x = t / (reach as f64 + 1.0);
                    if x.abs() >= 1.0 {
                        return 0.0;
                    }
                    let a = std::f64::consts::TAU * cut * t;
                    let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
                    // A Blackman window.
                    let pi = std::f64::consts::PI;
                    let window = 0.42 + 0.5 * (pi * x).cos() + 0.08 * (2.0 * pi * x).cos();
                    2.0 * cut * sinc * window
                })
                .collect();
            // A steady level comes out at exactly the same level.
            let sum: f64 = row.iter().sum();
            table.extend(row.iter().map(|w| (w / sum) as f32));
        }
        Self {
            from,
            step,
            reach,
            table,
            buf: vec![0.0; reach],
            pos: reach as f64,
        }
    }

    /// Convert a whole recording.
    pub fn run(mut self, mono: &[i16]) -> Vec<i16> {
        let mut out = Vec::new();
        self.push(mono, &mut out);
        self.finish(&mut out);
        out
    }

    /// Convert `mono` and append the result to `out`.
    pub fn push(&mut self, mono: &[i16], out: &mut Vec<i16>) {
        if self.from == SAMPLE_RATE {
            out.extend_from_slice(mono);
            return;
        }
        self.buf.extend(mono.iter().map(|&s| s as f32));
        let taps = 2 * self.reach + 1;
        loop {
            let at = self.pos.floor();
            let first = at as usize - self.reach;
            if first + taps > self.buf.len() {
                break;
            }
            let phase = (self.pos - at) * PHASES as f64;
            let row = phase.floor() as usize;
            let blend = (phase - row as f64) as f32;
            let near = &self.table[row * taps..(row + 1) * taps];
            let far = &self.table[(row + 1) * taps..(row + 2) * taps];
            let mut v = 0.0f32;
            for ((x, a), b) in self.buf[first..first + taps].iter().zip(near).zip(far) {
                v += x * (a + (b - a) * blend);
            }
            out.push(v.round().clamp(-32768.0, 32767.0) as i16);
            self.pos += self.step;
        }
        // Forget what no later output can reach.
        let done = (self.pos.floor() as usize).saturating_sub(self.reach);
        if done > 0 {
            self.buf.drain(..done.min(self.buf.len()));
            self.pos -= done as f64;
        }
    }

    /// The recording is over: write the last samples, which were waiting for audio that will
    /// not come.
    pub fn finish(&mut self, out: &mut Vec<i16>) {
        if self.from != SAMPLE_RATE {
            let quiet = vec![0i16; self.reach];
            self.push(&quiet, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, ms: u32) -> Vec<i16> {
        (0..rate * ms / 1000)
            .map(|i| {
                ((i as f32 / rate as f32 * 300.0 * std::f32::consts::TAU).sin() * 8000.0) as i16
            })
            .collect()
    }

    #[test]
    fn a_wav_file_round_trips() {
        let samples = tone(SAMPLE_RATE, 50);
        assert_eq!(parse_wav(&wav(&samples)).unwrap(), samples);
    }

    #[test]
    fn other_rates_come_out_at_the_internal_rate() {
        for rate in [16_000u32, 44_100, 48_000] {
            let out = Resampler::new(rate).run(&tone(rate, 1000));
            let want = SAMPLE_RATE as i64;
            assert!(
                (out.len() as i64 - want).abs() <= 3,
                "{rate} Hz gave {} samples",
                out.len()
            );
            // Still a 300 Hz tone of about the same strength: count the upward zero crossings.
            let crossings = out.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
            assert!((298..=302).contains(&crossings), "{rate}: {crossings}");
            let peak = out.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!((6500..=8200).contains(&peak), "{rate}: peak {peak}");
        }
    }

    #[test]
    fn resampling_in_pieces_equals_resampling_at_once() {
        let audio = tone(48_000, 200);
        let whole = Resampler::new(48_000).run(&audio);
        let mut r = Resampler::new(48_000);
        let mut pieces = Vec::new();
        for piece in audio.chunks(441) {
            r.push(piece, &mut pieces);
        }
        r.finish(&mut pieces);
        assert_eq!(whole, pieces);
    }

    fn pure(rate: u32, hz: f32, ms: u32) -> Vec<i16> {
        (0..rate * ms / 1000)
            .map(|i| ((i as f32 / rate as f32 * hz * std::f32::consts::TAU).sin() * 8000.0) as i16)
            .collect()
    }

    /// The level of the steady middle of a signal.
    fn level(samples: &[i16]) -> f32 {
        let mid = &samples[samples.len() / 4..samples.len() * 3 / 4];
        (mid.iter().map(|s| (*s as f32).powi(2)).sum::<f32>() / mid.len() as f32).sqrt()
    }

    #[test]
    fn speech_frequencies_pass_and_what_would_fold_back_is_removed() {
        let full = level(&pure(SAMPLE_RATE, 1000.0, 300));
        for rate in [44_100u32, 48_000, 96_000] {
            // Consonants live up here; they must arrive at full strength.
            for hz in [300.0, 3_000.0, 7_000.0, 9_000.0] {
                let out = level(&Resampler::new(rate).run(&pure(rate, hz, 300)));
                assert!(
                    out > full * 0.95 && out < full * 1.05,
                    "{rate} Hz, {hz}: {out} of {full}"
                );
            }
            // Above half the internal rate: it would come out as a tone that was never
            // there.
            for hz in [13_500.0, 16_000.0, 20_000.0] {
                let out = level(&Resampler::new(rate).run(&pure(rate, hz, 300)));
                assert!(out < full * 0.01, "{rate} Hz, {hz}: {out} of {full}");
            }
        }
        // Going up (a 16 kHz recording): nothing is lost.
        let out = level(&Resampler::new(16_000).run(&pure(16_000, 3_000.0, 300)));
        assert!(out > full * 0.95, "{out} of {full}");
    }

    #[test]
    fn stereo_is_averaged() {
        assert_eq!(downmix(&[100, 300, -50, 50], 2), vec![200, 0]);
    }

    #[test]
    fn a_wav_with_extra_chunks_and_stereo_is_read() {
        // 48 kHz stereo with a LIST chunk before the data.
        let mono = tone(48_000, 100);
        let mut data = Vec::new();
        for s in &mono {
            data.extend_from_slice(&s.to_le_bytes());
            data.extend_from_slice(&s.to_le_bytes());
        }
        let mut f = Vec::new();
        f.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        f.extend_from_slice(&16u32.to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&2u16.to_le_bytes());
        f.extend_from_slice(&48_000u32.to_le_bytes());
        f.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
        f.extend_from_slice(&4u16.to_le_bytes());
        f.extend_from_slice(&16u16.to_le_bytes());
        f.extend_from_slice(b"LIST");
        f.extend_from_slice(&3u32.to_le_bytes());
        f.extend_from_slice(b"abc\0");
        f.extend_from_slice(b"data");
        f.extend_from_slice(&(data.len() as u32).to_le_bytes());
        f.extend_from_slice(&data);
        let out = parse_wav(&f).unwrap();
        assert!((out.len() as i64 - 2400).abs() <= 3, "{}", out.len());
    }
}
