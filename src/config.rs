use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Theme {
    pub is_light: bool,
    pub glass_tint: [f32; 4],
    pub fg: [f32; 4],
    pub fg_secondary: [f32; 4],
    pub fg_muted: [f32; 4],
    pub accent: [f32; 4],
    pub selection: [f32; 4],
    pub pill_fill: [f32; 4],
    pub pill_active: [f32; 4],
    pub divider: [f32; 4],
    pub green: [f32; 4],
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark_default([0.902, 0.557, 0.051]) // warm amber default matching matte-black
    }
}

impl Theme {
    pub fn dark_default(accent_rgb: [f32; 3]) -> Self {
        Self {
            is_light: false,
            // Balanced macOS 26 Liquid Glass body: crisp legibility & presence on dark desktops
            // while live colors and motion breathe cleanly through
            glass_tint: [0.15, 0.16, 0.195, 0.44],
            fg: [0.97, 0.975, 0.99, 1.0],
            fg_secondary: [0.80, 0.82, 0.87, 0.95],
            fg_muted: [0.68, 0.71, 0.78, 0.90],
            accent: [accent_rgb[0], accent_rgb[1], accent_rgb[2], 1.0],
            selection: [1.0, 1.0, 1.0, 0.11],
            pill_fill: [1.0, 1.0, 1.0, 0.075],
            pill_active: [1.0, 1.0, 1.0, 0.16],
            divider: [1.0, 1.0, 1.0, 0.075],
            green: [0.30, 0.85, 0.52, 1.0],
        }
    }

    pub fn light_default(accent_rgb: [f32; 3]) -> Self {
        Self {
            is_light: true,
            glass_tint: [0.96, 0.97, 0.99, 0.48],
            fg: [0.09, 0.095, 0.11, 1.0],
            fg_secondary: [0.28, 0.30, 0.34, 0.92],
            fg_muted: [0.42, 0.44, 0.49, 0.85],
            accent: [accent_rgb[0], accent_rgb[1], accent_rgb[2], 1.0],
            selection: [0.0, 0.0, 0.0, 0.075],
            pill_fill: [1.0, 1.0, 1.0, 0.38],
            pill_active: [1.0, 1.0, 1.0, 0.78],
            divider: [0.0, 0.0, 0.0, 0.075],
            green: [0.12, 0.66, 0.36, 1.0],
        }
    }

    pub fn load_omarchy() -> Self {
        let Some(home) = dirs::home_dir() else {
            return Self::default();
        };
        let candidates = [
            home.join(".local/state/omarchy/current/theme/colors.toml"),
            home.join(".config/omarchy/current/theme/colors.toml"),
        ];
        for path in candidates {
            if let Ok(content) = std::fs::read_to_string(&path)
                && let Ok(val) = content.parse::<toml::Value>()
            {
                let mode = val
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("dark")
                    .to_ascii_lowercase();
                let accent = val
                    .get("accent")
                    .and_then(|v| v.as_str())
                    .and_then(parse_hex_rgb)
                    .unwrap_or([0.36, 0.64, 1.0]);
                let bg = val
                    .get("background")
                    .and_then(|v| v.as_str())
                    .and_then(parse_hex_rgb);
                let fg = val
                    .get("foreground")
                    .and_then(|v| v.as_str())
                    .and_then(parse_hex_rgb);
                let green = val
                    .get("green")
                    .and_then(|v| v.as_str())
                    .and_then(parse_hex_rgb);

                let mut theme = if mode == "light" {
                    Self::light_default(accent)
                } else {
                    Self::dark_default(accent)
                };
                if let Some(bg) = bg {
                    // Subtle theme tone without flattening glass into pitch black
                    let mix = if theme.is_light { 0.45 } else { 0.28 };
                    theme.glass_tint[0] = theme.glass_tint[0] * (1.0 - mix) + bg[0] * mix;
                    theme.glass_tint[1] = theme.glass_tint[1] * (1.0 - mix) + bg[1] * mix;
                    theme.glass_tint[2] = theme.glass_tint[2] * (1.0 - mix) + bg[2] * mix;
                }
                if let Some(fg) = fg {
                    // Keep primary text crisp and high-contrast over translucent glass
                    let boost = if theme.is_light { 0.15 } else { 0.45 };
                    let target = if theme.is_light { 0.05 } else { 0.98 };
                    theme.fg = [
                        fg[0] * (1.0 - boost) + target * boost,
                        fg[1] * (1.0 - boost) + target * boost,
                        fg[2] * (1.0 - boost) + target * boost,
                        1.0,
                    ];
                }
                if let Some(g) = green {
                    theme.green = [g[0], g[1], g[2], 1.0];
                }
                return theme;
            }
        }
        Self::default()
    }
}

pub fn parse_hex_rgb(s: &str) -> Option<[f32; 3]> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()? as f32 / 255.0;
    Some([r, g, b])
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub index_roots: Vec<String>,
    pub max_file_depth: usize,
    pub max_files: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            index_roots: vec![
                "Pictures".into(),
                "Wallpapers".into(),
                "Videos".into(),
                "Documents".into(),
                "Downloads".into(),
                "Desktop".into(),
                "Music".into(),
            ],
            max_file_depth: 6,
            max_files: 15_000,
        }
    }
}

impl Config {
    pub fn load() -> Self {
        let path = config_dir().join("config.toml");
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(cfg) = toml::from_str::<Config>(&text)
        {
            return cfg;
        }
        Self::default()
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("spotlight")
}

pub fn state_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from(".local/state"))
        .join("spotlight")
}

pub fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from(".cache"))
        .join("spotlight")
}

pub fn providers_dir() -> PathBuf {
    config_dir().join("providers")
}

pub fn art_cache_dir() -> PathBuf {
    cache_dir().join("art")
}

pub fn runtime_socket_path() -> PathBuf {
    let rt = std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() })));
    rt.join("spotlight.sock")
}
