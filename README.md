# spotlight-rs

A fast, native Wayland **Liquid Glass** Spotlight launcher for Linux / Hyprland written in Rust (`wgpu` + `cosmic-text` + `smithay-client-toolkit`), featuring real-time 240 Hz compositor refraction via [`libglass`](https://github.com/DjDeveloperr/libglass), an extensible **Provider API**, and a flagship **Apple Music ([Lyra](https://github.com/DjDeveloperr/lyra))** integration.

![spotlight-rs with Apple Music provider](assets/screenshot.png)

---

## Features

- **Real-Time 240 Hz Liquid Glass** — Integrates natively with [`libglass`](https://github.com/DjDeveloperr/libglass) (`libglass_hypr.so`) over lock-free POSIX shared memory (`/dev/shm/libglass-<euid>`) for zero-copy uniform Gaussian optical frost, $C^2$ curved-lip Snell refraction, continuous Apple corners, and a crisp hairline rim. Falls back automatically to a matching `wgpu` shader when the compositor plugin isn't loaded.
- **Instant Daemon & Stateful Toggle** — Resident daemon (`spotlight --daemon`) listening on `$XDG_RUNTIME_DIR/spotlight.sock`. Pressing your shortcut (`spotlight --toggle`) smoothly opens/closes with critically-damped spring physics while preserving your query and selection state.
- **Native Keyboard Editing** — Wayland key repeat (`get_keyboard_with_repeat`), text selection (`Ctrl+A`, `Shift+Arrows`, word navigation/deletion), and clipboard cut/copy/paste (`wl-copy`/`wl-paste`).
- **Built-In Engines & Live Auto-Indexing** — Fuzzy desktop app launcher (`nucleo-matcher`) with live Linux `inotify` watching over `.desktop` and provider directories (newly installed apps and icons appear immediately with zero restart), periodic background file indexing, math calculator, unit & currency converter, world clock / timezone converter, Omarchy actions, web search shortcuts, and Quick Look previews.
- **Extensible Provider API v1** — Any app (music players, browsers, notes, tools) can plug in search results, custom capsule tabs, keyword scopes, live hero/status cards, async artwork, drill-down sub-views, and custom actions via TOML manifests (`~/.config/spotlight/providers/*.toml`) or dynamic IPC registration. See [`PROVIDERS.md`](PROVIDERS.md).
- **Flagship Apple Music Provider (`spotlight-provider-lyra`)** — Searches Apple Music catalog & your library via `lyra-cli` + D-Bus MPRIS (`org.mpris.MediaPlayer2.lyra` / `org.lyra.Control`), renders a live Now Playing hero card with album artwork, supports album/artist/playlist drill-down, Quick Look 512×512 cover previews, and instant playback/queue controls.

---

## Quick Start

### 1. Build & Install

```bash
cargo build --release
install -Dm755 target/release/spotlight ~/.local/bin/spotlight
install -Dm755 target/release/spotlight-provider-lyra ~/.local/bin/spotlight-provider-lyra
```

### 2. Enable the Apple Music (Lyra) Provider (Optional)

```bash
install -Dm644 providers/apple-music.toml ~/.config/spotlight/providers/apple-music.toml
```

### 3. Enable Real-Time 240 Hz Liquid Glass on Hyprland (Recommended)

Install and load `libglass_hypr.so` from [`DjDeveloperr/libglass`](https://github.com/DjDeveloperr/libglass). Spotlight automatically detects the live plugin over `/dev/shm/libglass-<euid>` and switches to real-time compositor glass with ~0 ms open latency.

### 4. Run the Daemon & Bind a Key

```bash
spotlight --daemon &
```

Bind your preferred shortcut (e.g. `Super+Space`) in Hyprland to:

```bash
spotlight --toggle
```

---

## Switch to an open window

On Hyprland, search **All** or **Apps** by application name or window title. A **Switch** row shows the workspace and current title. Press **Enter** to focus the most recently used window, or choose a specific window with the arrow keys. A closed app launches normally. **Ctrl+Enter** requests a new window using the app’s desktop action when available, otherwise it launches the app again. Single-instance apps may reuse their existing window.

When an app name is also a provider keyword, type the name alone to select the app. Add a space or search terms to use the provider, for example `cirrus ` or `lyra jazz`. Other compositors keep the normal desktop launcher behavior.

## CLI & IPC Commands

| Command | Description |
| --- | --- |
| `spotlight --daemon` | Run resident Wayland daemon on `$XDG_RUNTIME_DIR/spotlight.sock` |
| `spotlight --toggle` | Toggle Spotlight visibility (preserves state) |
| `spotlight --show [query]` | Open Spotlight, optionally pre-filled with a query (e.g. `m daft punk`) |
| `spotlight --hide` | Smoothly close Spotlight |
| `spotlight --reload-providers` | Hot-reload `~/.config/spotlight/providers/*.toml` |

---

## Provider Protocol

See [`PROVIDERS.md`](PROVIDERS.md) for the full Provider API v1 manifest specification, JSON stdin/stdout & Unix socket request/response schemas, action callbacks, and dynamic IPC registration.

## License

MIT — see [LICENSE](LICENSE).
