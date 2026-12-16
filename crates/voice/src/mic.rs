// The microphone (macOS and Windows), and a recording that stands in for one.
// Invariants: audio leaves this module only through the callback it was given; opening the
// microphone is the caller's decision (the system asks the person for permission the first
// time); dropping `Mic` stops the capture.

use std::time::Duration;

use crate::audio::Resampler;
use crate::{FRAME, SAMPLE_RATE};

/// Mono 16-bit audio at [`SAMPLE_RATE`], in whatever piece sizes the device delivers.
pub type OnAudio = Box<dyn FnMut(&[i16]) + Send + 'static>;

/// An open microphone. Capture stops when this is dropped.
pub struct Mic {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// What the device is called, for messages.
    pub device: String,
}

impl Drop for Mic {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Turns what a device delivers (any rate, any channel count) into mono at [`SAMPLE_RATE`].
// Only the systems with a microphone use it; the tests use it everywhere.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
struct Feed {
    channels: usize,
    resampler: Resampler,
    mono: Vec<i16>,
    out: Vec<i16>,
    on_audio: OnAudio,
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
impl Feed {
    fn new(rate: u32, channels: usize, on_audio: OnAudio) -> Self {
        Self {
            channels: channels.max(1),
            resampler: Resampler::new(rate),
            mono: Vec::new(),
            out: Vec::new(),
            on_audio,
        }
    }

    /// `samples` are interleaved, already 16-bit.
    fn push(&mut self, samples: impl Iterator<Item = i16>) {
        self.mono.clear();
        let mut sum = 0i32;
        let mut n = 0usize;
        for s in samples {
            sum += s as i32;
            n += 1;
            if n == self.channels {
                self.mono.push((sum / n as i32) as i16);
                sum = 0;
                n = 0;
            }
        }
        self.out.clear();
        self.resampler.push(&self.mono, &mut self.out);
        if !self.out.is_empty() {
            (self.on_audio)(&self.out);
        }
    }
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn from_f32(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0) as i16
}

impl Mic {
    /// Open the default input device and deliver its audio to `on_audio` until dropped.
    ///
    /// The first time a program does this the system asks the person whether it may use the
    /// microphone; a refusal shows up here as silence or as an error, depending on the system.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub fn open(on_audio: impl FnMut(&[i16]) + Send + 'static) -> Result<Mic, String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        use cpal::SampleFormat;

        let on_audio: OnAudio = Box::new(on_audio);
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<String, String>>();
        // The stream stays on the thread that made it: on some systems it may not move.
        let thread = std::thread::Builder::new()
            .name("opendive-mic".into())
            .spawn(move || {
                let open = || -> Result<(cpal::Stream, String), String> {
                    let device = cpal::default_host()
                        .default_input_device()
                        .ok_or("No microphone was found.")?;
                    let name = device
                        .description()
                        .map(|d| d.name().to_string())
                        .unwrap_or_else(|_| "microphone".into());
                    let config = device
                        .default_input_config()
                        .map_err(|e| format!("The microphone could not be opened: {e}"))?;
                    let rate: u32 = config.sample_rate() as _;
                    let channels = config.channels() as usize;
                    let format = config.sample_format();
                    let mut feed = Feed::new(rate, channels, on_audio);
                    let failed = |_: cpal::Error| {};
                    let stream = match format {
                        SampleFormat::F32 => device.build_input_stream(
                            config.into(),
                            move |d: &[f32], _: &_| feed.push(d.iter().map(|x| from_f32(*x))),
                            failed,
                            None,
                        ),
                        SampleFormat::I16 => device.build_input_stream(
                            config.into(),
                            move |d: &[i16], _: &_| feed.push(d.iter().copied()),
                            failed,
                            None,
                        ),
                        SampleFormat::U16 => device.build_input_stream(
                            config.into(),
                            move |d: &[u16], _: &_| {
                                feed.push(d.iter().map(|x| (*x as i32 - 32768) as i16))
                            },
                            failed,
                            None,
                        ),
                        SampleFormat::I32 => device.build_input_stream(
                            config.into(),
                            move |d: &[i32], _: &_| feed.push(d.iter().map(|x| (*x >> 16) as i16)),
                            failed,
                            None,
                        ),
                        SampleFormat::I8 => device.build_input_stream(
                            config.into(),
                            move |d: &[i8], _: &_| feed.push(d.iter().map(|x| (*x as i16) << 8)),
                            failed,
                            None,
                        ),
                        other => {
                            return Err(format!(
                                "The microphone records in a format OpenDive cannot read ({other})."
                            ))
                        }
                    }
                    .map_err(|e| format!("The microphone could not be opened: {e}"))?;
                    stream
                        .play()
                        .map_err(|e| format!("The microphone could not be started: {e}"))?;
                    Ok((stream, name))
                };
                match open() {
                    Ok((stream, name)) => {
                        let _ = ready_tx.send(Ok(name));
                        // Until the `Mic` is dropped.
                        let _ = stop_rx.recv();
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| format!("The microphone could not be opened: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(device)) => Ok(Mic {
                stop: Some(stop_tx),
                thread: Some(thread),
                device,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("The microphone did not answer.".into()),
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    pub fn open(_on_audio: impl FnMut(&[i16]) + Send + 'static) -> Result<Mic, String> {
        Err("OpenDive can use a microphone on macOS and Windows only.".into())
    }
}

/// Deliver a recording at speaking pace, as a microphone would, then `tail_ms` of silence.
/// For tests, demonstrations and measurements.
pub async fn play(samples: &[i16], tail_ms: u32, mut on_audio: impl FnMut(&[i16])) {
    let mut tick = tokio::time::interval(Duration::from_millis(
        FRAME as u64 * 1000 / SAMPLE_RATE as u64,
    ));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
    for frame in samples.chunks(FRAME) {
        tick.tick().await;
        on_audio(frame);
    }
    let silence = [0i16; FRAME];
    for _ in 0..(tail_ms as usize * SAMPLE_RATE as usize / 1000 / FRAME) {
        tick.tick().await;
        on_audio(&silence);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn stereo_at_another_rate_comes_out_mono_at_ours() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        let mut feed = Feed::new(
            48_000,
            2,
            Box::new(move |s| g.lock().unwrap().extend_from_slice(s)),
        );
        // One second of a steady level, left and right different: the mean comes out.
        let stereo: Vec<i16> = (0..48_000).flat_map(|_| [1000i16, 3000i16]).collect();
        for piece in stereo.chunks(960) {
            feed.push(piece.iter().copied());
        }
        let got = got.lock().unwrap();
        let want = SAMPLE_RATE as usize;
        // The filter holds back its reach (a millisecond or so) until more audio comes.
        assert!(
            got.len() >= want - 40 && got.len() <= want + 4,
            "{} samples",
            got.len()
        );
        let mid = got[got.len() / 2];
        assert!((1990..=2010).contains(&mid), "level {mid}");
    }

    #[test]
    fn loud_floats_do_not_wrap() {
        assert_eq!(from_f32(2.0), 32767);
        assert_eq!(from_f32(-2.0), -32767);
        assert_eq!(from_f32(0.0), 0);
    }

    #[tokio::test]
    async fn a_recording_is_delivered_whole_and_followed_by_silence() {
        let clip: Vec<i16> = (0..FRAME as i16 * 3 + 100).collect();
        let mut got = Vec::new();
        play(&clip, 40, |s| got.extend_from_slice(s)).await;
        assert_eq!(&got[..clip.len()], &clip[..]);
        assert_eq!(got.len(), clip.len() + 2 * FRAME);
        assert!(got[clip.len()..].iter().all(|s| *s == 0));
    }
}
