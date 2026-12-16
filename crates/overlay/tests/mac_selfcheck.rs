// Headless check of the macOS presenter: its panels and layers are built but never shown, drawn
// into memory and inspected. Invariant: nothing appears on screen and no input is injected.
// On other systems this test does nothing.

fn main() {
    #[cfg(target_os = "macos")]
    match opendive_overlay::mac_selfcheck() {
        Ok(lines) => {
            let mut checks = 0;
            for line in &lines {
                if line.starts_with("timing:") {
                    println!("{line}");
                } else {
                    checks += 1;
                    println!("ok: {line}");
                }
            }
            println!("mac_selfcheck: {checks} checks passed");
        }
        Err(e) => {
            eprintln!("mac_selfcheck FAILED: {e}");
            std::process::exit(1);
        }
    }
}
