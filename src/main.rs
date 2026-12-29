mod config;
mod engine;
mod icons;
mod renderer;
mod spring;
mod ui;
mod wayland;

use config::{Config, Theme};
use engine::SearchEngine;
use renderer::GpuRenderer;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use ui::{CANVAS_H, CANVAS_W, SpotlightUi};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let mut daemon = false;
    let mut toggle = false;
    let mut quit = false;
    let mut reload_providers = false;
    let mut query: Option<String> = None;
    let mut screenshot: Option<PathBuf> = None;
    let mut quicklook = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--daemon" => daemon = true,
            "--toggle" => toggle = true,
            "--quit" => quit = true,
            "--reload-providers" => reload_providers = true,
            "--quicklook" => quicklook = true,
            "--query" => {
                if let Some(q) = args.get(i + 1) {
                    query = Some(q.clone());
                    i += 1;
                }
            }
            "--screenshot" => {
                if let Some(p) = args.get(i + 1) {
                    screenshot = Some(PathBuf::from(p));
                    i += 1;
                }
            }
            "--help" | "-h" => {
                println!(
                    "spotlight — GPU-rendered Wayland Spotlight (Rust + wgpu)\n\
                     \n\
                     USAGE:\n\
                       spotlight --daemon                 Run resident daemon (instant toggle)\n\
                       spotlight --toggle                 Show / hide running daemon\n\
                       spotlight --query <TEXT>           Open one-shot with initial query\n\
                       spotlight --screenshot <OUT.PNG>   Render an offscreen frame for inspection\n\
                       spotlight --reload-providers       Reload ~/.config/spotlight/providers/*.toml\n\
                       spotlight --quit                   Stop running daemon"
                );
                return;
            }
            _ => {}
        }
        i += 1;
    }

    if reload_providers {
        if let Err(e) = send_ipc("reload-providers\n") {
            eprintln!("spotlight reload-providers error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if let Some(out_path) = screenshot {
        if let Err(e) = render_screenshot(&out_path, query.as_deref(), quicklook) {
            eprintln!("spotlight screenshot error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if quit {
        let _ = send_ipc("quit\n");
        return;
    }

    if toggle {
        if send_ipc("toggle\n").is_ok() {
            return;
        }
        // Fallback: if daemon isn't running, open one-shot immediately
        if let Err(e) = wayland::run(false, query) {
            eprintln!("spotlight error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if let Err(e) = wayland::run(daemon, query) {
        eprintln!("spotlight error: {e}");
        std::process::exit(1);
    }
}

fn send_ipc(msg: &str) -> std::io::Result<()> {
    let sock = config::runtime_socket_path();
    let mut stream = UnixStream::connect(sock)?;
    stream.write_all(msg.as_bytes())?;
    stream.flush()
}

fn render_screenshot(out_path: &std::path::Path, query: Option<&str>, quicklook: bool) -> Result<(), String> {
    let cfg = Config::load();
    let theme = Theme::load_omarchy();
    let mut engine = SearchEngine::new(cfg);
    // Give the background file scan a tiny moment so files appear in screenshots too
    std::thread::sleep(std::time::Duration::from_millis(120));

    let dpi = 2.0_f32;
    let phys_w = (CANVAS_W * dpi) as u32;
    let phys_h = (CANVAS_H * dpi) as u32;

    let mut renderer = GpuRenderer::new(dpi)?;
    let mut ui = SpotlightUi::new(theme.clone());
    ui.reset_for_open(theme, &mut engine);
    if let Some(q) = query {
        ui.query = q.to_string();
        ui.cursor = ui.query.len();
        ui.browse_open = true;
    }
    if quicklook {
        ui.quick_look = true;
    }
    *engine.windows.write().unwrap() = engine::windows::discover().unwrap_or_default();
    ui.run_search_blocking(&mut engine);
    ui.snap_all_springs();
    // Run one build so tab_x/tab_w targets update, snap them, then build final draw list
    let _ = ui.build_draw_list(&mut renderer);
    ui.tab_x.snap(ui.tab_x.target);
    ui.tab_w.snap(ui.tab_w.target);
    ui.snap_all_springs();

    // Capture live desktop region behind Spotlight (scaled to phys_w x phys_h) for authentic refraction!
    let backdrop = capture_or_gradient(phys_w, phys_h);
    renderer.upload_backdrop_rgba(phys_w, phys_h, &backdrop);
    let draw = ui.build_draw_list(&mut renderer);
    renderer.render_offscreen_png(phys_w, phys_h, &backdrop, &draw, out_path)
}

fn capture_or_gradient(w: u32, h: u32) -> Vec<u8> {
    // Try capturing the real desktop center with grim
    let logical_w = (w / 2) as i32;
    let logical_h = (h / 2) as i32;
    if let Some((bw, bh, rgba)) = wayland::capture_backdrop_ppm(920, 210, logical_w, logical_h, 2)
        && let Some(img) = image::RgbaImage::from_raw(bw, bh, rgba)
    {
        if bw == w && bh == h {
            return img.into_raw();
        }
        let resized =
            image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle);
        return resized.into_raw();
    }
    // Fallback rich colorful wallpaper gradient so Liquid Glass refraction is clearly visible
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let u = x as f32 / w as f32;
            let v = y as f32 / h as f32;
            let r = ((0.14 + 0.45 * (u * 3.1).sin().powi(2) + 0.25 * (1.0 - v)) * 255.0).min(255.0) as u8;
            let g = ((0.18 + 0.38 * (v * 2.5 + u).cos().powi(2)) * 255.0).min(255.0) as u8;
            let b = ((0.30 + 0.55 * ((u - v) * 2.8).sin().powi(2)) * 255.0).min(255.0) as u8;
            let idx = ((y * w + x) * 4) as usize;
            buf[idx] = r;
            buf[idx + 1] = g;
            buf[idx + 2] = b;
            buf[idx + 3] = 255;
        }
    }
    buf
}
