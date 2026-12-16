// Rasterises the icon sources to PNG with resvg (pure Rust, no system tools).
// Writes: out/app-icon.png (1024, the input of `cargo tauri icon`), and into ../../icons:
// tray-template.png (macOS menu bar, black with alpha) and tray.png (Windows, colour).

use std::path::Path;

use resvg::{tiny_skia, usvg};

fn render(svg: &Path, size: u32, out: &Path) -> Result<(), String> {
    let data = std::fs::read(svg).map_err(|e| format!("{}: {e}", svg.display()))?;
    let tree = usvg::Tree::from_data(&data, &usvg::Options::default())
        .map_err(|e| format!("{}: {e}", svg.display()))?;
    let mut pixmap = tiny_skia::Pixmap::new(size, size).ok_or("zero size")?;
    let scale = size as f32 / tree.size().width();
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    pixmap
        .save_png(out)
        .map_err(|e| format!("{}: {e}", out.display()))
}

fn main() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let icons = here.join("../../icons");
    let jobs = [
        ("app-icon.svg", 1024, here.join("out/app-icon.png")),
        ("tray-template.svg", 72, icons.join("tray-template.png")),
        ("tray-color.svg", 64, icons.join("tray.png")),
    ];
    for (svg, size, out) in jobs {
        match render(&here.join(svg), size, &out) {
            Ok(()) => println!("wrote {}", out.display()),
            Err(e) => {
                eprintln!("icongen: {e}");
                std::process::exit(1);
            }
        }
    }
}
