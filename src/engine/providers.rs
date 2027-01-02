//! Extensible Spotlight Provider API (v1).
//!
//! Any desktop app or CLI tool can plug search results, live status/now-playing
//! hero cards, inline actions, drill-down subqueries, and artwork into Spotlight
//! without modifying Spotlight itself.
//!
//! Providers are discovered from:
//! - `/usr/share/spotlight/providers/*.toml`
//! - `~/.config/spotlight/providers/*.toml` (user overrides system by `id`)
//! - Dynamic runtime registration via `$XDG_RUNTIME_DIR/spotlight.sock`
//!   (`register-provider <json>`, `unregister-provider <id>`, `reload-providers`)

use crate::config;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};

pub const PROTOCOL_VERSION: u32 = 1;

// =============================================================================
// Manifest Schema (`~/.config/spotlight/providers/<id>.toml`)
// =============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderManifest {
    #[serde(default = "default_version")]
    pub version: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: String,
    /// Optional hex accent color (`#fa233b`).
    #[serde(default)]
    pub accent: Option<String>,
    /// Optional capsule tab label in Spotlight's tab strip (e.g. `"Music"`).
    #[serde(default)]
    pub tab: Option<String>,
    /// Prefix keywords that scope Spotlight directly to this provider (`m`, `music`, ...).
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Contribute results to unscoped `All` queries when `query.len() >= min_query_len`.
    #[serde(default)]
    pub global_search: bool,
    #[serde(default = "default_min_query_len")]
    pub min_query_len: usize,
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_priority")]
    pub priority: f64,
    #[serde(default)]
    pub supports_status: bool,
    #[serde(default = "default_true")]
    pub supports_empty_query: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub transport: ProviderTransport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderTransport {
    Stdio {
        command: Vec<String>,
        #[serde(default)]
        env: HashMap<String, String>,
    },
    UnixSocket {
        socket: String,
    },
}

fn default_version() -> u32 {
    PROTOCOL_VERSION
}
fn default_min_query_len() -> usize {
    2
}
fn default_debounce_ms() -> u64 {
    140
}
fn default_timeout_ms() -> u64 {
    2500
}
fn default_priority() -> f64 {
    50.0
}
fn default_true() -> bool {
    true
}

// =============================================================================
// Wire Protocol Schema (JSON v1 over stdio or unix_socket)
// =============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderModifiers {
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderRequest {
    pub version: u32,
    /// `"query"` | `"status"` | `"execute"`
    pub op: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub raw_query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    #[serde(default)]
    pub scoped: bool,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default)]
    pub modifiers: ProviderModifiers,
}

fn default_limit() -> usize {
    12
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderResponse {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub hero: Option<ProviderHero>,
    #[serde(default)]
    pub items: Vec<ProviderItem>,
    #[serde(default)]
    pub toast: Option<String>,
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderIcon {
    /// `"desktop"` | `"glyph"` | `"path"` | `"url"`
    pub kind: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAction {
    /// `"provider"` | `"exec"` | `"url"` | `"file"` | `"copy"` | `"query"`
    pub kind: String,
    #[serde(default)]
    pub action_id: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
    /// Keep Spotlight open after executing (great for Play/Pause, Next, Volume).
    #[serde(default)]
    pub keep_open: bool,
    /// Immediately refresh provider status/results after executing.
    #[serde(default)]
    pub refresh: bool,
    /// Optional optimistic toast shown immediately.
    #[serde(default)]
    pub toast: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderHero {
    /// `"status"` (Now Playing / live widget) or `"answer"`
    #[serde(default = "default_hero_kind")]
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub badge: String,
    #[serde(default)]
    pub meta: String,
    #[serde(default)]
    pub progress: Option<f32>,
    #[serde(default)]
    pub icon: Option<ProviderIcon>,
    #[serde(default)]
    pub accent: Option<String>,
    #[serde(default)]
    pub action: Option<ProviderAction>,
    #[serde(default)]
    pub secondary_action: Option<ProviderAction>,
    #[serde(default)]
    pub copy_text: Option<String>,
}

fn default_hero_kind() -> String {
    "status".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub hint: String,
    #[serde(default)]
    pub category: String,
    #[serde(default = "default_item_score")]
    pub score: f64,
    #[serde(default)]
    pub icon: Option<ProviderIcon>,
    #[serde(default)]
    pub preview_image: Option<String>,
    #[serde(default)]
    pub preview_subtitle: Option<String>,
    pub action: ProviderAction,
    #[serde(default)]
    pub secondary_action: Option<ProviderAction>,
}

fn default_item_score() -> f64 {
    500.0
}

// =============================================================================
// Transport Execution (with hard timeouts)
// =============================================================================

impl ProviderTransport {
    pub fn call(&self, req: &ProviderRequest, timeout: Duration) -> Result<ProviderResponse, String> {
        let mut line = serde_json::to_string(req).map_err(|e| format!("serialize: {e}"))?;
        line.push('\n');

        match self {
            ProviderTransport::Stdio { command, env } => {
                let (bin, args) = command
                    .split_first()
                    .ok_or_else(|| "provider command is empty".to_string())?;
                let expanded_bin = expand_path_str(bin);
                let mut cmd = Command::new(&expanded_bin);
                for a in args {
                    cmd.arg(expand_path_str(a));
                }
                for (k, v) in env {
                    cmd.env(k, expand_path_str(v));
                }
                cmd.stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());

                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("spawn {}: {e}", expanded_bin))?;

                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(line.as_bytes());
                    let _ = stdin.flush();
                }

                let mut stdout = child
                    .stdout
                    .take()
                    .ok_or_else(|| "provider stdout unavailable".to_string())?;

                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || {
                    let mut buf = String::new();
                    let res = stdout.read_to_string(&mut buf).map(|_| buf);
                    let _ = tx.send(res);
                });

                match rx.recv_timeout(timeout) {
                    Ok(Ok(raw)) => {
                        let _ = child.wait();
                        parse_provider_response(&raw)
                    }
                    Ok(Err(e)) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        Err(format!("read stdout: {e}"))
                    }
                    Err(_) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        Err("provider timed out".to_string())
                    }
                }
            }
            ProviderTransport::UnixSocket { socket } => {
                let sock_path = expand_path_str(socket);
                let mut stream = UnixStream::connect(&sock_path)
                    .map_err(|e| format!("connect {}: {e}", sock_path))?;
                let _ = stream.set_write_timeout(Some(timeout));
                let _ = stream.set_read_timeout(Some(timeout));
                stream
                    .write_all(line.as_bytes())
                    .map_err(|e| format!("socket write: {e}"))?;
                stream.flush().map_err(|e| format!("socket flush: {e}"))?;

                let mut reader = BufReader::new(stream);
                let mut resp_line = String::new();
                reader
                    .read_line(&mut resp_line)
                    .map_err(|e| format!("socket read: {e}"))?;
                parse_provider_response(&resp_line)
            }
        }
    }
}

fn parse_provider_response(raw: &str) -> Result<ProviderResponse, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(ProviderResponse::default());
    }
    serde_json::from_str(trimmed).map_err(|e| format!("invalid provider JSON: {e}"))
}

fn expand_path_str(s: &str) -> String {
    let mut out = s.to_string();
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        out = out.replace("$XDG_RUNTIME_DIR", &rt);
    }
    if let Some(home) = dirs::home_dir()
        && let Some(hs) = home.to_str()
    {
        if let Some(rest) = out.strip_prefix("~/") {
            out = format!("{}/{}", hs, rest);
        }
        out = out.replace("$HOME", hs);
    }
    out
}

// =============================================================================
// Manifest Discovery & Async Provider Manager
// =============================================================================

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ActiveProviderScope {
    pub provider_id: String,
    pub provider_name: String,
    pub provider_icon: String,
    pub provider_accent: Option<String>,
    pub keyword: Option<String>,
    pub stripped_query: String,
}

#[derive(Debug, Clone)]
pub struct ProviderQueryResult {
    pub provider_id: String,
    pub provider_name: String,
    pub provider_icon: String,
    pub provider_accent: Option<String>,
    pub priority: f64,
    pub scoped: bool,
    pub response: ProviderResponse,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct CacheKey {
    provider_id: String,
    scoped: bool,
    query: String,
}

struct CachedEntry {
    fetched_at: Instant,
    response: ProviderResponse,
}

pub type WakeupCallback = Arc<dyn Fn() + Send + Sync>;

pub struct ProviderManager {
    disk_manifests: Arc<RwLock<Vec<ProviderManifest>>>,
    dynamic_manifests: Arc<RwLock<HashMap<String, ProviderManifest>>>,
    cache: Arc<Mutex<HashMap<CacheKey, CachedEntry>>>,
    generation: Arc<AtomicU64>,
    wakeup: Arc<RwLock<Option<WakeupCallback>>>,
}

impl ProviderManager {
    pub fn new() -> Self {
        let disk = load_manifests_from_disk();
        Self {
            disk_manifests: Arc::new(RwLock::new(disk)),
            dynamic_manifests: Arc::new(RwLock::new(HashMap::new())),
            cache: Arc::new(Mutex::new(HashMap::new())),
            generation: Arc::new(AtomicU64::new(0)),
            wakeup: Arc::new(RwLock::new(None)),
        }
    }

    pub fn set_wakeup_callback(&self, cb: WakeupCallback) {
        if let Ok(mut guard) = self.wakeup.write() {
            *guard = Some(cb);
        }
    }

    pub fn reload_manifests(&self) {
        let fresh = load_manifests_from_disk();
        if let Ok(mut guard) = self.disk_manifests.write() {
            *guard = fresh;
        }
        self.invalidate_all_cache();
    }

    pub fn register_dynamic(&self, manifest: ProviderManifest) {
        if let Ok(mut guard) = self.dynamic_manifests.write() {
            guard.insert(manifest.id.clone(), manifest);
        }
        self.invalidate_all_cache();
        self.fire_wakeup();
    }

    pub fn unregister_dynamic(&self, id: &str) {
        if let Ok(mut guard) = self.dynamic_manifests.write() {
            guard.remove(id);
        }
        self.invalidate_all_cache();
        self.fire_wakeup();
    }

    pub fn all_manifests(&self) -> Vec<ProviderManifest> {
        let mut by_id: HashMap<String, ProviderManifest> = HashMap::new();
        if let Ok(disk) = self.disk_manifests.read() {
            for m in disk.iter() {
                if m.enabled {
                    by_id.insert(m.id.clone(), m.clone());
                }
            }
        }
        if let Ok(dyn_map) = self.dynamic_manifests.read() {
            for m in dyn_map.values() {
                if m.enabled {
                    by_id.insert(m.id.clone(), m.clone());
                }
            }
        }
        let mut list: Vec<ProviderManifest> = by_id.into_values().collect();
        list.sort_by(|a, b| {
            b.priority
                .partial_cmp(&a.priority)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.name.cmp(&b.name))
        });
        list
    }

    pub fn get_manifest(&self, id: &str) -> Option<ProviderManifest> {
        self.all_manifests().into_iter().find(|m| m.id == id)
    }

    /// Returns `(id, tab_label)` for every enabled provider that declares a Spotlight tab.
    pub fn provider_tabs(&self) -> Vec<(String, String)> {
        self.all_manifests()
            .into_iter()
            .filter_map(|m| {
                let tab = m.tab?;
                if tab.trim().is_empty() {
                    None
                } else {
                    Some((m.id, tab))
                }
            })
            .collect()
    }

    /// Detects if `raw_query` triggers a provider keyword (e.g. `m `, `m daft punk`, `c github`, `play ...`).
    /// Requires whitespace after the keyword so typing normal prefixes (`m`, `c`, `b`, `lyra`, `cirrus`)
    /// never hijacks local app, action, or file search.
    pub fn detect_keyword_scope(&self, raw_query: &str) -> Option<(ProviderManifest, ActiveProviderScope)> {
        let trimmed = raw_query.trim_start();
        if trimmed.is_empty() {
            return None;
        }

        let Some(idx) = trimmed.find(char::is_whitespace) else {
            return None;
        };
        let first_word = &trimmed[..idx];
        let rest = trimmed[idx..].trim_start();
        let first_low = first_word.to_ascii_lowercase();

        for m in self.all_manifests() {
            if m.keywords.iter().any(|k| k.eq_ignore_ascii_case(&first_low)) {
                if rest.is_empty() && !m.supports_empty_query {
                    continue;
                }
                let scope = ActiveProviderScope {
                    provider_id: m.id.clone(),
                    provider_name: m.name.clone(),
                    provider_icon: m.icon.clone(),
                    provider_accent: m.accent.clone(),
                    keyword: Some(first_word.to_string()),
                    stripped_query: rest.to_string(),
                };
                return Some((m, scope));
            }
        }
        None
    }

    #[allow(dead_code)]
    pub fn invalidate_provider_cache(&self, provider_id: &str) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.retain(|k, _| k.provider_id != provider_id);
        }
    }

    pub fn invalidate_all_cache(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.clear();
        }
    }

    fn fire_wakeup(&self) {
        if let Ok(guard) = self.wakeup.read()
            && let Some(cb) = guard.as_ref()
        {
            cb();
        }
    }

    /// Looks up cached results immediately and dispatches non-blocking async queries
    /// for any uncached/stale providers matching `(raw_query, active_provider_tab)`.
    pub fn query_async(
        &self,
        raw_query: &str,
        active_provider_tab: Option<&str>,
        allow_global: bool,
        limit: usize,
    ) -> (Option<ActiveProviderScope>, Vec<ProviderQueryResult>, bool) {
        let targets = self.resolve_targets(raw_query, active_provider_tab, allow_global);
        let active_scope = targets.active_scope;
        let gen_id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;

        let mut immediate = Vec::new();
        let mut pending = Vec::new();

        for target in targets.calls {
            let ttl = if target.query.is_empty() || target.op == "status" {
                Duration::from_secs(3)
            } else {
                Duration::from_secs(20)
            };
            let key = CacheKey {
                provider_id: target.manifest.id.clone(),
                scoped: target.scoped,
                query: target.query.to_ascii_lowercase(),
            };

            let cached = self.cache.lock().ok().and_then(|c| {
                c.get(&key).map(|entry| {
                    let fresh = entry.fetched_at.elapsed() <= ttl;
                    (entry.response.clone(), fresh)
                })
            });

            if let Some((resp, fresh)) = cached {
                immediate.push(ProviderQueryResult {
                    provider_id: target.manifest.id.clone(),
                    provider_name: target.manifest.name.clone(),
                    provider_icon: target.manifest.icon.clone(),
                    provider_accent: target.manifest.accent.clone(),
                    priority: target.manifest.priority,
                    scoped: target.scoped,
                    response: resp,
                });
                if !fresh {
                    pending.push((key, target));
                }
            } else {
                pending.push((key, target));
            }
        }

        let is_loading = !pending.is_empty();
        if is_loading {
            for (key, target) in pending {
                let cache = Arc::clone(&self.cache);
                let generation = Arc::clone(&self.generation);
                let wakeup = Arc::clone(&self.wakeup);
                std::thread::spawn(move || {
                    let debounce = if target.query.is_empty() {
                        0
                    } else {
                        target.manifest.debounce_ms
                    };
                    if debounce > 0 {
                        std::thread::sleep(Duration::from_millis(debounce));
                        if generation.load(Ordering::SeqCst) != gen_id {
                            return;
                        }
                    }

                    let req = ProviderRequest {
                        version: PROTOCOL_VERSION,
                        op: target.op,
                        query: target.query,
                        raw_query: target.raw_query,
                        keyword: target.keyword,
                        scoped: target.scoped,
                        limit,
                        action_id: None,
                        payload: None,
                        modifiers: ProviderModifiers::default(),
                    };
                    let timeout = Duration::from_millis(target.manifest.timeout_ms.clamp(200, 15_000));
                    if let Ok(resp) = target.manifest.transport.call(&req, timeout) {
                        if let Ok(mut c) = cache.lock() {
                            if c.len() > 256 {
                                c.clear();
                            }
                            c.insert(
                                key,
                                CachedEntry {
                                    fetched_at: Instant::now(),
                                    response: resp,
                                },
                            );
                        }
                        if generation.load(Ordering::SeqCst) == gen_id
                            && let Ok(guard) = wakeup.read()
                            && let Some(cb) = guard.as_ref()
                        {
                            cb();
                        }
                    }
                });
            }
        }

        (active_scope, immediate, is_loading)
    }

    /// Synchronous query path (used by `--screenshot` so offscreen captures include live provider items).
    pub fn query_blocking(
        &self,
        raw_query: &str,
        active_provider_tab: Option<&str>,
        allow_global: bool,
        limit: usize,
    ) -> (Option<ActiveProviderScope>, Vec<ProviderQueryResult>) {
        let targets = self.resolve_targets(raw_query, active_provider_tab, allow_global);
        let mut results = Vec::new();
        for target in targets.calls {
            let req = ProviderRequest {
                version: PROTOCOL_VERSION,
                op: target.op,
                query: target.query,
                raw_query: target.raw_query,
                keyword: target.keyword,
                scoped: target.scoped,
                limit,
                action_id: None,
                payload: None,
                modifiers: ProviderModifiers::default(),
            };
            let timeout = Duration::from_millis(target.manifest.timeout_ms.clamp(200, 15_000));
            if let Ok(resp) = target.manifest.transport.call(&req, timeout) {
                results.push(ProviderQueryResult {
                    provider_id: target.manifest.id,
                    provider_name: target.manifest.name,
                    provider_icon: target.manifest.icon,
                    provider_accent: target.manifest.accent,
                    priority: target.manifest.priority,
                    scoped: target.scoped,
                    response: resp,
                });
            }
        }
        (targets.active_scope, results)
    }

    /// Executes a provider action asynchronously (non-blocking UI!) and notifies Spotlight
    /// with any returned toast or live-refresh request.
    pub fn execute_async<F>(
        &self,
        provider_id: String,
        action_id: String,
        payload: Option<Value>,
        modifiers: ProviderModifiers,
        refresh_after: bool,
        on_done: F,
    ) where
        F: FnOnce(Option<String>, bool) + Send + 'static,
    {
        let Some(manifest) = self.get_manifest(&provider_id) else {
            on_done(None, false);
            return;
        };
        let cache = Arc::clone(&self.cache);
        let wakeup = Arc::clone(&self.wakeup);
        std::thread::spawn(move || {
            let req = ProviderRequest {
                version: PROTOCOL_VERSION,
                op: "execute".to_string(),
                query: String::new(),
                raw_query: String::new(),
                keyword: None,
                scoped: true,
                limit: 1,
                action_id: Some(action_id),
                payload,
                modifiers,
            };
            let timeout = Duration::from_millis(manifest.timeout_ms.max(5000));
            let resp = manifest.transport.call(&req, timeout).ok();
            let toast = resp.as_ref().and_then(|r| r.toast.clone());
            let should_refresh = refresh_after || resp.as_ref().is_some_and(|r| r.refresh);
            if should_refresh && let Ok(mut c) = cache.lock() {
                c.retain(|k, _| k.provider_id != provider_id);
            }
            on_done(toast, should_refresh);
            if should_refresh
                && let Ok(guard) = wakeup.read()
                && let Some(cb) = guard.as_ref()
            {
                cb();
            }
        });
    }

    fn resolve_targets(
        &self,
        raw_query: &str,
        active_provider_tab: Option<&str>,
        allow_global: bool,
    ) -> ResolvedTargets {
        // 1. Explicit provider tab selected (e.g. "Music")
        if let Some(pid) = active_provider_tab
            && let Some(m) = self.get_manifest(pid)
        {
            // Strip matching keyword if user also typed e.g. `m daft punk` inside Music tab
            let (kw, stripped) = if let Some((km, sc)) = self.detect_keyword_scope(raw_query)
                && km.id == m.id
            {
                (sc.keyword, sc.stripped_query)
            } else {
                (None, raw_query.trim().to_string())
            };
            let scope = ActiveProviderScope {
                provider_id: m.id.clone(),
                provider_name: m.name.clone(),
                provider_icon: m.icon.clone(),
                provider_accent: m.accent.clone(),
                keyword: kw.clone(),
                stripped_query: stripped.clone(),
            };
            return ResolvedTargets {
                active_scope: Some(scope),
                calls: vec![ProviderCallTarget {
                    manifest: m,
                    op: "query".to_string(),
                    query: stripped,
                    raw_query: raw_query.to_string(),
                    keyword: kw,
                    scoped: true,
                }],
            };
        }

        // 2. Keyword prefix trigger in `All` tab (e.g. `m daft punk`, `music`, `play ...`)
        if allow_global && let Some((m, scope)) = self.detect_keyword_scope(raw_query) {
            return ResolvedTargets {
                active_scope: Some(scope.clone()),
                calls: vec![ProviderCallTarget {
                    manifest: m,
                    op: "query".to_string(),
                    query: scope.stripped_query,
                    raw_query: raw_query.to_string(),
                    keyword: scope.keyword,
                    scoped: true,
                }],
            };
        }

        // 3. Unscoped global search across providers with `global_search = true`
        if !allow_global {
            return ResolvedTargets::default();
        }

        let trimmed = raw_query.trim();
        let mut calls = Vec::new();
        for m in self.all_manifests() {
            if trimmed.is_empty() {
                if m.supports_status {
                    calls.push(ProviderCallTarget {
                        manifest: m,
                        op: "status".to_string(),
                        query: String::new(),
                        raw_query: raw_query.to_string(),
                        keyword: None,
                        scoped: false,
                    });
                }
                continue;
            }
            if !m.global_search {
                continue;
            }
            if trimmed.len() < m.min_query_len {
                continue;
            }
            calls.push(ProviderCallTarget {
                manifest: m,
                op: "query".to_string(),
                query: trimmed.to_string(),
                raw_query: raw_query.to_string(),
                keyword: None,
                scoped: false,
            });
        }
        ResolvedTargets {
            active_scope: None,
            calls,
        }
    }
}

#[derive(Default)]
struct ResolvedTargets {
    active_scope: Option<ActiveProviderScope>,
    calls: Vec<ProviderCallTarget>,
}

struct ProviderCallTarget {
    manifest: ProviderManifest,
    op: String,
    query: String,
    raw_query: String,
    keyword: Option<String>,
    scoped: bool,
}

fn load_manifests_from_disk() -> Vec<ProviderManifest> {
    let mut dirs_to_scan = vec![PathBuf::from("/usr/share/spotlight/providers")];
    dirs_to_scan.push(config::providers_dir());

    let mut by_id: HashMap<String, ProviderManifest> = HashMap::new();
    for dir in dirs_to_scan {
        scan_manifest_dir(&dir, &mut by_id);
    }
    by_id.into_values().collect()
}

fn scan_manifest_dir(dir: &Path, out: &mut HashMap<String, ProviderManifest>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("toml"))
        .collect();
    paths.sort();

    for path in paths {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        match toml::from_str::<ProviderManifest>(&text) {
            Ok(m) if m.version == PROTOCOL_VERSION && !m.id.trim().is_empty() => {
                out.insert(m.id.clone(), m);
            }
            Ok(m) => {
                eprintln!(
                    "spotlight: ignoring provider {:?} (unsupported version {} or empty id)",
                    path, m.version
                );
            }
            Err(e) => {
                eprintln!("spotlight: failed to parse provider {:?}: {}", path, e);
            }
        }
    }
}
