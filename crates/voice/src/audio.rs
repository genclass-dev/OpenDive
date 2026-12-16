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

/// Converts mono audio at any rate to `SAMPLE_RATE`, piece by piece. Linear interpolation,
/// with a short average first when the source rate is higher (enough for speech).
pub struct Resampler {
    from: u32,
    /// Position of the next output sample, in source samples, relative to `prev`.
    pos: f64,
    prev: f32,
    primed: bool,
    smooth: f32,
}

impl Resampler {
    pub fn new(from: u32) -> Self {
        Self {
            from: from.max(1),
            pos: 0.0,
            prev: 0.0,
            primed: false,
            smooth: 0.0,
        }
    }

    pub fn run(mut self, mono: &[i16]) -> Vec<i16> {
        let mut out = Vec::new();
        self.push(mono, &mut out);
        out
    }

    /// Convert `mono` and append the result to `out`.
    pub fn push(&mut self, mono: &[i16], out: &mut Vec<i16>) {
        if self.from == SAMPLE_RATE {
            out.extend_from_slice(mono);
            return;
        }
        let step = self.from as f64 / SAMPLE_RATE as f64;
        // One-pole low-pass when going down, so the highs do not fold back.
        let alpha = if step > 1.0 { (1.0 / step) as f32 } else { 1.0 };
        for &raw in mono {
            let x = if alpha < 1.0 {
                self.smooth += alpha * (raw as f32 - self.smooth);
                self.smooth
            } else {
                raw as f32
            };
            if !self.primed {
                self.prev = x;
                self.primed = true;
                self.smooth = x;
                continue;
            }
            // Output samples that fall between `prev` (at 0) and `x` (at 1).
            while self.pos < 1.0 {
                let v = self.prev + (x - self.prev) * self.pos as f32;
                out.push(v.round().clamp(-32768.0, 32767.0) as i16);
                self.pos += step;
            }
            self.pos -= 1.0;
            self.prev = x;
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
        assert_eq!(whole, pieces);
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
