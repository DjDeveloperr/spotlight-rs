# Spotlight Provider API (v1)

Spotlight supports an open, versioned **Provider API** so any Linux desktop app, CLI tool, or background daemon (music players, browsers, note apps, clipboard managers, window switchers, dev tools) can plug live search results, inline status / Now Playing cards, artwork, and actions directly into Spotlight.

---

## 1. Registering a Provider

### Option A — Manifest file (recommended)

Drop a TOML manifest into either:
- `~/.config/spotlight/providers/<id>.toml` (per-user; overrides system manifests with the same `id`)
- `/usr/share/spotlight/providers/<id>.toml` (system-wide)

```toml
version = 1
id = "apple-music"
name = "Apple Music"
description = "Search Apple Music, browse library, and control Lyra playback"
icon = "lyra"                  # Desktop icon name, absolute path, or builtin glyph
accent = "#fa233b"             # Optional hex accent color
tab = "Music"                  # Optional: adds a first-class capsule tab in Spotlight
keywords = ["m", "music", "am", "play", "lyra", "song"]

global_search = true           # Also contribute results to unscoped `All` queries
min_query_len = 2              # Minimum query length for unscoped global search
debounce_ms = 140              # Debounce before async invocation (ms)
timeout_ms = 3500              # Hard execution timeout (ms)
priority = 90.0                # Higher priority sorts earlier in tabs & tie-breaks
supports_status = true         # Supports live status / Now Playing hero cards
supports_empty_query = true    # Called when scoped keyword or tab has empty query

[transport]
kind = "stdio"                 # "stdio" or "unix_socket"
command = ["~/.local/bin/spotlight-provider-lyra"]
```

For resident daemons with zero spawn latency, use `unix_socket`:

```toml
[transport]
kind = "unix_socket"
socket = "$XDG_RUNTIME_DIR/my-app-spotlight.sock"
```

### Option B — Dynamic runtime IPC registration

Any running app can register/unregister itself over `$XDG_RUNTIME_DIR/spotlight.sock` (one newline-delimited command):

- `register-provider <manifest-json>\n`
- `unregister-provider <id>\n`
- `reload-providers\n` (re-reads `~/.config/spotlight/providers/*.toml` live)

---

## 2. Wire Protocol (JSON v1)

Both `stdio` and `unix_socket` transports exchange **one JSON request line → one JSON response**.

### Request (`Spotlight → Provider`)

```json
{
  "version": 1,
  "op": "query",
  "query": "daft punk",
  "raw_query": "m daft punk",
  "keyword": "m",
  "scoped": true,
  "limit": 12,
  "action_id": null,
  "payload": null,
  "modifiers": { "ctrl": false, "alt": false, "shift": false }
}
```

- `op`:
  - `"query"`: Return optional `hero` + ranked `items` for `query`.
  - `"status"`: Return lightweight live status `hero` (e.g. Now Playing).
  - `"execute"`: Run `action_id` with `payload` and `modifiers`; may return `toast` and `refresh: true`.

### Response (`Provider → Spotlight`)

```json
{
  "version": 1,
  "hero": {
    "kind": "status",
    "title": "One More Time",
    "subtitle": "Daft Punk · Discovery · Lossless",
    "badge": "Playing",
    "meta": "1:24 / 5:20",
    "progress": 0.26,
    "icon": { "kind": "url", "value": "https://.../128x128bb.jpg" },
    "accent": "#fa233b",
    "action": { "kind": "provider", "action_id": "toggle", "keep_open": true, "refresh": true },
    "secondary_action": { "kind": "provider", "action_id": "next", "keep_open": true, "refresh": true },
    "copy_text": "One More Time — Daft Punk"
  },
  "items": [
    {
      "id": "track:697195462",
      "title": "One More Time",
      "subtitle": "Daft Punk · Discovery · 5:20 · Lossless",
      "hint": "Song",
      "category": "Music",
      "score": 980.0,
      "icon": { "kind": "url", "value": "https://.../128x128bb.jpg" },
      "preview_image": "https://.../512x512bb.jpg",
      "preview_subtitle": "Discovery (2000) · Dance · Lossless ALAC",
      "action": {
        "kind": "provider",
        "action_id": "play_track",
        "payload": { "id": "697195462" },
        "toast": "Playing One More Time"
      },
      "secondary_action": {
        "kind": "query",
        "value": "m album:697194953"
      }
    }
  ],
  "toast": null,
  "refresh": false
}
```

### Supported `icon.kind` values
- `"desktop"` — freedesktop icon theme name (e.g. `"lyra"`, `"firefox"`)
- `"glyph"` — built-in monochrome SVG glyph (`"music"`, `"play"`, `"pause"`, `"next"`, `"prev"`, `"volume"`, `"album"`, `"artist"`, `"playlist"`, `"queue"`, `"heart"`, `"web"`, `"action"`, `"doc"`, `"image"`, `"video"`, `"file"`, `"app"`)
- `"path"` — local image file path
- `"url"` — HTTP(S) image URL (downloaded asynchronously & cached on disk in `~/.cache/spotlight/art/`)

### Supported `action.kind` values
- `"provider"` — calls back into the provider with `op: "execute"`, `action_id`, and `payload`
- `"query"` — drills down inside Spotlight by replacing the search query with `value` (great for albums, playlists, folders, sub-menus!)
- `"exec"` — spawns shell command in `value`
- `"url"` — opens URL in `value`
- `"file"` — opens file path in `value`
- `"copy"` — copies `value` to clipboard and shows a toast

---

## 3. Minimal Example Provider (Python, 18 lines)

```python
#!/usr/bin/env python3
import json, sys

req = json.loads(sys.stdin.readline())
if req["op"] == "query":
    q = req["query"].strip()
    print(json.dumps({
        "version": 1,
        "items": [{
            "id": f"note:{q}",
            "title": f"Quick Note: {q or 'Inbox'}",
            "subtitle": "Append to ~/Notes/inbox.md",
            "hint": "Note",
            "score": 800,
            "icon": {"kind": "glyph", "value": "doc"},
            "action": {"kind": "copy", "value": q, "toast": "Copied note"}
        }]
    }))
```
