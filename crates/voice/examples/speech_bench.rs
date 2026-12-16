// Times a spoken request from the end of speech to the first action, on the practice desktop.
// Recordings are played to the recogniser at the speed they were spoken.
//
//   OPENAI_API_KEY=... cargo run --release --example speech_bench -- [options] name=file.wav ...
//
// `name` is a practice task from opendive-bench (note, settings, export, search, form, tabs, look)
// and the file a recording of someone saying that task.
// Options: --runs N, --mode early|plain|upload|all, --release-ms N (how long after the last
// sound the talk key is released), --hands-free, --model ID, --stt-model ID, --delay minimal|low

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use opendive_bench::{bench_config, scenarios, Scenario};
use opendive_core::clock::now_ms;
use opendive_core::engine::{Engine, EngineEvent, Status};
use opendive_core::overlay::{NullOverlay, Phase};
use opendive_runtime::config::Config;
use opendive_voice::batch::{Batch, BatchConfig};
use opendive_voice::realtime::{Realtime, RealtimeConfig};
use opendive_voice::vad::Vad;
use opendive_voice::{Transcriber, Turn, TurnOpts, FRAME, SAMPLE_RATE};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Race,
    Early,
    Plain,
    Upload,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Race => "early start + check",
            Mode::Early => "streaming + early start",
            Mode::Plain => "streaming",
            Mode::Upload => "upload when done",
        }
    }
}

struct Run {
    ok: bool,
    heard: String,
    ending: String,
    early_starts: u32,
    /// Milliseconds after the end of speech.
    final_ms: i64,
    first_action_ms: i64,
    done_ms: i64,
    /// Where the time went, for reading a run.
    detail: String,
}

fn median(mut v: Vec<i64>) -> i64 {
    if v.is_empty() {
        return 0;
    }
    v.sort();
    v[v.len() / 2]
}

#[tokio::main]
async fn main() {
    let mut runs = 3usize;
    let mut mode = "all".to_string();
    let mut release_ms = 150u64;
    let mut hands_free = false;
    let mut model = String::new();
    let mut stt_model = String::new();
    let mut delay = "minimal".to_string();
    let mut mid: Option<u32> = None;
    let mut clips: Vec<(String, PathBuf)> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().expect("the option needs a value");
        match a.as_str() {
            "--runs" => runs = value().parse().expect("--runs takes a number"),
            "--mode" => mode = value(),
            "--release-ms" => release_ms = value().parse().expect("--release-ms takes a number"),
            "--hands-free" => hands_free = true,
            "--model" => model = value(),
            "--stt-model" => stt_model = value(),
            "--delay" => delay = value(),
            "--mid" => mid = Some(value().parse().expect("--mid takes a number")),
            other => match other.split_once('=') {
                Some((name, file)) => clips.push((name.to_string(), PathBuf::from(file))),
                None => panic!("not understood: {other}"),
            },
        }
    }
    if clips.is_empty() {
        eprintln!("give at least one name=file.wav");
        std::process::exit(2);
    }
    let key = std::env::var("OPENAI_API_KEY").unwrap_or_default();
    if key.is_empty() {
        eprintln!("set OPENAI_API_KEY");
        std::process::exit(2);
    }

    let mut cfg = Config::default();
    cfg.provider.service = opendive_model::Service::OpenAi;
    cfg.provider.api_key = key.clone();
    cfg.speed = opendive_runtime::config::SpeedTier::Fastest;
    if !model.is_empty() {
        cfg.provider.model = model;
    }
    let llm = opendive_runtime::build_model(&cfg).expect("the model");
    println!("model: {}", llm.id());

    let mut rt = RealtimeConfig::openai(&key);
    rt.delay = delay;
    if !stt_model.is_empty() {
        rt.model = stt_model;
    }
    let streaming: Arc<dyn Transcriber> = Arc::new(Realtime::new(rt));
    let upload: Arc<dyn Transcriber> = Arc::new(Batch::new(BatchConfig {
        base_url: "https://api.openai.com/v1".into(),
        key,
        model: "gpt-transcribe".into(),
        language: String::new(),
        prompt: String::new(),
    }));
    println!("recognisers: {} / {}", streaming.name(), upload.name());

    let raced: Arc<dyn Transcriber> = Arc::new(opendive_voice::Paired {
        first: streaming.clone(),
        second: upload.clone(),
        race: true,
    });
    let modes: Vec<Mode> = match mode.as_str() {
        "race" => vec![Mode::Race],
        "fast" => vec![Mode::Race, Mode::Early],
        "early" => vec![Mode::Early],
        "plain" => vec![Mode::Plain],
        "upload" => vec![Mode::Upload],
        _ => vec![Mode::Race, Mode::Early, Mode::Plain, Mode::Upload],
    };
    let all = scenarios();
    let mut summary: Vec<(Mode, Vec<Run>)> = modes.iter().map(|m| (*m, Vec::new())).collect();
    for round in 0..runs {
        for (name, file) in &clips {
            let scenario = all
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("no practice task called {name}"));
            let audio = opendive_voice::audio::read_file(file).expect("the recording");
            for (mode, results) in summary.iter_mut() {
                let stt = match *mode {
                    Mode::Upload => &upload,
                    Mode::Race => &raced,
                    _ => &streaming,
                };
                let run = one(
                    scenario,
                    &audio,
                    llm.clone(),
                    stt.clone(),
                    *mode,
                    Knobs {
                        release_ms,
                        hands_free,
                        mid,
                    },
                )
                .await;
                println!(
                    "round {} {:9} {:24} final +{:4} ms  first action +{:4} ms  done +{:5} ms  {}{} heard: {:?}",
                    round + 1,
                    name,
                    mode.name(),
                    run.final_ms,
                    run.first_action_ms,
                    run.done_ms,
                    if run.ok { "ok " } else { "FAILED " },
                    if matches!(*mode, Mode::Early | Mode::Race) { format!("[{} x{}]", run.ending, run.early_starts) } else { String::new() },
                    run.heard,
                );
                println!("          {}", run.detail);
                results.push(run);
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
        }
    }
    println!(
        "\nafter the end of speech (median of {} runs each):",
        runs * clips.len()
    );
    for (mode, results) in &summary {
        let ok = results.iter().filter(|r| r.ok).count();
        println!(
            "  {:24} final text +{:4} ms   first action +{:4} ms   task done +{:5} ms   {}/{} correct",
            mode.name(),
            median(results.iter().map(|r| r.final_ms).collect()),
            median(results.iter().filter(|r| r.first_action_ms > 0).map(|r| r.first_action_ms).collect()),
            median(results.iter().filter(|r| r.ok).map(|r| r.done_ms).collect()),
            ok,
            results.len(),
        );
    }
}

/// How the request is ended and how eager the early start is.
#[derive(Clone, Copy)]
struct Knobs {
    release_ms: u64,
    hands_free: bool,
    mid: Option<u32>,
}

async fn one(
    s: &Scenario,
    audio: &[i16],
    llm: Arc<dyn opendive_core::model::ModelProvider>,
    stt: Arc<dyn Transcriber>,
    mode: Mode,
    knobs: Knobs,
) -> Run {
    let Knobs {
        release_ms,
        hands_free,
        mid,
    } = knobs;
    let platform = (s.build)();
    // The practice desktop has no pixels to send.
    let cfg = opendive_core::engine::EngineConfig {
        vision: opendive_core::engine::Vision::Off,
        ..bench_config()
    };
    let engine = Engine::new(Arc::new(platform.clone()), llm, Arc::new(NullOverlay), cfg);
    let mut events = engine.subscribe();
    // What a running app does while idle: keep both connections open.
    engine.warm();
    stt.warm().await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Where the speech ends in the recording.
    let mut probe = Vad::new();
    probe.push(audio);
    let speech_end = probe.speech_end_ms();
    let stop_at = if hands_free {
        u64::MAX
    } else {
        speech_end + release_ms
    };

    let mut opts = if hands_free {
        TurnOpts::hands_free()
    } else {
        TurnOpts::default()
    };
    opts.speculate = matches!(mode, Mode::Early | Mode::Race);
    // The other two rows are the path before this work: nothing starts until the text is final.
    opts.prepare = opts.speculate;
    if let Some(mid) = mid {
        opts.mid_starts = mid;
    }
    let (voice_tx, mut voice_rx) = tokio::sync::mpsc::unbounded_channel();
    let turn = Turn::begin(&engine, stt.as_ref(), opts, Some(voice_tx));
    let t0 = now_ms();
    let mut sent = 0usize;
    let mut released = false;
    // Play the recording, then silence (an open microphone), at the speed of speech.
    let total = audio.len() + (SAMPLE_RATE as usize) * 2;
    let silence = [0i16; FRAME];
    let feeder = async {
        while sent < total {
            let at_ms = sent as u64 * 1000 / SAMPLE_RATE as u64;
            if !released && at_ms >= stop_at {
                released = true;
                turn.end();
                break;
            }
            let due = t0 + at_ms + 20;
            let now = now_ms();
            if due > now {
                tokio::time::sleep(Duration::from_millis(due - now)).await;
            }
            if sent < audio.len() {
                let end = (sent + FRAME).min(audio.len());
                turn.push(&audio[sent..end]);
            } else {
                turn.push(&silence);
            }
            sent += FRAME;
        }
    };
    feeder.await;
    let spoke_until = t0 + speech_end + 20;
    let result = turn.result().await;
    // The words the model was last started on, when they are not letter for letter the final ones.
    let mut started_on = None;
    while let Ok(ev) = voice_rx.try_recv() {
        if let opendive_voice::VoiceEvent::Early(text) = ev {
            started_on = Some(text);
        }
    }
    let started_on = started_on.filter(|t| t.trim() != result.text.trim());
    let final_ms = result.timing.final_ms as i64 - spoke_until as i64;
    let mut first_action = 0i64;
    let mut done = 0i64;
    let mut ok = false;
    let rel = |t: u64| {
        if t == 0 {
            "-".to_string()
        } else {
            format!("{:+}", t as i64 - spoke_until as i64)
        }
    };
    let t = result.timing;
    let mut detail = match &started_on {
        Some(text) => format!("started on {text:?}; "),
        None => String::new(),
    };
    detail += &format!(
        "pause noticed {} early start {} (last {}) released/ended {} final {} go {}",
        rel(t.pause_ms),
        rel(t.first_early_ms),
        rel(t.last_early_ms),
        rel(t.end_ms),
        rel(t.final_ms),
        rel(t.go_ms)
    );
    if let Some(session) = result.session {
        let wait = async {
            loop {
                match events.recv().await {
                    Ok(EngineEvent::Phase(Phase::Acting)) if first_action == 0 => {
                        first_action = now_ms() as i64 - spoke_until as i64;
                    }
                    Ok(EngineEvent::Review { .. }) => engine.review(true),
                    Ok(EngineEvent::Turn(t)) if t.turn == 1 => {
                        detail.push_str(&format!(
                            "; model: first text {:.0} ms, first action ready {:.0} ms after asking",
                            t.first_text_ms, t.first_action_ms
                        ));
                    }
                    Ok(EngineEvent::Phase(Phase::Asking)) => engine.say("Nobody can answer right now. The task says everything you need: use your best judgement and finish it."),
                    Ok(EngineEvent::Finished(_)) => break,
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(60), wait).await;
        engine.stop();
        if let Ok(out) = session.await {
            done = now_ms() as i64 - spoke_until as i64;
            let check = (s.check)(&platform);
            ok = out.status == Status::Done && check.is_ok();
            if !ok {
                detail.push_str(&format!(
                    "; ended {:?}: {} / check: {:?}",
                    out.status,
                    out.summary,
                    check.err()
                ));
            }
        }
    }
    Run {
        ok,
        heard: result.error.unwrap_or(result.text),
        ending: format!(
            "{:?}{}",
            result.ending,
            if result.timing.checked {
                " by check"
            } else {
                ""
            }
        ),
        early_starts: result.timing.early_starts,
        final_ms,
        first_action_ms: first_action,
        done_ms: done,
        detail,
    }
}
