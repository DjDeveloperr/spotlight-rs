use crate::config;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct DecodedIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct IconLoader {
    theme_dirs: Vec<PathBuf>,
    path_cache: HashMap<String, Option<PathBuf>>,
    decoded_cache: HashMap<String, Option<DecodedIcon>>,
    in_flight_urls: Arc<Mutex<HashSet<String>>>,
    failed_urls: Arc<Mutex<HashSet<String>>>,
    wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl IconLoader {
    pub fn new() -> Self {
        let mut theme_dirs = Vec::new();
        let active_theme = read_omarchy_icon_theme();
        let mut names = Vec::new();
        if let Some(t) = active_theme {
            names.push(t);
        }
        for fallback in [
            "Yaru-blue",
            "Yaru-dark",
            "Yaru",
            "Papirus-Dark",
            "Papirus",
            "Adwaita",
            "hicolor",
        ] {
            if !names.iter().any(|n| n == fallback) {
                names.push(fallback.to_string());
            }
        }

        let mut roots = Vec::new();
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join(".local/share/icons"));
            roots.push(home.join(".local/share/flatpak/exports/share/icons"));
        }
        roots.push(PathBuf::from("/var/lib/flatpak/exports/share/icons"));
        roots.push(PathBuf::from("/usr/local/share/icons"));
        roots.push(PathBuf::from("/usr/share/icons"));

        for root in &roots {
            for theme in &names {
                let d = root.join(theme);
                if d.is_dir() {
                    theme_dirs.push(d);
                }
            }
        }

        Self {
            theme_dirs,
            path_cache: HashMap::new(),
            decoded_cache: HashMap::new(),
            in_flight_urls: Arc::new(Mutex::new(HashSet::new())),
            failed_urls: Arc::new(Mutex::new(HashSet::new())),
            wakeup: None,
        }
    }

    pub fn set_wakeup_callback(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.wakeup = Some(cb);
    }

    /// Clear cached desktop icon resolutions (e.g. after a new app or icon is installed).
    pub fn invalidate_desktop_caches(&mut self) {
        self.path_cache.clear();
        self.decoded_cache.retain(|k, _| !k.starts_with("desk:"));
    }

    pub fn load_glyph(&mut self, name: &str, px: u32, color_rgba: [u8; 4]) -> Option<DecodedIcon> {
        let key = format!(
            "glyph:{}:{}:{:02x}{:02x}{:02x}{:02x}",
            name, px, color_rgba[0], color_rgba[1], color_rgba[2], color_rgba[3]
        );
        if let Some(cached) = self.decoded_cache.get(&key) {
            return cached.clone();
        }
        let hex = format!("#{:02x}{:02x}{:02x}", color_rgba[0], color_rgba[1], color_rgba[2]);
        let svg = builtin_glyph_svg(name, &hex)?;
        let mut decoded = rasterize_svg(svg.as_bytes(), px);
        if let Some(img) = decoded.as_mut()
            && color_rgba[3] < 255
        {
            let a_scale = color_rgba[3] as f32 / 255.0;
            for chunk in img.rgba.chunks_exact_mut(4) {
                chunk[3] = (chunk[3] as f32 * a_scale).round() as u8;
            }
        }
        self.decoded_cache.insert(key, decoded.clone());
        decoded
    }

    pub fn load_desktop_icon(&mut self, icon_name: &str, px: u32) -> Option<DecodedIcon> {
        if icon_name.is_empty() {
            return None;
        }
        let key = format!("desk:{}:{}", icon_name, px);
        if let Some(cached) = self.decoded_cache.get(&key) {
            return cached.clone();
        }
        let path = self.resolve_icon_path(icon_name);
        let decoded = path.and_then(|p| decode_image_file(&p, px));
        self.decoded_cache.insert(key, decoded.clone());
        decoded
    }

    pub fn load_image_thumb(&mut self, path: &Path, max_px: u32) -> Option<DecodedIcon> {
        let key = format!("thumb:{}:{}", path.display(), max_px);
        if let Some(cached) = self.decoded_cache.get(&key) {
            return cached.clone();
        }
        let decoded = decode_image_file(path, max_px);
        if self.decoded_cache.len() > 240 {
            self.decoded_cache.clear();
        }
        self.decoded_cache.insert(key, decoded.clone());
        decoded
    }

    /// Non-blocking remote artwork loader backed by `~/.cache/spotlight/art/`.
    /// Returns immediately if cached on disk/memory; otherwise downloads in the background
    /// and fires the wakeup callback to trigger a repaint once ready.
    pub fn load_image_url(&mut self, url: &str, max_px: u32) -> Option<DecodedIcon> {
        if url.is_empty() {
            return None;
        }
        if let Some(local) = url.strip_prefix("file://") {
            return self.load_image_thumb(Path::new(local), max_px);
        }
        let key = format!("url:{}:{}", url, max_px);
        if let Some(cached) = self.decoded_cache.get(&key) {
            return cached.clone();
        }

        let cache_path = art_cache_path_for_url(url);
        if cache_path.is_file() {
            let decoded = decode_image_bytes_file(&cache_path, max_px);
            if self.decoded_cache.len() > 240 {
                self.decoded_cache.clear();
            }
            self.decoded_cache.insert(key, decoded.clone());
            return decoded;
        }

        if self
            .failed_urls
            .lock()
            .is_ok_and(|f| f.contains(url))
        {
            return None;
        }

        let should_spawn = self
            .in_flight_urls
            .lock()
            .is_ok_and(|mut set| set.insert(url.to_string()));

        if should_spawn {
            let url_owned = url.to_string();
            let in_flight = Arc::clone(&self.in_flight_urls);
            let failed = Arc::clone(&self.failed_urls);
            let wakeup = self.wakeup.clone();
            std::thread::spawn(move || {
                let ok = download_url_to_path(&url_owned, &cache_path);
                if let Ok(mut set) = in_flight.lock() {
                    set.remove(&url_owned);
                }
                if ok {
                    if let Some(cb) = wakeup {
                        cb();
                    }
                } else if let Ok(mut f) = failed.lock() {
                    if f.len() > 512 {
                        f.clear();
                    }
                    f.insert(url_owned);
                }
            });
        }
        None
    }

    /// Blocking remote artwork loader (used by `--screenshot` so offscreen captures include album art).
    pub fn load_image_url_blocking(&mut self, url: &str, max_px: u32) -> Option<DecodedIcon> {
        if url.is_empty() {
            return None;
        }
        if let Some(local) = url.strip_prefix("file://") {
            return self.load_image_thumb(Path::new(local), max_px);
        }
        let cache_path = art_cache_path_for_url(url);
        if !cache_path.is_file() && !download_url_to_path(url, &cache_path) {
            return None;
        }
        let key = format!("url:{}:{}", url, max_px);
        let decoded = decode_image_bytes_file(&cache_path, max_px);
        self.decoded_cache.insert(key, decoded.clone());
        decoded
    }

    fn resolve_icon_path(&mut self, name: &str) -> Option<PathBuf> {
        if let Some(cached) = self.path_cache.get(name) {
            return cached.clone();
        }

        let found = self.find_icon_uncached(name);
        self.path_cache.insert(name.to_string(), found.clone());
        found
    }

    fn find_icon_uncached(&self, name: &str) -> Option<PathBuf> {
        let p = Path::new(name);
        if p.is_absolute() && p.is_file() {
            return Some(p.to_path_buf());
        }

        // Check ~/.local/share/icons/<name>.{png,svg}
        if let Some(home) = dirs::home_dir() {
            for ext in ["png", "svg"] {
                let c = home.join(".local/share/icons").join(format!("{}.{}", name, ext));
                if c.is_file() {
                    return Some(c);
                }
            }
        }

        // Prefer crisp high-res / scalable sizes first
        let subdirs = [
            "scalable/apps",
            "256x256/apps",
            "128x128/apps",
            "96x96/apps",
            "64x64/apps",
            "48x48/apps",
            "scalable/places",
            "scalable/categories",
            "scalable/mimetypes",
            "scalable/devices",
            "scalable/actions",
            "48x48/categories",
            "48x48/places",
            "48x48/mimetypes",
            "32x32/apps",
        ];

        for theme_dir in &self.theme_dirs {
            for sub in &subdirs {
                let dir = theme_dir.join(sub);
                if !dir.is_dir() {
                    continue;
                }
                for ext in ["svg", "png"] {
                    let cand = dir.join(format!("{}.{}", name, ext));
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }

        for pix_dir in ["/usr/share/pixmaps", "/usr/local/share/pixmaps"] {
            for ext in ["svg", "png", "xpm"] {
                let cand = Path::new(pix_dir).join(format!("{}.{}", name, ext));
                if cand.is_file() {
                    return Some(cand);
                }
            }
            let raw = Path::new(pix_dir).join(name);
            if raw.is_file() {
                return Some(raw);
            }
        }
        None
    }
}

fn read_omarchy_icon_theme() -> Option<String> {
    let home = dirs::home_dir()?;
    let text = std::fs::read_to_string(home.join(".local/state/omarchy/current/theme/icons.theme")).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn decode_image_file(path: &Path, max_px: u32) -> Option<DecodedIcon> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "svg" {
        let data = std::fs::read(path).ok()?;
        return rasterize_svg(&data, max_px);
    }
    let img = image::open(path).ok()?;
    let resized = if img.width() > max_px || img.height() > max_px {
        img.resize(max_px, max_px, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    Some(DecodedIcon {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

fn decode_image_bytes_file(path: &Path, max_px: u32) -> Option<DecodedIcon> {
    let data = std::fs::read(path).ok()?;
    if data.starts_with(b"<svg") || data.starts_with(b"<?xml") {
        return rasterize_svg(&data, max_px);
    }
    let img = image::load_from_memory(&data).ok()?;
    let resized = if img.width() > max_px || img.height() > max_px {
        img.resize(max_px, max_px, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    Some(DecodedIcon {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

fn art_cache_path_for_url(url: &str) -> PathBuf {
    // 64-bit FNV-1a hash
    let mut h: u64 = 0xcbf29ce484222325;
    for b in url.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    config::art_cache_dir().join(format!("{:016x}.img", h))
}

fn download_url_to_path(url: &str, dest: &Path) -> bool {
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(3))
        .timeout_read(Duration::from_secs(4))
        .build();
    let Ok(resp) = agent.get(url).call() else {
        return false;
    };
    let mut bytes = Vec::new();
    if resp.into_reader().take(8 * 1024 * 1024).read_to_end(&mut bytes).is_err() || bytes.is_empty() {
        return false;
    }
    let tmp = dest.with_extension("tmp");
    if std::fs::write(&tmp, &bytes).is_err() {
        return false;
    }
    std::fs::rename(&tmp, dest).is_ok()
}

fn rasterize_svg(data: &[u8], size: u32) -> Option<DecodedIcon> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(data, &opt).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let svg_size = tree.size();
    let scale = (size as f32 / svg_size.width().max(1.0))
        .min(size as f32 / svg_size.height().max(1.0));
    let dx = (size as f32 - svg_size.width() * scale) * 0.5;
    let dy = (size as f32 - svg_size.height() * scale) * 0.5;
    let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // tiny-skia produces premultiplied RGBA; un-premultiply for straight-alpha texture blending
    let mut raw = pixmap.take();
    for px in raw.chunks_exact_mut(4) {
        let a = px[3];
        if a > 0 && a < 255 {
            let inv = 255.0 / a as f32;
            px[0] = ((px[0] as f32 * inv).min(255.0)) as u8;
            px[1] = ((px[1] as f32 * inv).min(255.0)) as u8;
            px[2] = ((px[2] as f32 * inv).min(255.0)) as u8;
        }
    }
    Some(DecodedIcon {
        width: size,
        height: size,
        rgba: raw,
    })
}

fn builtin_glyph_svg(name: &str, color: &str) -> Option<String> {
    let body = match name {
        "search" => format!(
            r#"<circle cx="10.5" cy="10.5" r="6.5" fill="none" stroke="{color}" stroke-width="2.1" stroke-linecap="round"/>
               <line x1="15.4" y1="15.4" x2="20.2" y2="20.2" stroke="{color}" stroke-width="2.2" stroke-linecap="round"/>"#
        ),
        "calc" => format!(
            r#"<rect x="4" y="3" width="16" height="18" rx="3.5" fill="none" stroke="{color}" stroke-width="1.8"/>
               <rect x="7" y="6" width="10" height="3.5" rx="1.2" fill="{color}" opacity="0.85"/>
               <circle cx="8.2" cy="13.2" r="1.15" fill="{color}"/>
               <circle cx="12" cy="13.2" r="1.15" fill="{color}"/>
               <circle cx="15.8" cy="13.2" r="1.15" fill="{color}"/>
               <circle cx="8.2" cy="16.8" r="1.15" fill="{color}"/>
               <circle cx="12" cy="16.8" r="1.15" fill="{color}"/>
               <circle cx="15.8" cy="16.8" r="1.15" fill="{color}"/>"#
        ),
        "convert" => format!(
            r#"<path d="M4.5 9h14m-4-4 4 4-4 4M19.5 15h-14m4-4-4 4 4 4" fill="none" stroke="{color}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        "clock" => format!(
            r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="{color}" stroke-width="1.85"/>
               <path d="M12 7.2v5l3.4 2.1" fill="none" stroke="{color}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        "web" => format!(
            r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="{color}" stroke-width="1.8"/>
               <ellipse cx="12" cy="12" rx="3.8" ry="8.5" fill="none" stroke="{color}" stroke-width="1.5"/>
               <line x1="3.8" y1="9.2" x2="20.2" y2="9.2" stroke="{color}" stroke-width="1.5"/>
               <line x1="3.8" y1="14.8" x2="20.2" y2="14.8" stroke="{color}" stroke-width="1.5"/>"#
        ),
        "action" => format!(
            r#"<path d="M13.2 3.2 5.8 13h5.4l-1 7.8 7.6-9.8h-5.4l.8-7.8Z" fill="none" stroke="{color}" stroke-width="1.8" stroke-linejoin="round"/>"#
        ),
        "doc" => format!(
            r#"<path d="M6.5 3.5h7.8l4.2 4.2v12.8a1.5 1.5 0 0 1-1.5 1.5h-10.5a1.5 1.5 0 0 1-1.5-1.5v-15.5a1.5 1.5 0 0 1 1.5-1.5Z" fill="none" stroke="{color}" stroke-width="1.75" stroke-linejoin="round"/>
               <path d="M14 3.5v4.5h4.5M8.5 12h7M8.5 15.5h5" fill="none" stroke="{color}" stroke-width="1.6" stroke-linecap="round"/>"#
        ),
        "image" => format!(
            r#"<rect x="3.5" y="4.5" width="17" height="15" rx="3" fill="none" stroke="{color}" stroke-width="1.75"/>
               <circle cx="8.5" cy="9.2" r="1.5" fill="{color}"/>
               <path d="m4.5 17 4.8-4.5 3.2 3 2.5-2.3 4.5 3.8" fill="none" stroke="{color}" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        "video" => format!(
            r#"<rect x="3.5" y="5" width="17" height="14" rx="3" fill="none" stroke="{color}" stroke-width="1.75"/>
               <polygon points="10,8.8 16,12 10,15.2" fill="{color}"/>"#
        ),
        "file" => format!(
            r#"<path d="M4 6.5a2 2 0 0 1 2-2h4.2l1.8 2h6a2 2 0 0 1 2 2v8.5a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2v-10.5Z" fill="none" stroke="{color}" stroke-width="1.75" stroke-linejoin="round"/>"#
        ),
        "eye" => format!(
            r#"<path d="M2.8 12s3.4-6 9.2-6 9.2 6 9.2 6-3.4 6-9.2 6-9.2-6-9.2-6Z" fill="none" stroke="{color}" stroke-width="1.8" stroke-linejoin="round"/>
               <circle cx="12" cy="12" r="2.7" fill="none" stroke="{color}" stroke-width="1.8"/>"#
        ),
        "clear" => format!(
            r#"<circle cx="12" cy="12" r="8.5" fill="{color}" opacity="0.18"/>
               <path d="M9 9l6 6M15 9l-6 6" stroke="{color}" stroke-width="1.9" stroke-linecap="round"/>"#
        ),
        "arrow" => format!(
            r#"<path d="M5 12h14m-5-5 5 5-5 5" fill="none" stroke="{color}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#
        ),
        "app" => format!(
            r#"<rect x="4" y="4" width="6.5" height="6.5" rx="2" fill="none" stroke="{color}" stroke-width="1.75"/>
               <rect x="13.5" y="4" width="6.5" height="6.5" rx="2" fill="none" stroke="{color}" stroke-width="1.75"/>
               <rect x="4" y="13.5" width="6.5" height="6.5" rx="2" fill="none" stroke="{color}" stroke-width="1.75"/>
               <rect x="13.5" y="13.5" width="6.5" height="6.5" rx="2" fill="none" stroke="{color}" stroke-width="1.75"/>"#
        ),
        "music" => format!(
            r#"<path d="M9.5 17.5V6.6l10-2.1v10.9" fill="none" stroke="{color}" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"/>
               <circle cx="7" cy="17.5" r="2.5" fill="none" stroke="{color}" stroke-width="1.8"/>
               <circle cx="17" cy="15.4" r="2.5" fill="none" stroke="{color}" stroke-width="1.8"/>"#
        ),
        "play" => format!(
            r#"<polygon points="7.5,5.5 19,12 7.5,18.5" fill="{color}" stroke="{color}" stroke-width="1.4" stroke-linejoin="round"/>"#
        ),
        "pause" => format!(
            r#"<rect x="6.5" y="5.5" width="3.8" height="13" rx="1.4" fill="{color}"/>
               <rect x="13.7" y="5.5" width="3.8" height="13" rx="1.4" fill="{color}"/>"#
        ),
        "next" => format!(
            r#"<polygon points="5.5,6.5 14.5,12 5.5,17.5" fill="{color}" stroke="{color}" stroke-width="1.2" stroke-linejoin="round"/>
               <rect x="16.2" y="6.5" width="2.4" height="11" rx="1.1" fill="{color}"/>"#
        ),
        "prev" => format!(
            r#"<polygon points="18.5,6.5 9.5,12 18.5,17.5" fill="{color}" stroke="{color}" stroke-width="1.2" stroke-linejoin="round"/>
               <rect x="5.4" y="6.5" width="2.4" height="11" rx="1.1" fill="{color}"/>"#
        ),
        "volume" => format!(
            r#"<path d="M4.5 9.5h3.8l4.5-3.8v12.6l-4.5-3.8H4.5z" fill="none" stroke="{color}" stroke-width="1.8" stroke-linejoin="round"/>
               <path d="M16 9a4.2 4.2 0 0 1 0 6M18.4 6.6a7.5 7.5 0 0 1 0 10.8" fill="none" stroke="{color}" stroke-width="1.75" stroke-linecap="round"/>"#
        ),
        "album" => format!(
            r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="{color}" stroke-width="1.8"/>
               <circle cx="12" cy="12" r="2.6" fill="none" stroke="{color}" stroke-width="1.75"/>
               <circle cx="12" cy="12" r="0.8" fill="{color}"/>"#
        ),
        "artist" => format!(
            r#"<circle cx="12" cy="8.2" r="3.6" fill="none" stroke="{color}" stroke-width="1.8"/>
               <path d="M5.2 19.2c.9-3.6 3.5-5.4 6.8-5.4s5.9 1.8 6.8 5.4" fill="none" stroke="{color}" stroke-width="1.8" stroke-linecap="round"/>"#
        ),
        "playlist" => format!(
            r#"<line x1="4.5" y1="7" x2="15" y2="7" stroke="{color}" stroke-width="1.85" stroke-linecap="round"/>
               <line x1="4.5" y1="11.5" x2="15" y2="11.5" stroke="{color}" stroke-width="1.85" stroke-linecap="round"/>
               <line x1="4.5" y1="16" x2="11.5" y2="16" stroke="{color}" stroke-width="1.85" stroke-linecap="round"/>
               <polygon points="15,13.5 20,16.4 15,19.3" fill="{color}"/>"#
        ),
        "queue" => format!(
            r#"<line x1="4.5" y1="6.8" x2="19.5" y2="6.8" stroke="{color}" stroke-width="1.85" stroke-linecap="round"/>
               <line x1="4.5" y1="12" x2="19.5" y2="12" stroke="{color}" stroke-width="1.85" stroke-linecap="round"/>
               <line x1="4.5" y1="17.2" x2="14.5" y2="17.2" stroke="{color}" stroke-width="1.85" stroke-linecap="round"/>"#
        ),
        "heart" => format!(
            r#"<path d="M12 19.2s-6.8-4.2-8.2-8.1C2.9 8.4 4.7 5.8 7.5 5.8c1.9 0 3.4 1 4.5 2.5 1.1-1.5 2.6-2.5 4.5-2.5 2.8 0 4.6 2.6 3.7 5.3-1.4 3.9-8.2 8.1-8.2 8.1Z" fill="none" stroke="{color}" stroke-width="1.8" stroke-linejoin="round"/>"#
        ),
        _ => return None,
    };

    Some(format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">{body}</svg>"#
    ))
}
