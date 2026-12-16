// A three-second tour of the overlay: every command once, then it exits by itself.
// Invariants: it never takes focus, never moves the real pointer and injects no input; the only
// clickable part is the pill. It exits with status 0 when the review countdown delivered its
// event and with 2 when it did not.
//
// Run: cargo run -p opendive-overlay --example demo

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use opendive_core::overlay::{MarkShape, Overlay, OverlayCmd, Phase};
use opendive_core::types::{Point, Rect};
use opendive_overlay::{NativeOverlay, OverlayEvent};

fn main() {
    opendive_overlay::run_app(|| {
        let approved = Arc::new(AtomicU32::new(0));
        let seen = approved.clone();
        let overlay = match NativeOverlay::new(Arc::new(move |ev: OverlayEvent| {
            println!("event: {ev:?}");
            if ev == OverlayEvent::ReviewApproved {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        })) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("overlay unavailable: {e}");
                std::process::exit(1);
            }
        };
        let send = |cmd: OverlayCmd| overlay.send(cmd);
        let wait = |ms: u64| sleep(Duration::from_millis(ms));

        send(OverlayCmd::Phase(Phase::Listening));
        send(OverlayCmd::Caption(Some("OpenDive overlay demo".into())));
        wait(300);

        send(OverlayCmd::Phase(Phase::Thinking));
        send(OverlayCmd::Cursor {
            to: Point::new(300, 320),
            ms: 0,
            click: false,
        });
        send(OverlayCmd::Caption(Some(
            "Looking for the Send button".into(),
        )));
        wait(350);

        send(OverlayCmd::Phase(Phase::Acting));
        send(OverlayCmd::Cursor {
            to: Point::new(700, 430),
            ms: 350,
            click: true,
        });
        send(OverlayCmd::Mark {
            rect: Rect::new(640, 405, 120, 50),
            shape: MarkShape::Box,
            label: Some("Send".into()),
        });
        send(OverlayCmd::Mark {
            rect: Rect::new(270, 300, 60, 40),
            shape: MarkShape::Circle,
            label: None,
        });
        send(OverlayCmd::Mark {
            rect: Rect::new(900, 520, 90, 30),
            shape: MarkShape::Arrow,
            label: Some("then here".into()),
        });
        wait(550);

        send(OverlayCmd::Phase(Phase::Paused));
        wait(200);
        send(OverlayCmd::Phase(Phase::Asking));
        send(OverlayCmd::Caption(Some(
            "Which account should this go from?".into(),
        )));
        wait(300);

        send(OverlayCmd::Phase(Phase::Review));
        send(OverlayCmd::Review {
            prompt: "Send this email to the whole team?".into(),
            seconds: 1,
        });
        wait(450);
        send(OverlayCmd::ClearMarks);
        send(OverlayCmd::Caption(None));
        wait(700);

        // The one-second countdown has run out by now and approved itself.
        send(OverlayCmd::ReviewClosed);
        send(OverlayCmd::Phase(Phase::Done));
        wait(350);
        send(OverlayCmd::Hide);
        wait(100);

        let n = approved.load(Ordering::SeqCst);
        println!("review approvals from the countdown: {n}");
        if n != 1 {
            std::process::exit(2);
        }
        drop(overlay);
        opendive_overlay::quit();
    })
}
