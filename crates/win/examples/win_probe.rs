// A read-only probe of the Windows backend: prints permissions and displays, times
// accessibility snapshots of whatever window is in the foreground, encodes one screenshot, and
// with --watch prints screen-change events for five seconds.
// Invariants: never posts input, never opens, moves or focuses anything; the screenshot is
// written to a temporary file only to check its size, then deleted. (--user installs the
// low-level input hooks for three seconds and only counts what they see.)
//
// Usage: cargo run -p opendive-win --example win_probe -- [--snapshots N] [--dump] [--watch]
//              [--user] [--no-shot] [--delay SECONDS] [--max-elements N] [--deadline MS]

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    win::run();
}

#[cfg(windows)]
mod win {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use opendive_core::platform::Platform;
    use opendive_core::types::{Flags, ShotOpts, SnapshotOpts, UserEventKind};
    use opendive_win::{elevated_foreground, WinPlatform};
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    struct Args {
        snapshots: usize,
        dump: bool,
        watch: bool,
        user: bool,
        shot: bool,
        delay: u64,
        max_elements: Option<usize>,
        deadline_ms: Option<u32>,
    }

    fn args() -> Args {
        let mut a = Args {
            snapshots: 10,
            dump: false,
            watch: false,
            user: false,
            shot: true,
            delay: 0,
            max_elements: None,
            deadline_ms: None,
        };
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--snapshots" => a.snapshots = it.next().and_then(|v| v.parse().ok()).unwrap_or(10),
                "--delay" => a.delay = it.next().and_then(|v| v.parse().ok()).unwrap_or(0),
                "--max-elements" => a.max_elements = it.next().and_then(|v| v.parse().ok()),
                "--deadline" => a.deadline_ms = it.next().and_then(|v| v.parse().ok()),
                "--dump" => a.dump = true,
                "--watch" => a.watch = true,
                "--user" => a.user = true,
                "--no-shot" => a.shot = false,
                other => eprintln!("unknown argument {other}"),
            }
        }
        a
    }

    /// CPU time used by this process so far (user + kernel).
    fn cpu_time() -> Duration {
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: the four out values outlive the call; the pseudo handle needs no closing.
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        }
        .is_ok();
        if !ok {
            return Duration::ZERO;
        }
        // FILETIME counts 100-nanosecond steps.
        let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
    }

    /// Width and height from a JPEG's frame header.
    fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
        if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
            return None;
        }
        let mut i = 2;
        while i + 9 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = data[i + 1];
            if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC
            {
                let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
                let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
                return Some((w, h));
            }
            let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
            i += 2 + len;
        }
        None
    }

    pub fn run() {
        let args = args();
        let t = Instant::now();
        let platform = match WinPlatform::new() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("could not create the backend: {e}");
                return;
            }
        };
        println!("backend created in {} us", t.elapsed().as_micros());

        let t = Instant::now();
        let perms = platform.permissions();
        println!(
            "permissions: accessibility={} screen_capture={} microphone={}  ({} us)",
            perms.accessibility,
            perms.screen_capture,
            perms.microphone,
            t.elapsed().as_micros()
        );
        let t = Instant::now();
        let displays = platform.displays();
        let display_us = t.elapsed().as_micros();
        for d in &displays {
            println!(
                "display {}: {}x{} at ({},{}) scale {} {} Hz{}",
                d.id,
                d.bounds.w,
                d.bounds.h,
                d.bounds.x,
                d.bounds.y,
                d.scale,
                d.refresh_hz,
                if d.main { " main" } else { "" }
            );
        }
        let t = Instant::now();
        let cursor = platform.cursor();
        let cursor_us = t.elapsed().as_micros();
        let t = Instant::now();
        let secure = platform.secure_input();
        let secure_us = t.elapsed().as_micros();
        let t = Instant::now();
        let elevated = elevated_foreground();
        println!(
            "displays() {display_us} us; cursor ({},{}) {cursor_us} us; secure_input {secure} {secure_us} us; elevated_foreground {elevated} {} us",
            cursor.x,
            cursor.y,
            t.elapsed().as_micros()
        );

        if args.delay > 0 {
            println!("waiting {} s before the snapshots...", args.delay);
            std::thread::sleep(Duration::from_secs(args.delay));
        }

        // Snapshots.
        if args.snapshots > 0 {
            let mut opts = SnapshotOpts::default();
            if let Some(m) = args.max_elements {
                opts.max_elements = m;
            }
            if let Some(d) = args.deadline_ms {
                opts.deadline_ms = d;
            }
            let mut times = Vec::new();
            let mut last = None;
            for i in 0..args.snapshots {
                match platform.snapshot(&opts) {
                    Ok(s) => {
                        let st = platform.last_snapshot_stats();
                        if i == 0 {
                            println!(
                                "snapshot 1: app {:?} window {:?} {}x{} elements {} visited {} calls {} (value reads {}) popups {} tree_read {} truncated {} took {} us",
                                s.app,
                                s.window,
                                s.window_rect.w,
                                s.window_rect.h,
                                s.elements.len(),
                                st.visited,
                                st.calls,
                                st.value_reads,
                                st.popups,
                                st.tree_read,
                                s.truncated,
                                s.took_us
                            );
                        }
                        times.push(s.took_us);
                        last = Some((s, st));
                    }
                    Err(e) => {
                        println!("snapshot failed: {e}");
                        break;
                    }
                }
            }
            if let Some((s, st)) = last {
                let first = times[0];
                let mut sorted = times.clone();
                sorted.sort_unstable();
                println!(
                    "snapshots: {} taken; elements {} (visited {}, calls {}, truncated {}); first {} us; min {} us, median {} us, max {} us",
                    sorted.len(),
                    s.elements.len(),
                    st.visited,
                    st.calls,
                    s.truncated,
                    first,
                    sorted[0],
                    sorted[sorted.len() / 2],
                    sorted[sorted.len() - 1]
                );
                let mut roles: BTreeMap<&'static str, usize> = BTreeMap::new();
                for e in &s.elements {
                    *roles.entry(e.role.code()).or_default() += 1;
                }
                let listing: Vec<String> = roles.iter().map(|(k, v)| format!("{k}={v}")).collect();
                println!(
                    "  roles: {}; focused {:?}; screen {}x{} scale {}; seq {}",
                    listing.join(" "),
                    s.focused,
                    s.screen.w,
                    s.screen.h,
                    s.scale,
                    s.seq
                );
                let ordered = s
                    .elements
                    .windows(2)
                    .filter(|w| w[1].rect.y + 48 < w[0].rect.y)
                    .count();
                let secure_with_value = s
                    .elements
                    .iter()
                    .filter(|e| e.flags.has(Flags::SECURE) && e.value.is_some())
                    .count();
                println!("  order breaks (expected none): {ordered}; secure fields with a value (must be 0): {secure_with_value}");
                if args.dump {
                    for e in &s.elements {
                        println!(
                            "  [{}] {} {:?}{} @{},{} {}x{} d{} f{:#x}",
                            e.id,
                            e.role.code(),
                            e.label,
                            e.value
                                .as_ref()
                                .map(|v| format!(" = {v:?}"))
                                .unwrap_or_default(),
                            e.rect.x,
                            e.rect.y,
                            e.rect.w,
                            e.rect.h,
                            e.depth,
                            e.flags.0
                        );
                    }
                }
            }
        }

        // One screenshot.
        if args.shot {
            let opts = ShotOpts::default();
            let t = Instant::now();
            match platform.screenshot(&opts) {
                Ok(shot) => {
                    let total = t.elapsed();
                    let st = platform.last_shot_stats();
                    let header = jpeg_size(&shot.jpeg);
                    let dir = std::env::var("OPENDIVE_PROBE_DIR")
                        .unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().into_owned());
                    let path = std::path::Path::new(&dir)
                        .join(format!("opendive-probe-{}.jpg", std::process::id()));
                    let on_disk = std::fs::write(&path, &shot.jpeg)
                        .ok()
                        .and_then(|_| std::fs::metadata(&path).ok())
                        .map(|m| m.len());
                    let _ = std::fs::remove_file(&path);
                    println!(
                        "screenshot 1: {}x{} px for region {}x{} at ({},{}), {} bytes (file {:?} bytes, deleted), JPEG header says {:?}; total {} us (includes starting the screenshot thread) = capture {} + encode {}",
                        shot.width,
                        shot.height,
                        shot.region.w,
                        shot.region.h,
                        shot.region.x,
                        shot.region.y,
                        shot.jpeg.len(),
                        on_disk,
                        header,
                        total.as_micros(),
                        st.capture_us,
                        st.encode_us
                    );
                    // A few more, to see the steady state.
                    let mut totals = Vec::new();
                    for _ in 0..5 {
                        let t = Instant::now();
                        if platform.screenshot(&opts).is_ok() {
                            let st = platform.last_shot_stats();
                            totals.push((
                                t.elapsed().as_micros() as u32,
                                st.capture_us,
                                st.encode_us,
                            ));
                        }
                    }
                    totals.sort_unstable();
                    if !totals.is_empty() {
                        let m = totals[totals.len() / 2];
                        println!(
                            "screenshots 2-6: total min {} us, median {} us (capture {} + encode {}), max {} us",
                            totals[0].0,
                            m.0,
                            m.1,
                            m.2,
                            totals[totals.len() - 1].0
                        );
                    }
                }
                Err(e) => println!("screenshot failed: {e}"),
            }
        }

        // Real user input, counted by kind only.
        if args.user {
            let counts = Arc::new([
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ]);
            let c = counts.clone();
            match platform.watch_user(Arc::new(move |ev| {
                let i = match ev.kind {
                    UserEventKind::MouseMove => 0,
                    UserEventKind::MouseDown => 1,
                    UserEventKind::Scroll => 2,
                    UserEventKind::KeyDown { .. } => 3,
                };
                c[i].fetch_add(1, Ordering::Relaxed);
            })) {
                Ok(guard) => {
                    let cpu0 = cpu_time();
                    std::thread::sleep(Duration::from_secs(3));
                    let cpu = cpu_time().saturating_sub(cpu0);
                    let t = Instant::now();
                    drop(guard);
                    println!(
                        "user watch 3 s: moves {} downs {} scrolls {} keys {}; cpu {} us; stop took {} us",
                        counts[0].load(Ordering::Relaxed),
                        counts[1].load(Ordering::Relaxed),
                        counts[2].load(Ordering::Relaxed),
                        counts[3].load(Ordering::Relaxed),
                        cpu.as_micros(),
                        t.elapsed().as_micros()
                    );
                }
                Err(e) => println!("user watch failed: {e}"),
            }
        }

        // Screen changes for five seconds.
        if args.watch {
            let count = Arc::new(AtomicU64::new(0));
            let c = count.clone();
            let t = Instant::now();
            match platform.watch_screen(Arc::new(move |change| {
                let n = c.fetch_add(1, Ordering::Relaxed);
                if n < 40 {
                    match change.dirty {
                        Some(r) => println!(
                            "  change {:>3} at {:>6} ms: dirty {}x{} at ({},{})",
                            n + 1,
                            change.ts_ms,
                            r.w,
                            r.h,
                            r.x,
                            r.y
                        ),
                        None => println!(
                            "  change {:>3} at {:>6} ms: dirty unknown",
                            n + 1,
                            change.ts_ms
                        ),
                    }
                }
            })) {
                Ok(guard) => {
                    println!(
                        "screen watch started in {} us; listening for 5 s",
                        t.elapsed().as_micros()
                    );
                    let cpu0 = cpu_time();
                    std::thread::sleep(Duration::from_secs(5));
                    let cpu = cpu_time().saturating_sub(cpu0);
                    let t = Instant::now();
                    drop(guard);
                    println!(
                        "screen watch: {} changes in 5 s; this process used {} us of CPU ({:.2}% of one core); stop took {} us",
                        count.load(Ordering::Relaxed),
                        cpu.as_micros(),
                        cpu.as_secs_f64() / 5.0 * 100.0,
                        t.elapsed().as_micros()
                    );
                }
                Err(e) => println!("screen watch failed: {e}"),
            }
        }
    }
}
