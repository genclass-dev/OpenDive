// A read-only probe of the macOS backend: prints permissions and displays, times accessibility
// snapshots of whatever window is frontmost, takes screenshots (sizes only), and can listen for
// screen changes and for real user input.
// Invariants: never posts input, never asks for a permission, never opens, moves or brings
// forward anything; a screenshot is written to a temporary file only to check its size, then
// deleted, and its content is never printed; user input is only counted by kind; on SIGINT or
// SIGTERM the backend is dropped normally, so applications get back the accessibility state
// they were found in.
//
// Usage: cargo run -p opendive-mac --example mac_probe -- [--snapshots N] [--max-elements N]
//              [--deadline MS] [--delay SECONDS] [--dump]
//              [--app NAME] [--list] [--follow SECONDS] [--no-shot]
//              [--watch] [--user] [--seconds N] [--attrs]
// --snapshots N   time N snapshots after the first one (default 10); 0 skips them
// --dump          also list the elements of the last snapshot (labels are printed: private)
// --app NAME      snapshot a running application's window in the background, not the frontmost
// --list          list the running applications and stop
// --follow S      for S seconds, measure each application once when it becomes frontmost
// --no-shot       skip the screenshots
// --watch         print screen-change events for five seconds (--seconds changes that)
// --user          count real user input by kind for three seconds (--seconds changes that)
// --attrs         with --app: what the per-element reads cost in that application
// OPENDIVE_PROBE_DIR sets where the screenshot file is written before it is deleted.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::run();
}

#[cfg(target_os = "macos")]
mod mac {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use opendive_core::platform::Platform;
    use opendive_core::types::{Flags, Rect, ShotOpts, Snapshot, SnapshotOpts, UserEventKind};
    use opendive_mac::MacPlatform;

    struct Args {
        snapshots: usize,
        dump: bool,
        watch: bool,
        user: bool,
        shot: bool,
        delay: u64,
        max_elements: Option<usize>,
        deadline_ms: Option<u32>,
        app: Option<String>,
        list: bool,
        attrs: bool,
        follow: u64,
        seconds: Option<u64>,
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
            app: None,
            list: false,
            attrs: false,
            follow: 0,
            seconds: None,
        };
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--snapshots" => a.snapshots = it.next().and_then(|v| v.parse().ok()).unwrap_or(10),
                "--delay" => a.delay = it.next().and_then(|v| v.parse().ok()).unwrap_or(0),
                "--max-elements" => a.max_elements = it.next().and_then(|v| v.parse().ok()),
                "--deadline" => a.deadline_ms = it.next().and_then(|v| v.parse().ok()),
                "--app" => a.app = it.next(),
                "--list" => a.list = true,
                "--attrs" => a.attrs = true,
                "--follow" => a.follow = it.next().and_then(|v| v.parse().ok()).unwrap_or(60),
                "--seconds" => a.seconds = it.next().and_then(|v| v.parse().ok()),
                "--dump" => a.dump = true,
                "--watch" => a.watch = true,
                "--user" => a.user = true,
                "--no-shot" => a.shot = false,
                other => eprintln!("unknown argument {other}"),
            }
        }
        a
    }

    /// Set when the process is asked to stop, so that the backend is dropped normally and
    /// gives applications back the accessibility state it found them in.
    static STOP: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_signal(_: libc::c_int) {
        STOP.store(true, Ordering::Relaxed);
    }

    /// Sleep for `d`, or less when the process is asked to stop. Returns false when stopping.
    fn pause(d: Duration) -> bool {
        let until = Instant::now() + d;
        while Instant::now() < until {
            if STOP.load(Ordering::Relaxed) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50).min(until - Instant::now()));
        }
        !STOP.load(Ordering::Relaxed)
    }

    /// CPU time used by this process so far (user + system).
    fn cpu_time() -> Duration {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `usage` is a valid destination for getrusage.
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        let tv = |t: libc::timeval| Duration::new(t.tv_sec as u64, (t.tv_usec as u32) * 1000);
        tv(usage.ru_utime) + tv(usage.ru_stime)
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

    /// For `seconds`, look at the frontmost application every few seconds and measure each
    /// application once, the first time it is seen in front. Prints one block per application.
    fn follow(platform: &MacPlatform, seconds: u64) {
        use std::io::Write;
        let opts = SnapshotOpts::default();
        let started = Instant::now();
        let mut measured: Vec<String> = Vec::new();
        let mut seen = String::new();
        while started.elapsed() < Duration::from_secs(seconds) && !STOP.load(Ordering::Relaxed) {
            let t = Instant::now();
            let result = platform.snapshot(&opts);
            let now = match &result {
                Ok(s) => format!(
                    "{:?}, {} elements in {} us",
                    s.app,
                    s.elements.len(),
                    s.took_us
                ),
                Err(e) => format!("error: {e}"),
            };
            let key = match &result {
                Ok(s) => s.app.clone(),
                Err(e) => e.to_string(),
            };
            if key != seen {
                println!("[{:>4}s] frontmost: {now}", started.elapsed().as_secs());
                let _ = std::io::stdout().flush();
                seen = key;
            }
            if let Ok(first) = result {
                if !measured.contains(&first.app) {
                    measured.push(first.app.clone());
                    let st = platform.last_snapshot_stats();
                    let mut settle_ms = 0;
                    let mut count = first.elements.len();
                    if st.woke_app {
                        let mut stable = 0;
                        while t.elapsed() < Duration::from_secs(4) && stable < 4 {
                            std::thread::sleep(Duration::from_millis(50));
                            if let Ok(s) = platform.snapshot(&opts) {
                                if s.elements.len() == count {
                                    stable += 1;
                                } else {
                                    stable = 0;
                                    count = s.elements.len();
                                    settle_ms = t.elapsed().as_millis();
                                }
                            }
                        }
                    }
                    let mut times = Vec::new();
                    let mut last = None;
                    for _ in 0..15 {
                        if let Ok(s) = platform.snapshot(&opts) {
                            times.push(s.took_us);
                            last = Some((s, platform.last_snapshot_stats()));
                        }
                    }
                    times.sort_unstable();
                    if let Some((s, ls)) = last {
                        let mut roles: BTreeMap<&'static str, usize> = BTreeMap::new();
                        for e in &s.elements {
                            *roles.entry(e.role.code()).or_default() += 1;
                        }
                        let listing: Vec<String> =
                            roles.iter().map(|(k, v)| format!("{k}={v}")).collect();
                        println!(
                            "[{:>4}s] app {:?} engine {} | first snapshot {} us (woke_app {}, {} elements, web content last grew at {} ms) | then: window {}x{} elements {} visited {} calls {} truncated {} | min {} median {} max {} us | {}",
                            started.elapsed().as_secs(),
                            s.app,
                            ls.engine,
                            first.took_us,
                            st.woke_app,
                            first.elements.len(),
                            settle_ms,
                            s.window_rect.w,
                            s.window_rect.h,
                            s.elements.len(),
                            ls.visited,
                            ls.reads,
                            s.truncated,
                            times[0],
                            times[times.len() / 2],
                            times[times.len() - 1],
                            listing.join(" ")
                        );
                        let _ = std::io::stdout().flush();
                    }
                }
            }
            if !pause(Duration::from_secs(3)) {
                break;
            }
        }
        println!(
            "follow finished after {} s; applications measured: {}",
            started.elapsed().as_secs(),
            measured.len()
        );
    }

    /// Element counts by role, as "btn=3 link=12".
    fn role_summary(s: &Snapshot) -> String {
        let mut roles: BTreeMap<&'static str, usize> = BTreeMap::new();
        for e in &s.elements {
            *roles.entry(e.role.code()).or_default() += 1;
        }
        roles
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn run() {
        // SAFETY: the handler only stores to an atomic, which is allowed in a signal handler.
        unsafe {
            let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::signal(libc::SIGTERM, handler);
            libc::signal(libc::SIGINT, handler);
        }
        let args = args();
        let platform = match MacPlatform::new() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("could not create the backend: {e}");
                return;
            }
        };

        let t = Instant::now();
        let perms = platform.permissions();
        let first_us = t.elapsed().as_micros();
        let t = Instant::now();
        let _ = platform.permissions();
        println!(
            "permissions: accessibility={} screen_capture={} microphone={}  (first call {first_us} us, next {} us)",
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
        println!(
            "displays() {display_us} us; cursor ({},{}) {cursor_us} us; secure_input {secure} {} us",
            cursor.x,
            cursor.y,
            t.elapsed().as_micros()
        );

        if args.list {
            let names: Vec<String> = platform
                .running_apps()
                .into_iter()
                .map(|(_, n)| n)
                .collect();
            println!("running applications: {}", names.join(", "));
        }

        // The fallback source of the frontmost application: its cost, cold and warm.
        let t = Instant::now();
        let owner = platform.front_window_owner();
        let cold = t.elapsed().as_micros();
        let mut warm = Vec::new();
        for _ in 0..10 {
            let t = Instant::now();
            let _ = platform.front_window_owner();
            warm.push(t.elapsed().as_micros());
        }
        warm.sort_unstable();
        let name = owner.and_then(|pid| {
            platform
                .running_apps()
                .into_iter()
                .find(|(p, _)| *p == pid)
                .map(|(_, n)| n)
        });
        println!(
            "front window owner: {:?}; first call {cold} us, then median {} us",
            name.unwrap_or_default(),
            warm[warm.len() / 2]
        );

        if args.follow > 0 {
            follow(&platform, args.follow);
            return;
        }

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
            let target: Option<i32> = args.app.as_ref().and_then(|name| {
                let wanted = name.to_lowercase();
                platform
                    .running_apps()
                    .into_iter()
                    .find(|(_, n)| n.to_lowercase() == wanted)
                    .map(|(pid, _)| pid)
            });
            if args.app.is_some() && target.is_none() {
                println!("application {:?} is not running", args.app);
                return;
            }
            let snap = |opts: &SnapshotOpts| match target {
                Some(pid) => platform.snapshot_pid(pid, opts),
                None => platform.snapshot(opts),
            };
            if args.attrs {
                if let Some(pid) = target {
                    for (name, us) in opendive_mac::bench_attributes(pid, 120) {
                        println!("  {us:>6} us/element  {name}");
                    }
                }
                return;
            }
            let mut times = Vec::new();
            let mut last = None;
            // The first snapshot of a Chromium or Electron application asks it to expose its web
            // content; time that one on its own and wait for the content before measuring.
            let t = Instant::now();
            if let Ok(first) = snap(&opts) {
                let st = platform.last_snapshot_stats();
                println!(
                    "first snapshot of this process: app {:?} engine {} woke_app {} elements {} visited {} truncated {} took {} us; {}",
                    first.app,
                    st.engine,
                    st.woke_app,
                    first.elements.len(),
                    st.visited,
                    first.truncated,
                    first.took_us,
                    role_summary(&first)
                );
                if st.woke_app {
                    let mut count = first.elements.len();
                    let mut stable = 0;
                    let grace = Duration::from_millis(1500);
                    while t.elapsed() < Duration::from_secs(4)
                        && (stable < 4 || (count == first.elements.len() && t.elapsed() < grace))
                    {
                        std::thread::sleep(Duration::from_millis(50));
                        if let Ok(s) = snap(&opts) {
                            if s.elements.len() == count {
                                stable += 1;
                            } else {
                                stable = 0;
                                count = s.elements.len();
                                println!(
                                    "  at {:>4} ms: {} elements (truncated {}, {} us); {}",
                                    t.elapsed().as_millis(),
                                    count,
                                    s.truncated,
                                    s.took_us,
                                    role_summary(&s)
                                );
                            }
                        }
                    }
                    println!(
                        "web content settled at {count} elements {} ms after the first request",
                        t.elapsed().as_millis()
                    );
                }
            }
            for i in 0..args.snapshots {
                match snap(&opts) {
                    Ok(s) => {
                        let st = platform.last_snapshot_stats();
                        if i == 0 {
                            println!(
                                "snapshot 1: app {:?} engine {} woke_app {} window {}x{} elements {} visited {} calls {} truncated {} took {} us",
                                s.app,
                                st.engine,
                                st.woke_app,
                                s.window_rect.w,
                                s.window_rect.h,
                                s.elements.len(),
                                st.visited,
                                st.reads,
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
                    st.reads,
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
                println!("  order breaks (expected only between groups): {ordered}; secure fields with a value: {secure_with_value}");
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
                        "screenshot 1: {}x{} px for region {}x{} at ({},{}), {} bytes (file {:?} bytes, deleted), JPEG header says {:?}; total {} us = list {} + capture {} + encode {}",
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
                        st.content_us,
                        st.capture_us,
                        st.encode_us
                    );
                    // A few more, to see the steady state once the display list is cached.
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
            // A region, and a display scaled down to a small longest side. Only sizes are read.
            let main = platform.displays().into_iter().find(|d| d.main);
            if let Some(d) = main {
                let region = Rect::new(d.bounds.x + 100, d.bounds.y + 100, 400, 300);
                let cases = [
                    (
                        "region 400x300",
                        ShotOpts {
                            region: Some(region),
                            ..ShotOpts::default()
                        },
                    ),
                    (
                        "main display, max_side 512",
                        ShotOpts {
                            region: Some(d.bounds),
                            max_side: 512,
                            quality: 50,
                        },
                    ),
                ];
                for (name, opts) in cases {
                    let t = Instant::now();
                    match platform.screenshot(&opts) {
                        Ok(shot) => println!(
                            "screenshot ({name}): {}x{} px for region {}x{} at ({},{}), {} bytes, JPEG header says {:?}; {} us",
                            shot.width,
                            shot.height,
                            shot.region.w,
                            shot.region.h,
                            shot.region.x,
                            shot.region.y,
                            shot.jpeg.len(),
                            jpeg_size(&shot.jpeg),
                            t.elapsed().as_micros()
                        ),
                        Err(e) => println!("screenshot ({name}) failed: {e}"),
                    }
                }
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
                    let secs = args.seconds.unwrap_or(3);
                    let cpu0 = cpu_time();
                    pause(Duration::from_secs(secs));
                    let cpu = cpu_time() - cpu0;
                    let t = Instant::now();
                    drop(guard);
                    println!(
                        "user watch {secs} s: moves {} downs {} scrolls {} keys {}; cpu {} us; stop took {} us",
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

        // Screen changes for a few seconds.
        if args.watch {
            let secs = args.seconds.unwrap_or(5);
            let count = Arc::new(AtomicU64::new(0));
            // The time of the last change and the longest gap between two changes, in ms.
            let last = Arc::new(AtomicU64::new(0));
            let longest = Arc::new(AtomicU64::new(0));
            let (c, l, g) = (count.clone(), last.clone(), longest.clone());
            let t = Instant::now();
            match platform.watch_screen(Arc::new(move |change| {
                let n = c.fetch_add(1, Ordering::Relaxed);
                let before = l.swap(change.ts_ms, Ordering::Relaxed);
                if before != 0 {
                    g.fetch_max(change.ts_ms.saturating_sub(before), Ordering::Relaxed);
                }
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
                        "screen watch started in {} us; listening for {secs} s",
                        t.elapsed().as_micros()
                    );
                    let cpu0 = cpu_time();
                    pause(Duration::from_secs(secs));
                    let cpu = cpu_time() - cpu0;
                    let stats = platform.watch_stats();
                    let t = Instant::now();
                    drop(guard);
                    let stop_us = t.elapsed().as_micros();
                    let (frames, idle) = stats
                        .map(|s| {
                            (
                                s.frames.load(Ordering::Relaxed),
                                s.idle.load(Ordering::Relaxed),
                            )
                        })
                        .unwrap_or((0, 0));
                    println!(
                        "screen watch: {} changes in {secs} s ({} frames delivered, {} idle); longest gap between changes {} ms; this process used {} us of CPU ({:.2}% of one core); stop took {} us",
                        count.load(Ordering::Relaxed),
                        frames,
                        idle,
                        longest.load(Ordering::Relaxed),
                        cpu.as_micros(),
                        cpu.as_secs_f64() / secs.max(1) as f64 * 100.0,
                        stop_us
                    );
                }
                Err(e) => println!("screen watch failed: {e}"),
            }
        }
    }
}
