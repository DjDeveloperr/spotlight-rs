//! Flagship Apple Music (Lyra) external provider for Spotlight Provider API v1.
//!
//! Speaks Spotlight's documented JSON-over-stdio v1 protocol (see `PROVIDERS.md`),
//! integrating live Now Playing status, playback controls, library browsing,
//! album/artist/playlist drill-down, and Apple Music catalog search via `lyra-cli`
//! and Lyra's MPRIS / D-Bus interface (`org.mpris.MediaPlayer2.lyra`).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PROTOCOL_VERSION: u32 = 1;
const APPLE_MUSIC_ACCENT: &str = "#fa233b";

#[derive(Debug, Deserialize)]
struct ProviderRequest {
    #[allow(dead_code)]
    version: u32,
    op: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    #[allow(dead_code)]
    raw_query: String,
    #[serde(default)]
    keyword: Option<String>,
    #[serde(default)]
    scoped: bool,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    action_id: Option<String>,
    #[serde(default)]
    payload: Option<Value>,
}

fn default_limit() -> usize {
    12
}

#[derive(Debug, Serialize, Default)]
struct ProviderResponse {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    hero: Option<ProviderHero>,
    #[serde(default)]
    items: Vec<ProviderItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    toast: Option<String>,
    #[serde(default)]
    refresh: bool,
}

#[derive(Debug, Serialize)]
struct ProviderIcon {
    kind: String,
    value: String,
}

#[derive(Debug, Serialize)]
struct ProviderAction {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    action_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<Value>,
    #[serde(default)]
    keep_open: bool,
    #[serde(default)]
    refresh: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    toast: Option<String>,
}

#[derive(Debug, Serialize)]
struct ProviderHero {
    kind: String,
    title: String,
    subtitle: String,
    badge: String,
    meta: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<ProviderIcon>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<ProviderAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    secondary_action: Option<ProviderAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    copy_text: Option<String>,
}

#[derive(Debug, Serialize)]
struct ProviderItem {
    id: String,
    title: String,
    subtitle: String,
    hint: String,
    category: String,
    score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<ProviderIcon>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_subtitle: Option<String>,
    action: ProviderAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    secondary_action: Option<ProviderAction>,
}

fn main() {
    let mut input = String::new();
    if io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(req) = serde_json::from_str::<ProviderRequest>(trimmed) else {
        return;
    };

    let resp = match req.op.as_str() {
        "status" => handle_status(),
        "query" => handle_query(&req),
        "execute" => handle_execute(&req),
        _ => ProviderResponse {
            version: PROTOCOL_VERSION,
            ..Default::default()
        },
    };

    if let Ok(out) = serde_json::to_string(&resp) {
        let mut stdout = io::stdout().lock();
        let _ = writeln!(stdout, "{}", out);
        let _ = stdout.flush();
    }
}

// =============================================================================
// Binary Resolution & Lyra Invocation
// =============================================================================

fn resolve_bin(name: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let local: PathBuf = home.join(".local/bin").join(name);
        if local.is_file() {
            return local.to_string_lossy().to_string();
        }
    }
    name.to_string()
}

fn run_lyra_json(args: &[&str]) -> Option<Value> {
    let bin = resolve_bin("lyra-cli");
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

fn run_lyra_remote_ok(args: &[&str]) -> bool {
    let bin = resolve_bin("lyra-cli");
    Command::new(bin)
        .arg("--remote")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn get_live_status() -> Option<Value> {
    run_lyra_json(&["--remote", "--json", "status"])
}

fn get_mpris_art_url() -> Option<String> {
    let out = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.mpris.MediaPlayer2.lyra",
            "--object-path",
            "/org/mpris/MediaPlayer2",
            "--method",
            "org.freedesktop.DBus.Properties.Get",
            "org.mpris.MediaPlayer2.Player",
            "Metadata",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let idx = text.find("'mpris:artUrl'")?;
    let rest = &text[idx..];
    let start = rest.find("<'")? + 2;
    let after = &rest[start..];
    let end = after.find("'>")?;
    let url = after[..end].trim();
    if url.is_empty() {
        None
    } else {
        Some(url.to_string())
    }
}

fn ensure_lyra_running() -> bool {
    if get_live_status().is_some() {
        return true;
    }
    spawn_lyra_desktop();
    let deadline = Instant::now() + Duration::from_millis(4500);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(180));
        if get_live_status().is_some() {
            return true;
        }
    }
    false
}

fn spawn_lyra_desktop() {
    let bin = resolve_bin("lyra-desktop");
    let _ = Command::new("sh")
        .args(["-c", &format!("nohup '{}' >/dev/null 2>&1 &", bin)])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn raise_or_launch_lyra() {
    let raised = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.mpris.MediaPlayer2.lyra",
            "--object-path",
            "/org/mpris/MediaPlayer2",
            "--method",
            "org.mpris.MediaPlayer2.Raise",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !raised {
        spawn_lyra_desktop();
    }
}

// =============================================================================
// Status Hero Construction
// =============================================================================

fn build_now_playing_hero(status: &Value) -> Option<ProviderHero> {
    let state = status.get("state").and_then(|v| v.as_str()).unwrap_or("stopped");
    let title = status.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
    if title.is_empty() || state.eq_ignore_ascii_case("stopped") {
        return None;
    }
    let artist = status.get("artist").and_then(|v| v.as_str()).unwrap_or("").trim();
    let album = status.get("album").and_then(|v| v.as_str()).unwrap_or("").trim();
    let pos_ms = status.get("position_ms").and_then(|v| v.as_u64()).unwrap_or(0);
    let dur_ms = status.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0);
    let quality = status
        .get("quality")
        .and_then(|q| q.get("label"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();

    let mut sub_parts = Vec::new();
    if !artist.is_empty() {
        sub_parts.push(artist.to_string());
    }
    if !album.is_empty() {
        sub_parts.push(album.to_string());
    }
    if !quality.is_empty() {
        sub_parts.push(quality.to_string());
    }
    let subtitle = sub_parts.join(" · ");

    let is_playing = state.eq_ignore_ascii_case("playing");
    let badge = if is_playing {
        "Playing".to_string()
    } else if state.eq_ignore_ascii_case("buffering") {
        "Buffering".to_string()
    } else {
        "Paused".to_string()
    };

    let progress = if dur_ms > 0 {
        Some((pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0))
    } else {
        None
    };

    let meta = if dur_ms > 0 {
        format!("{} / {}", fmt_duration(pos_ms), fmt_duration(dur_ms))
    } else {
        "⏎ Play/Pause".to_string()
    };

    let icon = match get_mpris_art_url() {
        Some(url) => Some(ProviderIcon {
            kind: "url".into(),
            value: url,
        }),
        None => Some(ProviderIcon {
            kind: "desktop".into(),
            value: "lyra".into(),
        }),
    };

    Some(ProviderHero {
        kind: "status".into(),
        title: title.to_string(),
        subtitle,
        badge,
        meta,
        progress,
        icon,
        accent: Some(APPLE_MUSIC_ACCENT.into()),
        action: Some(ProviderAction {
            kind: "provider".into(),
            action_id: Some("toggle".into()),
            value: None,
            payload: None,
            keep_open: true,
            refresh: true,
            toast: Some(if is_playing {
                "Paused".into()
            } else {
                "Playing".into()
            }),
        }),
        secondary_action: Some(ProviderAction {
            kind: "provider".into(),
            action_id: Some("next".into()),
            value: None,
            payload: None,
            keep_open: true,
            refresh: true,
            toast: Some("Skipped to Next Track".into()),
        }),
        copy_text: Some(if artist.is_empty() {
            title.to_string()
        } else {
            format!("{} — {}", title, artist)
        }),
    })
}

fn handle_status() -> ProviderResponse {
    let hero = get_live_status().and_then(|s| build_now_playing_hero(&s));
    ProviderResponse {
        version: PROTOCOL_VERSION,
        hero,
        items: Vec::new(),
        toast: None,
        refresh: false,
    }
}

// =============================================================================
// Query Handling (Dashboard, Controls, Drill-down, Catalog Search)
// =============================================================================

fn handle_query(req: &ProviderRequest) -> ProviderResponse {
    let q = req.query.trim();
    let q_low = q.to_ascii_lowercase();
    let kw = req.keyword.as_deref().unwrap_or("m");

    let live_status = if req.scoped { get_live_status() } else { None };
    let now_playing_hero = live_status.as_ref().and_then(build_now_playing_hero);

    // 1. Scoped empty dashboard (`m`, `music`, or `Music` tab)
    if req.scoped && q.is_empty() {
        return build_dashboard(kw, live_status.as_ref(), now_playing_hero);
    }

    // 2. Scoped instant playback controls & drill-downs
    if req.scoped {
        if let Some(resp) = try_control_subcommand(&q_low, now_playing_hero.as_ref()) {
            return resp;
        }
        if q_low == "queue" || q_low == "up next" {
            return build_queue_view(now_playing_hero);
        }
        if q_low == "library" || q_low.starts_with("library ") {
            let sub = q_low.strip_prefix("library").unwrap_or("").trim();
            return build_library_view(kw, sub, req.limit, now_playing_hero);
        }
        if let Some(id) = q.strip_prefix("album:") {
            return build_album_detail_view(kw, id.trim());
        }
        if let Some(id) = q.strip_prefix("playlist:") {
            return build_playlist_detail_view(kw, id.trim());
        }
        if let Some(id) = q.strip_prefix("artist:") {
            return build_artist_detail_view(kw, id.trim());
        }
    }

    // 3. Apple Music catalog search (`m daft punk`, `play around the world`, or unscoped global search)
    let limit = if req.scoped {
        req.limit.clamp(4, 10)
    } else {
        4
    };
    let limit_str = limit.to_string();
    let play_mode = req
        .keyword
        .as_deref()
        .is_some_and(|k| k.eq_ignore_ascii_case("play"));

    let mut args = vec!["--json", "search", q, "--limit", &limit_str];
    if play_mode {
        args.push("--type");
        args.push("songs");
    }

    let Some(data) = run_lyra_json(&args) else {
        return ProviderResponse {
            version: PROTOCOL_VERSION,
            hero: now_playing_hero,
            items: Vec::new(),
            toast: None,
            refresh: false,
        };
    };

    let mut items = Vec::new();
    let songs_cap = if req.scoped { limit } else { 3 };
    let albums_cap = if req.scoped { 4 } else { 2 };
    let artists_cap = if req.scoped { 3 } else { 1 };
    let playlists_cap = if req.scoped { 3 } else { 1 };

    if let Some(songs) = data.get("songs").and_then(|v| v.as_array()) {
        for (i, s) in songs.iter().take(songs_cap).enumerate() {
            let score = if req.scoped {
                960.0 - i as f64 * 14.0
            } else {
                340.0 - i as f64 * 20.0
            };
            if let Some(item) = song_to_item(kw, s, score, play_mode) {
                items.push(item);
            }
        }
    }
    if let Some(albums) = data.get("albums").and_then(|v| v.as_array()) {
        for (i, a) in albums.iter().take(albums_cap).enumerate() {
            let score = if req.scoped {
                760.0 - i as f64 * 12.0
            } else {
                260.0 - i as f64 * 15.0
            };
            if let Some(item) = album_to_item(kw, a, score) {
                items.push(item);
            }
        }
    }
    if let Some(artists) = data.get("artists").and_then(|v| v.as_array()) {
        for (i, a) in artists.iter().take(artists_cap).enumerate() {
            let score = if req.scoped {
                680.0 - i as f64 * 10.0
            } else {
                230.0 - i as f64 * 10.0
            };
            if let Some(item) = artist_to_item(kw, a, score) {
                items.push(item);
            }
        }
    }
    if let Some(playlists) = data.get("playlists").and_then(|v| v.as_array()) {
        for (i, p) in playlists.iter().take(playlists_cap).enumerate() {
            let score = if req.scoped {
                620.0 - i as f64 * 10.0
            } else {
                200.0 - i as f64 * 10.0
            };
            if let Some(item) = playlist_to_item(kw, p, score) {
                items.push(item);
            }
        }
    }

    ProviderResponse {
        version: PROTOCOL_VERSION,
        hero: if req.scoped { now_playing_hero } else { None },
        items,
        toast: None,
        refresh: false,
    }
}

fn build_dashboard(
    kw: &str,
    live_status: Option<&Value>,
    hero: Option<ProviderHero>,
) -> ProviderResponse {
    let mut items = Vec::new();
    let is_running = live_status.is_some();
    let is_playing = live_status
        .and_then(|s| s.get("state"))
        .and_then(|v| v.as_str())
        .is_some_and(|st| st.eq_ignore_ascii_case("playing"));

    if is_running {
        items.push(control_item(
            "ctrl:toggle",
            if is_playing { "Pause" } else { "Play" },
            "Toggle Apple Music playback",
            "Control",
            if is_playing { "pause" } else { "play" },
            "toggle",
            None,
            950.0,
        ));
        items.push(control_item(
            "ctrl:next",
            "Next Track",
            "Skip to the next song in queue",
            "Control",
            "next",
            "next",
            None,
            940.0,
        ));
        items.push(control_item(
            "ctrl:prev",
            "Previous Track",
            "Return to previous song",
            "Control",
            "prev",
            "prev",
            None,
            930.0,
        ));
        items.push(query_nav_item(
            "nav:queue",
            "Up Next Queue",
            "View upcoming tracks in Lyra",
            "Queue",
            "queue",
            format!("{} queue", kw),
            920.0,
        ));
    }

    items.push(query_nav_item(
        "nav:lib:songs",
        "Library Songs",
        "Browse saved tracks in your Apple Music library",
        "Library",
        "music",
        format!("{} library songs", kw),
        880.0,
    ));
    items.push(query_nav_item(
        "nav:lib:albums",
        "Library Albums",
        "Browse saved albums in your library",
        "Library",
        "album",
        format!("{} library albums", kw),
        870.0,
    ));
    items.push(query_nav_item(
        "nav:lib:playlists",
        "Library Playlists",
        "Browse your Apple Music playlists",
        "Library",
        "playlist",
        format!("{} library playlists", kw),
        860.0,
    ));
    items.push(query_nav_item(
        "nav:lib:favorites",
        "Favorite Songs",
        "Browse your favorited tracks",
        "Library",
        "heart",
        format!("{} library favorites", kw),
        850.0,
    ));

    if is_running {
        let vol_pct = live_status
            .and_then(|s| s.get("volume"))
            .and_then(|v| v.as_f64())
            .map(|v| (v * 100.0).round() as i32);
        let vol_sub = match vol_pct {
            Some(p) => format!("Current volume: {}%", p),
            None => "Adjust Lyra output volume".to_string(),
        };
        items.push(control_item(
            "ctrl:vol_up",
            "Volume +10%",
            &vol_sub,
            "Volume",
            "volume",
            "volume",
            Some(json!({ "arg": "+10" })),
            820.0,
        ));
        items.push(control_item(
            "ctrl:vol_down",
            "Volume -10%",
            &vol_sub,
            "Volume",
            "volume",
            "volume",
            Some(json!({ "arg": "-10" })),
            810.0,
        ));
    }

    items.push(ProviderItem {
        id: "open:lyra".into(),
        title: "Open Apple Music (Lyra)".into(),
        subtitle: if is_running {
            "Focus the running Lyra desktop player".into()
        } else {
            "Launch Lyra Apple Music player".into()
        },
        hint: "App".into(),
        category: "Apple Music".into(),
        score: 790.0,
        icon: Some(ProviderIcon {
            kind: "desktop".into(),
            value: "lyra".into(),
        }),
        preview_image: None,
        preview_subtitle: Some("Native Rust Apple Music desktop player (Lyra)".into()),
        action: ProviderAction {
            kind: "provider".into(),
            action_id: Some("open_lyra".into()),
            value: None,
            payload: None,
            keep_open: false,
            refresh: false,
            toast: None,
        },
        secondary_action: None,
    });

    ProviderResponse {
        version: PROTOCOL_VERSION,
        hero,
        items,
        toast: None,
        refresh: false,
    }
}

fn try_control_subcommand(q_low: &str, hero: Option<&ProviderHero>) -> Option<ProviderResponse> {
    let item = match q_low {
        "next" | "skip" => control_item(
            "cmd:next",
            "Next Track",
            "Skip to next song in Apple Music",
            "Control",
            "next",
            "next",
            None,
            1200.0,
        ),
        "prev" | "previous" | "back" => control_item(
            "cmd:prev",
            "Previous Track",
            "Return to previous song in Apple Music",
            "Control",
            "prev",
            "prev",
            None,
            1200.0,
        ),
        "pause" => control_item(
            "cmd:pause",
            "Pause Playback",
            "Pause Apple Music",
            "Control",
            "pause",
            "pause",
            None,
            1200.0,
        ),
        "play" | "resume" => control_item(
            "cmd:play",
            "Resume Playback",
            "Resume Apple Music",
            "Control",
            "play",
            "play",
            None,
            1200.0,
        ),
        "toggle" => control_item(
            "cmd:toggle",
            "Play / Pause",
            "Toggle Apple Music playback",
            "Control",
            "play",
            "toggle",
            None,
            1200.0,
        ),
        "stop" => control_item(
            "cmd:stop",
            "Stop Playback",
            "Stop Apple Music playback",
            "Control",
            "pause",
            "stop",
            None,
            1200.0,
        ),
        s if s.starts_with("vol ") || s.starts_with("volume ") => {
            let arg = s
                .split_whitespace()
                .nth(1)
                .unwrap_or("50")
                .trim_end_matches('%');
            control_item(
                "cmd:vol",
                &format!("Set Volume to {}", arg),
                "Adjust Lyra Apple Music volume",
                "Volume",
                "volume",
                "volume",
                Some(json!({ "arg": arg })),
                1200.0,
            )
        }
        _ => return None,
    };

    Some(ProviderResponse {
        version: PROTOCOL_VERSION,
        hero: hero.map(clone_hero),
        items: vec![item],
        toast: None,
        refresh: false,
    })
}

fn build_queue_view(hero: Option<ProviderHero>) -> ProviderResponse {
    let mut items = Vec::new();
    if let Some(arr) = run_lyra_json(&["--remote", "--json", "queue"])
        .and_then(|v| v.as_array().cloned())
    {
        for (i, entry) in arr.iter().take(20).enumerate() {
            let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let title = entry.get("title").and_then(|v| v.as_str()).unwrap_or("Unknown");
            let artist = entry.get("artist").and_then(|v| v.as_str()).unwrap_or("");
            let album = entry.get("album").and_then(|v| v.as_str()).unwrap_or("");
            let dur = entry.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0);
            let current = entry.get("current").and_then(|v| v.as_bool()).unwrap_or(false);

            let subtitle = format!(
                "{}{}{}",
                artist,
                if !album.is_empty() { format!(" · {}", album) } else { String::new() },
                if dur > 0 { format!(" · {}", fmt_duration(dur)) } else { String::new() }
            );
            items.push(ProviderItem {
                id: format!("queue:{}:{}", i, id),
                title: title.to_string(),
                subtitle,
                hint: if current { "Now Playing".into() } else { "Up Next".into() },
                category: "Queue".into(),
                score: 900.0 - i as f64 * 10.0,
                icon: Some(ProviderIcon {
                    kind: "glyph".into(),
                    value: if current { "play".into() } else { "music".into() },
                }),
                preview_image: None,
                preview_subtitle: None,
                action: ProviderAction {
                    kind: "provider".into(),
                    action_id: Some("play_track".into()),
                    value: None,
                    payload: Some(json!({ "id": id, "title": title, "artist": artist })),
                    keep_open: true,
                    refresh: true,
                    toast: Some(format!("Playing {}", title)),
                },
                secondary_action: None,
            });
        }
    }
    ProviderResponse {
        version: PROTOCOL_VERSION,
        hero,
        items,
        toast: None,
        refresh: false,
    }
}

fn build_library_view(
    kw: &str,
    sub: &str,
    limit: usize,
    hero: Option<ProviderHero>,
) -> ProviderResponse {
    let kind = match sub {
        "albums" => "albums",
        "artists" => "artists",
        "playlists" => "playlists",
        "favorites" | "favs" => "favorites",
        _ => "songs",
    };
    let mut items = Vec::new();
    if let Some(arr) = run_lyra_json(&["--json", "library", kind])
        .and_then(|v| v.as_array().cloned())
    {
        for (i, entry) in arr.iter().take(limit.clamp(8, 25)).enumerate() {
            let score = 950.0 - i as f64 * 8.0;
            let mapped = match kind {
                "albums" => album_to_item(kw, entry, score),
                "artists" => artist_to_item(kw, entry, score),
                "playlists" => playlist_to_item(kw, entry, score),
                _ => song_to_item(kw, entry, score, false),
            };
            if let Some(it) = mapped {
                items.push(it);
            }
        }
    }
    ProviderResponse {
        version: PROTOCOL_VERSION,
        hero,
        items,
        toast: None,
        refresh: false,
    }
}

fn build_album_detail_view(kw: &str, id: &str) -> ProviderResponse {
    let Some(album) = run_lyra_json(&["--json", "album", id]) else {
        return ProviderResponse {
            version: PROTOCOL_VERSION,
            ..Default::default()
        };
    };
    let title = album.get("title").and_then(|v| v.as_str()).unwrap_or("Album");
    let artist = album.get("artist").and_then(|v| v.as_str()).unwrap_or("");
    let year = album
        .get("release_year")
        .and_then(|v| v.as_u64())
        .map(|y| y.to_string())
        .unwrap_or_default();
    let genre = album.get("genre").and_then(|v| v.as_str()).unwrap_or("");
    let quality = traits_badge(album.get("traits"));
    let art_128 = artwork_url(album.get("artwork"), 128);
    let art_512 = artwork_url(album.get("artwork"), 512);

    let mut sub_parts = Vec::new();
    if !artist.is_empty() {
        sub_parts.push(artist.to_string());
    }
    if !year.is_empty() {
        sub_parts.push(year);
    }
    if !genre.is_empty() {
        sub_parts.push(genre.to_string());
    }

    let hero = ProviderHero {
        kind: "status".into(),
        title: title.to_string(),
        subtitle: sub_parts.join(" · "),
        badge: if quality.is_empty() {
            "Album".into()
        } else {
            quality
        },
        meta: "⏎ Play Album".into(),
        progress: None,
        icon: art_128.as_ref().map(|u| ProviderIcon {
            kind: "url".into(),
            value: u.clone(),
        }),
        accent: Some(APPLE_MUSIC_ACCENT.into()),
        action: Some(ProviderAction {
            kind: "provider".into(),
            action_id: Some("play_album".into()),
            value: None,
            payload: Some(json!({ "id": id, "title": title })),
            keep_open: false,
            refresh: false,
            toast: Some(format!("Playing {}", title)),
        }),
        secondary_action: None,
        copy_text: Some(format!("{} — {}", title, artist)),
    };

    let mut items = Vec::new();
    if let Some(tracks) = album.get("tracks").and_then(|v| v.as_array()) {
        for (i, t) in tracks.iter().take(25).enumerate() {
            let tid = t.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let ttitle = t.get("title").and_then(|v| v.as_str()).unwrap_or("Track");
            let tartist = t.get("artist").and_then(|v| v.as_str()).unwrap_or(artist);
            let tnum = t.get("track_number").and_then(|v| v.as_u64()).unwrap_or((i + 1) as u64);
            let dur = t.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0);
            let t_art_128 = artwork_url(t.get("artwork"), 128).or_else(|| art_128.clone());
            let t_art_512 = artwork_url(t.get("artwork"), 512).or_else(|| art_512.clone());
            items.push(ProviderItem {
                id: format!("album_track:{}", tid),
                title: format!("{}. {}", tnum, ttitle),
                subtitle: format!(
                    "{}{}",
                    tartist,
                    if dur > 0 { format!(" · {}", fmt_duration(dur)) } else { String::new() }
                ),
                hint: "Play".into(),
                category: title.to_string(),
                score: 950.0 - i as f64 * 5.0,
                icon: t_art_128.map(|u| ProviderIcon {
                    kind: "url".into(),
                    value: u,
                }),
                preview_image: t_art_512,
                preview_subtitle: Some(format!("{}\n{}", tartist, title)),
                action: ProviderAction {
                    kind: "provider".into(),
                    action_id: Some("play_track".into()),
                    value: None,
                    payload: Some(json!({ "id": tid, "title": ttitle, "artist": tartist })),
                    keep_open: false,
                    refresh: false,
                    toast: Some(format!("Playing {}", ttitle)),
                },
                secondary_action: album
                    .get("artist_id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|aid| ProviderAction {
                        kind: "query".into(),
                        action_id: None,
                        value: Some(format!("{} artist:{}", kw, aid)),
                        payload: None,
                        keep_open: true,
                        refresh: false,
                        toast: None,
                    }),
            });
        }
    }

    ProviderResponse {
        version: PROTOCOL_VERSION,
        hero: Some(hero),
        items,
        toast: None,
        refresh: false,
    }
}

fn build_playlist_detail_view(kw: &str, id: &str) -> ProviderResponse {
    let Some(pl) = run_lyra_json(&["--json", "playlist", id]) else {
        return ProviderResponse {
            version: PROTOCOL_VERSION,
            ..Default::default()
        };
    };
    let title = pl.get("title").and_then(|v| v.as_str()).unwrap_or("Playlist");
    let curator = pl.get("curator").and_then(|v| v.as_str()).unwrap_or("Apple Music");
    let art_128 = artwork_url(pl.get("artwork"), 128);

    let hero = ProviderHero {
        kind: "status".into(),
        title: title.to_string(),
        subtitle: format!("{} · Playlist", curator),
        badge: "Playlist".into(),
        meta: "⏎ Play Playlist".into(),
        progress: None,
        icon: art_128.map(|u| ProviderIcon {
            kind: "url".into(),
            value: u,
        }),
        accent: Some(APPLE_MUSIC_ACCENT.into()),
        action: Some(ProviderAction {
            kind: "provider".into(),
            action_id: Some("play_playlist".into()),
            value: None,
            payload: Some(json!({ "id": id, "title": title })),
            keep_open: false,
            refresh: false,
            toast: Some(format!("Playing {}", title)),
        }),
        secondary_action: None,
        copy_text: Some(title.to_string()),
    };

    let mut items = Vec::new();
    if let Some(tracks) = pl.get("tracks").and_then(|v| v.as_array()) {
        for (i, t) in tracks.iter().take(25).enumerate() {
            if let Some(it) = song_to_item(kw, t, 950.0 - i as f64 * 5.0, false) {
                items.push(it);
            }
        }
    }

    ProviderResponse {
        version: PROTOCOL_VERSION,
        hero: Some(hero),
        items,
        toast: None,
        refresh: false,
    }
}

fn build_artist_detail_view(kw: &str, id: &str) -> ProviderResponse {
    let Some(artist) = run_lyra_json(&["--json", "artist", id]) else {
        return ProviderResponse {
            version: PROTOCOL_VERSION,
            ..Default::default()
        };
    };
    let name = artist.get("name").and_then(|v| v.as_str()).unwrap_or("Artist");
    let genre = artist.get("genre").and_then(|v| v.as_str()).unwrap_or("Artist");
    let art_128 = artwork_url(artist.get("artwork"), 128);

    let hero = ProviderHero {
        kind: "status".into(),
        title: name.to_string(),
        subtitle: format!("{} · Apple Music Artist", genre),
        badge: "Artist".into(),
        meta: "Top Songs & Albums".into(),
        progress: None,
        icon: art_128.map(|u| ProviderIcon {
            kind: "url".into(),
            value: u,
        }),
        accent: Some(APPLE_MUSIC_ACCENT.into()),
        action: None,
        secondary_action: None,
        copy_text: Some(name.to_string()),
    };

    let mut items = Vec::new();
    if let Some(songs) = artist.get("top_songs").and_then(|v| v.as_array()) {
        for (i, s) in songs.iter().take(8).enumerate() {
            if let Some(it) = song_to_item(kw, s, 950.0 - i as f64 * 10.0, false) {
                items.push(it);
            }
        }
    }
    if let Some(albums) = artist.get("albums").and_then(|v| v.as_array()) {
        for (i, a) in albums.iter().take(8).enumerate() {
            if let Some(it) = album_to_item(kw, a, 780.0 - i as f64 * 10.0) {
                items.push(it);
            }
        }
    }

    ProviderResponse {
        version: PROTOCOL_VERSION,
        hero: Some(hero),
        items,
        toast: None,
        refresh: false,
    }
}

// =============================================================================
// Execute Action Handling
// =============================================================================

fn handle_execute(req: &ProviderRequest) -> ProviderResponse {
    let action_id = req.action_id.as_deref().unwrap_or("");
    let payload = req.payload.as_ref();

    let (toast, refresh) = match action_id {
        "play_track" | "play_album" | "play_playlist" => {
            let id = payload
                .and_then(|p| p.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let title = payload
                .and_then(|p| p.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("Apple Music");
            if !id.is_empty() && ensure_lyra_running() {
                let ok = run_lyra_remote_ok(&["play", id]);
                if ok {
                    (Some(format!("Playing {}", title)), true)
                } else {
                    (Some(format!("Failed to play {}", title)), false)
                }
            } else {
                (Some("Could not connect to Lyra".into()), false)
            }
        }
        "toggle" => {
            if ensure_lyra_running() {
                let _ = run_lyra_remote_ok(&["toggle"]);
                (Some("Toggled Playback".into()), true)
            } else {
                (Some("Lyra is not running".into()), false)
            }
        }
        "play" => {
            if ensure_lyra_running() {
                let _ = run_lyra_remote_ok(&["play"]);
                (Some("Playing".into()), true)
            } else {
                (Some("Lyra is not running".into()), false)
            }
        }
        "pause" => {
            let _ = run_lyra_remote_ok(&["pause"]);
            (Some("Paused".into()), true)
        }
        "stop" => {
            let _ = run_lyra_remote_ok(&["stop"]);
            (Some("Stopped".into()), true)
        }
        "next" => {
            let _ = run_lyra_remote_ok(&["next"]);
            (Some("Next Track".into()), true)
        }
        "prev" => {
            let _ = run_lyra_remote_ok(&["prev"]);
            (Some("Previous Track".into()), true)
        }
        "volume" => {
            let arg = payload
                .and_then(|p| p.get("arg"))
                .and_then(|v| v.as_str())
                .unwrap_or("+5");
            let _ = run_lyra_remote_ok(&["vol", arg]);
            (Some(format!("Volume {}", arg)), true)
        }
        "open_lyra" => {
            raise_or_launch_lyra();
            (None, false)
        }
        _ => (None, false),
    };

    ProviderResponse {
        version: PROTOCOL_VERSION,
        hero: None,
        items: Vec::new(),
        toast,
        refresh,
    }
}

// =============================================================================
// JSON Entity Converters
// =============================================================================

fn song_to_item(kw: &str, s: &Value, score: f64, play_mode: bool) -> Option<ProviderItem> {
    let id = s.get("id").and_then(|v| v.as_str())?;
    let title = s.get("title").and_then(|v| v.as_str())?;
    let artist = s.get("artist").and_then(|v| v.as_str()).unwrap_or("");
    let album = s.get("album").and_then(|v| v.as_str()).unwrap_or("");
    let dur = s.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0);
    let genre = s.get("genre").and_then(|v| v.as_str()).unwrap_or("");
    let quality = traits_badge(s.get("traits"));

    let mut sub_parts = Vec::new();
    if !artist.is_empty() {
        sub_parts.push(artist.to_string());
    }
    if !album.is_empty() {
        sub_parts.push(album.to_string());
    }
    if dur > 0 {
        sub_parts.push(fmt_duration(dur));
    }
    if !quality.is_empty() {
        sub_parts.push(quality.clone());
    }

    let art_128 = artwork_url(s.get("artwork"), 128);
    let art_512 = artwork_url(s.get("artwork"), 512);
    let icon = match art_128 {
        Some(url) => ProviderIcon {
            kind: "url".into(),
            value: url,
        },
        None => ProviderIcon {
            kind: "glyph".into(),
            value: "music".into(),
        },
    };

    let mut ql_lines = Vec::new();
    if !artist.is_empty() {
        ql_lines.push(artist.to_string());
    }
    let mut detail = Vec::new();
    if !album.is_empty() {
        detail.push(album.to_string());
    }
    if !genre.is_empty() {
        detail.push(genre.to_string());
    }
    if !quality.is_empty() {
        detail.push(quality);
    }
    if !detail.is_empty() {
        ql_lines.push(detail.join(" · "));
    }

    let secondary_action = s
        .get("album_id")
        .and_then(|v| v.as_str())
        .filter(|a| !a.is_empty())
        .map(|aid| ProviderAction {
            kind: "query".into(),
            action_id: None,
            value: Some(format!("{} album:{}", kw, aid)),
            payload: None,
            keep_open: true,
            refresh: false,
            toast: None,
        });

    Some(ProviderItem {
        id: format!("song:{}", id),
        title: title.to_string(),
        subtitle: sub_parts.join(" · "),
        hint: if play_mode { "Play".into() } else { "Song".into() },
        category: "Apple Music".into(),
        score,
        icon: Some(icon),
        preview_image: art_512,
        preview_subtitle: Some(ql_lines.join("\n")),
        action: ProviderAction {
            kind: "provider".into(),
            action_id: Some("play_track".into()),
            value: None,
            payload: Some(json!({ "id": id, "title": title, "artist": artist })),
            keep_open: false,
            refresh: false,
            toast: Some(format!("Playing {}", title)),
        },
        secondary_action,
    })
}

fn album_to_item(kw: &str, a: &Value, score: f64) -> Option<ProviderItem> {
    let id = a.get("id").and_then(|v| v.as_str())?;
    let title = a.get("title").and_then(|v| v.as_str())?;
    let artist = a.get("artist").and_then(|v| v.as_str()).unwrap_or("");
    let year = a
        .get("release_year")
        .and_then(|v| v.as_u64())
        .map(|y| y.to_string())
        .unwrap_or_default();
    let quality = traits_badge(a.get("traits"));

    let mut sub_parts = Vec::new();
    if !artist.is_empty() {
        sub_parts.push(artist.to_string());
    }
    sub_parts.push("Album".to_string());
    if !year.is_empty() {
        sub_parts.push(year.clone());
    }
    if !quality.is_empty() {
        sub_parts.push(quality.clone());
    }

    let art_128 = artwork_url(a.get("artwork"), 128);
    let art_512 = artwork_url(a.get("artwork"), 512);
    let icon = match art_128 {
        Some(url) => ProviderIcon {
            kind: "url".into(),
            value: url,
        },
        None => ProviderIcon {
            kind: "glyph".into(),
            value: "album".into(),
        },
    };

    Some(ProviderItem {
        id: format!("album:{}", id),
        title: title.to_string(),
        subtitle: sub_parts.join(" · "),
        hint: "Album".into(),
        category: "Apple Music".into(),
        score,
        icon: Some(icon),
        preview_image: art_512,
        preview_subtitle: Some(format!(
            "{}\nAlbum{}",
            artist,
            if !year.is_empty() { format!(" · {}", year) } else { String::new() }
        )),
        action: ProviderAction {
            kind: "query".into(),
            action_id: None,
            value: Some(format!("{} album:{}", kw, id)),
            payload: None,
            keep_open: true,
            refresh: false,
            toast: None,
        },
        secondary_action: Some(ProviderAction {
            kind: "provider".into(),
            action_id: Some("play_album".into()),
            value: None,
            payload: Some(json!({ "id": id, "title": title })),
            keep_open: false,
            refresh: false,
            toast: Some(format!("Playing {}", title)),
        }),
    })
}

fn artist_to_item(kw: &str, a: &Value, score: f64) -> Option<ProviderItem> {
    let id = a.get("id").and_then(|v| v.as_str())?;
    let name = a.get("name").and_then(|v| v.as_str())?;
    let genre = a.get("genre").and_then(|v| v.as_str()).unwrap_or("");

    let subtitle = if genre.is_empty() {
        "Apple Music Artist".to_string()
    } else {
        format!("{} · Artist", genre)
    };
    let art_128 = artwork_url(a.get("artwork"), 128);
    let art_512 = artwork_url(a.get("artwork"), 512);
    let icon = match art_128 {
        Some(url) => ProviderIcon {
            kind: "url".into(),
            value: url,
        },
        None => ProviderIcon {
            kind: "glyph".into(),
            value: "artist".into(),
        },
    };

    Some(ProviderItem {
        id: format!("artist:{}", id),
        title: name.to_string(),
        subtitle: subtitle.clone(),
        hint: "Artist".into(),
        category: "Apple Music".into(),
        score,
        icon: Some(icon),
        preview_image: art_512,
        preview_subtitle: Some(subtitle),
        action: ProviderAction {
            kind: "query".into(),
            action_id: None,
            value: Some(format!("{} artist:{}", kw, id)),
            payload: None,
            keep_open: true,
            refresh: false,
            toast: None,
        },
        secondary_action: None,
    })
}

fn playlist_to_item(kw: &str, p: &Value, score: f64) -> Option<ProviderItem> {
    let id = p.get("id").and_then(|v| v.as_str())?;
    let title = p.get("title").and_then(|v| v.as_str())?;
    let curator = p.get("curator").and_then(|v| v.as_str()).unwrap_or("Apple Music");

    let subtitle = format!("{} · Playlist", curator);
    let art_128 = artwork_url(p.get("artwork"), 128);
    let art_512 = artwork_url(p.get("artwork"), 512);
    let icon = match art_128 {
        Some(url) => ProviderIcon {
            kind: "url".into(),
            value: url,
        },
        None => ProviderIcon {
            kind: "glyph".into(),
            value: "playlist".into(),
        },
    };

    Some(ProviderItem {
        id: format!("playlist:{}", id),
        title: title.to_string(),
        subtitle: subtitle.clone(),
        hint: "Playlist".into(),
        category: "Apple Music".into(),
        score,
        icon: Some(icon),
        preview_image: art_512,
        preview_subtitle: Some(subtitle),
        action: ProviderAction {
            kind: "query".into(),
            action_id: None,
            value: Some(format!("{} playlist:{}", kw, id)),
            payload: None,
            keep_open: true,
            refresh: false,
            toast: None,
        },
        secondary_action: Some(ProviderAction {
            kind: "provider".into(),
            action_id: Some("play_playlist".into()),
            value: None,
            payload: Some(json!({ "id": id, "title": title })),
            keep_open: false,
            refresh: false,
            toast: Some(format!("Playing {}", title)),
        }),
    })
}

#[allow(clippy::too_many_arguments)]
fn control_item(
    id: &str,
    title: &str,
    subtitle: &str,
    hint: &str,
    glyph: &str,
    action_id: &str,
    payload: Option<Value>,
    score: f64,
) -> ProviderItem {
    ProviderItem {
        id: id.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        hint: hint.into(),
        category: "Apple Music".into(),
        score,
        icon: Some(ProviderIcon {
            kind: "glyph".into(),
            value: glyph.into(),
        }),
        preview_image: None,
        preview_subtitle: Some(subtitle.into()),
        action: ProviderAction {
            kind: "provider".into(),
            action_id: Some(action_id.into()),
            value: None,
            payload,
            keep_open: true,
            refresh: true,
            toast: None,
        },
        secondary_action: None,
    }
}

fn query_nav_item(
    id: &str,
    title: &str,
    subtitle: &str,
    hint: &str,
    glyph: &str,
    next_query: String,
    score: f64,
) -> ProviderItem {
    ProviderItem {
        id: id.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        hint: hint.into(),
        category: "Apple Music".into(),
        score,
        icon: Some(ProviderIcon {
            kind: "glyph".into(),
            value: glyph.into(),
        }),
        preview_image: None,
        preview_subtitle: Some(subtitle.into()),
        action: ProviderAction {
            kind: "query".into(),
            action_id: None,
            value: Some(next_query),
            payload: None,
            keep_open: true,
            refresh: false,
            toast: None,
        },
        secondary_action: None,
    }
}

fn artwork_url(art: Option<&Value>, px: u32) -> Option<String> {
    let tpl = art?.get("url_template")?.as_str()?;
    if tpl.is_empty() {
        return None;
    }
    let s = px.to_string();
    Some(tpl.replace("{w}", &s).replace("{h}", &s))
}

fn traits_badge(traits: Option<&Value>) -> String {
    let Some(t) = traits else {
        return String::new();
    };
    if t.get("hi_res_lossless").and_then(|v| v.as_bool()) == Some(true) {
        return "Hi-Res Lossless".into();
    }
    if t.get("atmos").and_then(|v| v.as_bool()) == Some(true) {
        return "Dolby Atmos".into();
    }
    if t.get("lossless").and_then(|v| v.as_bool()) == Some(true) {
        return "Lossless".into();
    }
    String::new()
}

fn fmt_duration(ms: u64) -> String {
    let secs = ms / 1000;
    let m = secs / 60;
    let s = secs % 60;
    format!("{}:{:02}", m, s)
}

fn clone_hero(h: &ProviderHero) -> ProviderHero {
    ProviderHero {
        kind: h.kind.clone(),
        title: h.title.clone(),
        subtitle: h.subtitle.clone(),
        badge: h.badge.clone(),
        meta: h.meta.clone(),
        progress: h.progress,
        icon: h.icon.as_ref().map(|i| ProviderIcon {
            kind: i.kind.clone(),
            value: i.value.clone(),
        }),
        accent: h.accent.clone(),
        action: h.action.as_ref().map(clone_action),
        secondary_action: h.secondary_action.as_ref().map(clone_action),
        copy_text: h.copy_text.clone(),
    }
}

fn clone_action(a: &ProviderAction) -> ProviderAction {
    ProviderAction {
        kind: a.kind.clone(),
        action_id: a.action_id.clone(),
        value: a.value.clone(),
        payload: a.payload.clone(),
        keep_open: a.keep_open,
        refresh: a.refresh,
        toast: a.toast.clone(),
    }
}
