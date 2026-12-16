// `opendive state`: print exactly what the model would read about the screen, and how long it
// took to produce. Read-only.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use opendive_core::clock::{now_ms, now_us};
use opendive_core::encode::{self, Encoder, ObsKind};
use opendive_core::types::{ScreenChange, ShotOpts, SnapshotOpts};
use opendive_runtime::native_platform;

use crate::term::{ms, Ui};

pub struct StateArgs {
    pub watch: bool,
    pub delay: f32,
    pub shot: Option<PathBuf>,
    pub no_text: bool,
    pub max: Option<usize>,
}

pub fn state(args: StateArgs, ui: Ui) -> i32 {
    if crate::screen_is_off() {
        return 2;
    }
    let platform = match native_platform() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("opendive: {e}");
            return 2;
        }
    };
    if args.delay > 0.0 {
        eprintln!(
            "{}",
            ui.dim(&format!(
                "reading the screen in {} s: switch to the app you want to see",
                args.delay
            ))
        );
        std::thread::sleep(Duration::from_secs_f32(args.delay));
    }
    let mut opts = SnapshotOpts::default();
    if args.no_text {
        opts.include_text = false;
    }
    if let Some(m) = args.max {
        opts.max_elements = m;
    }
    let t = now_us();
    let snap = match platform.snapshot(&opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{} cannot read the screen: {e}", ui.bad());
            return 2;
        }
    };
    let snapshot_us = now_us() - t;
    if ui.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&snap).unwrap_or_default()
        );
    } else {
        let t = now_us();
        let text = encode::full(platform.os(), &snap);
        let encode_us = now_us() - t;
        print!("{text}");
        eprintln!(
            "{}",
            ui.dim(&format!(
                "{} elements · read {} · encode {} · {} chars (about {} tokens)",
                snap.elements.len(),
                ms(snapshot_us as f32 / 1000.0),
                ms(encode_us as f32 / 1000.0),
                text.len(),
                text.len() / 4
            ))
        );
    }
    if let Some(path) = args.shot {
        let t = now_us();
        match platform.screenshot(&ShotOpts::default()) {
            Ok(shot) => match std::fs::write(&path, &shot.jpeg) {
                Ok(()) => eprintln!(
                    "{}",
                    ui.dim(&format!(
                        "screenshot {}x{} · {} kB · {} · {}",
                        shot.width,
                        shot.height,
                        shot.jpeg.len() / 1024,
                        ms((now_us() - t) as f32 / 1000.0),
                        path.display()
                    ))
                ),
                Err(e) => eprintln!("{} {}: {e}", ui.bad(), path.display()),
            },
            Err(e) => eprintln!("{} screenshot failed: {e}", ui.bad()),
        }
    }
    if !args.watch {
        return 0;
    }

    // Follow the screen: print what changes, the way the model receives it.
    let last_change = Arc::new(AtomicU64::new(0));
    let lc = last_change.clone();
    let guard = platform.watch_screen(Arc::new(move |c: ScreenChange| {
        lc.store(c.ts_ms.max(1), Ordering::Relaxed);
    }));
    let has_watch = guard.is_ok();
    if let Err(e) = &guard {
        eprintln!(
            "{} cannot watch for changes ({e}); polling every 250 ms instead",
            ui.amber("!")
        );
    }
    let mut enc = Encoder::new(platform.os());
    enc.observe(&snap);
    let mut seen = now_ms();
    eprintln!("{}", ui.dim("watching for changes; Ctrl-C to stop"));
    loop {
        if has_watch {
            // Wait for a change, then for the screen to go quiet for 40 ms.
            loop {
                let c = last_change.load(Ordering::Relaxed);
                if c > seen && now_ms().saturating_sub(c) >= 40 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        } else {
            std::thread::sleep(Duration::from_millis(250));
        }
        seen = now_ms();
        let t = now_us();
        let Ok(snap) = platform.snapshot(&opts) else {
            continue;
        };
        let snapshot_us = now_us() - t;
        let t = now_us();
        let obs = enc.observe(&snap);
        let encode_us = now_us() - t;
        if obs.kind == ObsKind::Same {
            continue;
        }
        print!("{}", obs.text);
        eprintln!(
            "{}",
            ui.dim(&format!(
                "read {} · encode {} · {} chars",
                ms(snapshot_us as f32 / 1000.0),
                ms(encode_us as f32 / 1000.0),
                obs.text.len()
            ))
        );
    }
}
