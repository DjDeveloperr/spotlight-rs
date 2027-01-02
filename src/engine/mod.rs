mod app_search;
pub mod apps;
pub mod calc;
pub mod convert;
pub mod files;
pub mod hyprland;
pub mod omarchy;
pub mod providers;
pub mod rank;
pub mod timezone;
pub mod web;
pub mod windows;
#[cfg(test)]
mod window_tests;

use crate::config::{self, Config};
use apps::DesktopApp;
use convert::CurrencyStore;
use files::{FileKind, IndexedFile};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher};
use omarchy::OmarchyCommand;
use providers::{
    ActiveProviderScope, ProviderAction, ProviderHero, ProviderIcon, ProviderManager,
    ProviderModifiers, ProviderQueryResult,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Category {
    All,
    Apps,
    Actions,
    Files,
    Provider { id: String, label: String },
}

impl Category {
    pub fn label(&self) -> &str {
        match self {
            Category::All => "All",
            Category::Apps => "Apps",
            Category::Actions => "Actions",
            Category::Files => "Files",
            Category::Provider { label, .. } => label.as_str(),
        }
    }

    pub fn provider_id(&self) -> Option<&str> {
        match self {
            Category::Provider { id, .. } => Some(id.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum HeroKind {
    Calc {
        expression: String,
        answer: String,
        subtitle: String,
        copy_raw: String,
    },
    Convert {
        from: String,
        to: String,
        subtitle: String,
        copy_raw: String,
    },
    Time {
        left_label: String,
        headline: String,
        subtitle: String,
        copy_raw: String,
    },
    Rich {
        provider_id: String,
        title: String,
        subtitle: String,
        badge: String,
        meta: String,
        progress: Option<f32>,
        icon: IconHint,
        accent: Option<[f32; 4]>,
        action: Option<ProviderAction>,
        secondary_action: Option<ProviderAction>,
        copy_raw: String,
    },
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum ItemAction {
    App {
        app: Box<DesktopApp>,
        running: bool,
    },
    Window {
        address: String,
        pid: i64,
        app: Option<Box<DesktopApp>>,
    },
    Command {
        id: String,
        exec: String,
    },
    File(PathBuf),
    Url(String),
    Copy {
        text: String,
        label: String,
    },
    Provider {
        provider_id: String,
        action: ProviderAction,
        secondary: Option<ProviderAction>,
    },
    SetQuery(String),
}

#[derive(Debug, Clone)]
pub enum IconHint {
    DesktopIcon(String),
    Glyph(String),
    ImageThumb(PathBuf),
    ImageUrl(String),
}

#[derive(Debug, Clone)]
pub struct SearchItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub hint: String,
    pub category_tag: String,
    pub icon: IconHint,
    pub action: ItemAction,
    pub preview_path: Option<PathBuf>,
    pub preview_url: Option<String>,
    pub preview_subtitle: Option<String>,
    pub file_size: Option<u64>,
    pub file_kind: Option<FileKind>,
    pub score: f64,
}

#[derive(Debug, Clone, Default)]
pub struct SearchResponse {
    pub hero: Option<HeroKind>,
    pub items: Vec<SearchItem>,
    pub elapsed_ms: f32,
    pub active_scope: Option<ActiveProviderScope>,
    pub providers_loading: bool,
}

#[derive(Debug, Clone)]
pub enum ExecuteOutcome {
    Close,
    KeepOpen { toast: Option<String>, refresh: bool },
    SetQuery(String),
}

pub type ActionDoneCallback = Arc<dyn Fn(Option<String>, bool) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FrecencyEntry {
    count: u32,
    last_used: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FrecencyStore {
    global: HashMap<String, FrecencyEntry>,
    #[serde(default)]
    queries: HashMap<String, HashMap<String, FrecencyEntry>>,
}

impl FrecencyStore {
    fn global_boost(&self, id: &str, now: u64) -> f64 {
        let Some(e) = self.global.get(id) else {
            return 0.0;
        };
        let age_days = (now.saturating_sub(e.last_used) as f64) / 86400.0;
        ((e.count as f64).ln_1p() * 85.0 / (1.0 + age_days / 14.0)).min(180.0)
    }

    fn query_affinity_boost(&self, query: &str, id: &str, now: u64) -> f64 {
        let q_key = rank::fold_text(query.trim());
        if q_key.is_empty() {
            return 0.0;
        }
        let exact = self
            .queries
            .get(&q_key)
            .and_then(|m| m.get(id))
            .map(|e| {
                let age_days = (now.saturating_sub(e.last_used) as f64) / 86400.0;
                ((e.count as f64).ln_1p() * 195.0 / (1.0 + age_days / 21.0)).min(280.0)
            })
            .unwrap_or(0.0);

        let mut prefix_best = 0.0f64;
        for (stored_q, bucket) in &self.queries {
            if stored_q.len() > q_key.len()
                && stored_q.starts_with(&q_key)
                && let Some(e) = bucket.get(id)
            {
                let age_days = (now.saturating_sub(e.last_used) as f64) / 86400.0;
                let s = ((e.count as f64).ln_1p() * 95.0 / (1.0 + age_days / 21.0)).min(130.0);
                prefix_best = prefix_best.max(s);
            }
        }
        exact.max(prefix_best)
    }

    fn record(&mut self, id: &str, query: &str, now: u64) {
        let e = self.global.entry(id.to_string()).or_insert(FrecencyEntry {
            count: 0,
            last_used: 0,
        });
        e.count = e.count.saturating_add(1);
        e.last_used = now;

        let q_key = rank::fold_text(query.trim());
        let q_len = q_key.chars().count();
        if (1..=32).contains(&q_len) {
            let bucket = self.queries.entry(q_key).or_default();
            let qe = bucket.entry(id.to_string()).or_insert(FrecencyEntry {
                count: 0,
                last_used: 0,
            });
            qe.count = qe.count.saturating_add(1);
            qe.last_used = now;

            // Keep query affinity table bounded
            if self.queries.len() > 256
                && let Some(oldest_key) = self
                    .queries
                    .iter()
                    .min_by_key(|(_, b)| b.values().map(|v| v.last_used).max().unwrap_or(0))
                    .map(|(k, _)| k.clone())
            {
                self.queries.remove(&oldest_key);
            }
        }
    }
}

pub struct SearchEngine {
    cfg: Config,
    pub windows: windows::Snapshot,
    apps: Arc<RwLock<Vec<DesktopApp>>>,
    apps_fingerprint: Arc<AtomicU64>,
    commands: Arc<RwLock<Vec<OmarchyCommand>>>,
    files: Arc<RwLock<Vec<IndexedFile>>>,
    last_file_scan: Arc<Mutex<Instant>>,
    file_scan_running: Arc<AtomicBool>,
    frecency: Arc<RwLock<FrecencyStore>>,
    currencies: CurrencyStore,
    matcher: Matcher,
    pub providers: Arc<ProviderManager>,
    action_done_cb: Arc<RwLock<Option<ActionDoneCallback>>>,
    apps_changed_cb: Arc<RwLock<Option<Arc<dyn Fn() + Send + Sync>>>>,
}

impl SearchEngine {
    pub fn new(cfg: Config) -> Self {
        let apps = Arc::new(RwLock::new(apps::scan_apps()));
        let apps_fingerprint = Arc::new(AtomicU64::new(apps::app_dirs_fingerprint()));
        let commands = Arc::new(RwLock::new(omarchy::load_commands()));
        let files = Arc::new(RwLock::new(Vec::new()));
        let last_file_scan = Arc::new(Mutex::new(Instant::now()));
        let file_scan_running = Arc::new(AtomicBool::new(true));
        let frecency = Arc::new(RwLock::new(load_frecency()));
        let currencies = CurrencyStore::new();
        let providers = Arc::new(ProviderManager::new());
        let apps_changed_cb: Arc<RwLock<Option<Arc<dyn Fn() + Send + Sync>>>> =
            Arc::new(RwLock::new(None));

        // Index files in the background so startup is instant (<15 ms)
        {
            let files_bg = Arc::clone(&files);
            let cfg_bg = cfg.clone();
            let last_bg = Arc::clone(&last_file_scan);
            let running_bg = Arc::clone(&file_scan_running);
            std::thread::spawn(move || {
                let scanned = files::scan_files(&cfg_bg);
                if let Ok(mut guard) = files_bg.write() {
                    *guard = scanned;
                }
                if let Ok(mut ts) = last_bg.lock() {
                    *ts = Instant::now();
                }
                running_bg.store(false, Ordering::Release);
            });
        }

        // Live inotify watcher: automatically picks up newly installed/removed/edited
        // .desktop apps and Spotlight provider manifests without restarting the daemon!
        {
            let apps_w = Arc::clone(&apps);
            let fp_w = Arc::clone(&apps_fingerprint);
            let cb_w = Arc::clone(&apps_changed_cb);
            let prov_w = Arc::clone(&providers);
            let cb_prov = Arc::clone(&apps_changed_cb);
            apps::spawn_fs_watcher(
                Some(config::providers_dir()),
                move || {
                    let scanned = apps::scan_apps();
                    if let Ok(mut guard) = apps_w.write() {
                        *guard = scanned;
                    }
                    fp_w.store(apps::app_dirs_fingerprint(), Ordering::Release);
                    if let Ok(guard) = cb_w.read()
                        && let Some(cb) = guard.as_ref()
                    {
                        cb();
                    }
                },
                move || {
                    prov_w.reload_manifests();
                    if let Ok(guard) = cb_prov.read()
                        && let Some(cb) = guard.as_ref()
                    {
                        cb();
                    }
                },
            );
        }

        Self {
            cfg,
            windows: windows::Snapshot::default(),
            apps,
            apps_fingerprint,
            commands,
            files,
            last_file_scan,
            file_scan_running,
            frecency,
            currencies,
            matcher: Matcher::new(MatcherConfig::DEFAULT),
            providers,
            action_done_cb: Arc::new(RwLock::new(None)),
            apps_changed_cb,
        }
    }

    pub fn set_action_done_callback(&self, cb: ActionDoneCallback) {
        if let Ok(mut guard) = self.action_done_cb.write() {
            *guard = Some(cb);
        }
    }

    pub fn set_apps_changed_callback(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.apps_changed_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Force an immediate rescan of `.desktop` applications.
    pub fn reload_apps(&self) {
        let scanned = apps::scan_apps();
        if let Ok(mut guard) = self.apps.write() {
            *guard = scanned;
        }
        self.apps_fingerprint
            .store(apps::app_dirs_fingerprint(), Ordering::Release);
    }

    /// Fast (<0.05 ms) freshness check invoked when Spotlight opens:
    /// 1. Rescans apps immediately if any application directory mtime changed (or a new dir appeared).
    /// 2. Triggers a non-blocking background file-index refresh if >5 minutes stale.
    /// Returns `true` if apps were reloaded (caller should invalidate desktop icon caches).
    pub fn refresh_if_stale(&self) -> bool {
        let mut apps_reloaded = false;
        let fp = apps::app_dirs_fingerprint();
        if fp != self.apps_fingerprint.load(Ordering::Acquire) {
            self.reload_apps();
            apps_reloaded = true;
        }

        let files_stale = self
            .last_file_scan
            .lock()
            .is_ok_and(|ts| ts.elapsed() >= Duration::from_secs(300));
        if files_stale
            && self
                .file_scan_running
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let files_bg = Arc::clone(&self.files);
            let cfg_bg = self.cfg.clone();
            let last_bg = Arc::clone(&self.last_file_scan);
            let running_bg = Arc::clone(&self.file_scan_running);
            std::thread::spawn(move || {
                let scanned = files::scan_files(&cfg_bg);
                if let Ok(mut guard) = files_bg.write() {
                    *guard = scanned;
                }
                if let Ok(mut ts) = last_bg.lock() {
                    *ts = Instant::now();
                }
                running_bg.store(false, Ordering::Release);
            });
        }

        apps_reloaded
    }

    pub fn categories(&self) -> Vec<Category> {
        let mut cats = vec![
            Category::All,
            Category::Apps,
            Category::Actions,
            Category::Files,
        ];
        for (id, label) in self.providers.provider_tabs() {
            cats.push(Category::Provider { id, label });
        }
        cats
    }

    pub fn search(&mut self, query: &str, category: &Category, limit: usize) -> SearchResponse {
        self.search_inner(query, category, limit, false)
    }

    pub fn search_blocking(
        &mut self,
        query: &str,
        category: &Category,
        limit: usize,
    ) -> SearchResponse {
        self.search_inner(query, category, limit, true)
    }

    fn search_inner(
        &mut self,
        query: &str,
        category: &Category,
        limit: usize,
        blocking: bool,
    ) -> SearchResponse {
        let t0 = std::time::Instant::now();
        let q = query.trim();

        // 0. Query extensible providers (scoped tab, keyword trigger, global search, or live status)
        // Bare app names (e.g. "cirrus" or "lyra") win over provider keywords.
        // A trailing space still requests the provider dashboard.
        let exact_app = matches!(category, Category::All)
            && self.apps.read().is_ok_and(|apps| app_search::bare_app(query, &apps));
        let allow_global = matches!(category, Category::All) && !exact_app;
        let (active_scope, provider_results, providers_loading) = if blocking {
            let (scope, res) =
                self.providers
                    .query_blocking(query, category.provider_id(), allow_global, limit);
            (scope, res, false)
        } else {
            self.providers
                .query_async(query, category.provider_id(), allow_global, limit)
        };

        let scoped_to_provider = active_scope.is_some();

        // 1. Instant built-in hero answers (calc, currency/unit conversion, timezone/world clock)
        let mut hero = None;
        if !q.is_empty() && matches!(category, Category::All) && !scoped_to_provider && !exact_app {
            if let Some(conv) = convert::evaluate(q, &self.currencies) {
                hero = Some(HeroKind::Convert {
                    from: conv.from_display,
                    to: conv.to_display,
                    subtitle: conv.subtitle,
                    copy_raw: conv.copy_raw,
                });
            } else if let Some(tm) = timezone::evaluate(q) {
                hero = Some(HeroKind::Time {
                    left_label: tm.left_label,
                    headline: tm.headline,
                    subtitle: tm.subtitle,
                    copy_raw: tm.copy_raw,
                });
            } else if let Some(c) = calc::evaluate(q) {
                hero = Some(HeroKind::Calc {
                    expression: c.expression,
                    answer: c.display,
                    subtitle: c.subtitle,
                    copy_raw: c.raw,
                });
            }
        }

        let now = now_unix();
        let frec = self.frecency.read().ok();
        let frec_boost = |id: &str| -> f64 {
            frec.as_ref()
                .map_or(0.0, |store| store.global_boost(id, now))
        };
        let query_boost = |id: &str| -> f64 {
            frec.as_ref()
                .map_or(0.0, |store| store.query_affinity_boost(q, id, now))
        };

        // 1b. Promote any provider hero first so hero_min_score knows whether a hero card is active.
        for pr in &provider_results {
            if hero.is_none()
                && let Some(ph) = &pr.response.hero
            {
                hero = Some(provider_hero_to_hero_kind(pr, ph));
            }
        }

        let pat = if q.is_empty() {
            None
        } else {
            Some(Pattern::parse(q, CaseMatching::Ignore, Normalization::Smart))
        };
        let q_fold = rank::fold_text(q);
        let hero_min_score = if hero.is_some() && !q.is_empty() {
            520.0
        } else {
            0.0
        };

        let mut items = Vec::new();

        // If scoped to a provider (tab or keyword trigger), don't pollute with unrelated local items
        if !scoped_to_provider {
            // 2. Web shortcut / URL
            if !q.is_empty()
                && matches!(category, Category::All)
                && let Some(w) = web::evaluate(q)
            {
                items.push(SearchItem {
                    id: format!("web:{}", w.url),
                    title: w.title,
                    subtitle: w.subtitle,
                    hint: "Open".into(),
                    category_tag: "Web".into(),
                    icon: IconHint::Glyph("web".into()),
                    action: ItemAction::Url(w.url),
                    preview_path: None,
                    preview_url: None,
                    preview_subtitle: None,
                    file_size: None,
                    file_kind: None,
                    score: 1480.0,
                });
            }

            // 3. Applications & open windows
            if matches!(category, Category::All | Category::Apps)
                && let Ok(apps) = self.apps.read()
            {
                let snapshot = self.windows.read().ok();
                let clients = snapshot.as_deref().map_or(&[][..], Vec::as_slice);
                items.extend(app_search::search(
                    &apps,
                    clients,
                    q,
                    pat.as_ref(),
                    &mut self.matcher,
                    |id| {
                        let fb = frec_boost(id);
                        if !q.is_empty() {
                            fb + query_boost(id)
                        } else if matches!(category, Category::All) && fb == 0.0 {
                            10.0
                        } else {
                            200.0 + fb
                        }
                    },
                    hero_min_score,
                ));
            }

            // 4. Omarchy Actions
            if matches!(category, Category::All | Category::Actions)
                && let Ok(cmds) = self.commands.read()
            {
                let wants_destructive = q_fold.contains("remove")
                    || q_fold.contains("uninstall")
                    || q_fold.contains("delete");
                for cmd in cmds.iter() {
                    let score = if !q.is_empty() {
                        let s_title =
                            rank::score_primary(q, &cmd.title, pat.as_ref(), &mut self.matcher);
                        let s_meta = if s_title < 760.0 {
                            let combined =
                                format!("{} {} {}", cmd.title, cmd.breadcrumb, cmd.keywords);
                            rank::score_metadata(q, &combined) * 0.85
                        } else {
                            0.0
                        };
                        let base = s_title.max(s_meta);
                        if base <= hero_min_score {
                            continue;
                        }
                        let destructive_penalty =
                            if cmd.breadcrumb.starts_with("Remove") && !wants_destructive {
                                -120.0
                            } else {
                                0.0
                            };
                        let domain_weight = if s_title >= s_meta { 120.0 } else { 40.0 };
                        base + domain_weight
                            + destructive_penalty
                            + frec_boost(&cmd.id)
                            + query_boost(&cmd.id)
                    } else {
                        if matches!(category, Category::All) {
                            continue;
                        }
                        100.0 + frec_boost(&cmd.id)
                    };

                    items.push(SearchItem {
                        id: cmd.id.clone(),
                        title: cmd.title.clone(),
                        subtitle: cmd.breadcrumb.clone(),
                        hint: "Action".into(),
                        category_tag: "Actions".into(),
                        icon: IconHint::Glyph("action".into()),
                        action: ItemAction::Command {
                            id: cmd.id.clone(),
                            exec: cmd.exec.clone(),
                        },
                        preview_path: None,
                        preview_url: None,
                        preview_subtitle: None,
                        file_size: None,
                        file_kind: None,
                        score,
                    });
                }
            }

            // 5. Files
            if matches!(category, Category::All | Category::Files)
                && let Ok(files) = self.files.read()
            {
                for f in files.iter() {
                    let file_id = format!("file:{}", f.path.display());
                    let score = if !q.is_empty() {
                        let s_name =
                            rank::score_primary(q, &f.name, pat.as_ref(), &mut self.matcher);
                        let s_stem = f
                            .path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .filter(|stem| *stem != f.name)
                            .map(|stem| {
                                rank::score_primary(q, stem, pat.as_ref(), &mut self.matcher) * 0.97
                            })
                            .unwrap_or(0.0);
                        let best_name = s_name.max(s_stem);
                        let s_dir = if best_name == 0.0 {
                            rank::score_metadata(q, &f.short_dir) * 0.72
                        } else {
                            0.0
                        };
                        let base = best_name.max(s_dir);
                        if base <= hero_min_score {
                            continue;
                        }
                        let age_days = (now.saturating_sub(f.mtime) as f64) / 86400.0;
                        let recency_bonus = 55.0 / (1.0 + age_days / 7.0);
                        let domain_weight = if best_name > 0.0 { 60.0 } else { 10.0 };
                        base + domain_weight
                            + recency_bonus
                            + frec_boost(&file_id)
                            + query_boost(&file_id)
                    } else {
                        if matches!(category, Category::All) {
                            continue;
                        }
                        (f.mtime as f64) / 1e9
                    };

                    let icon = match f.kind {
                        FileKind::Image => IconHint::ImageThumb(f.path.clone()),
                        FileKind::Doc => IconHint::Glyph("doc".into()),
                        FileKind::Video => IconHint::Glyph("video".into()),
                        FileKind::Audio | FileKind::Other => IconHint::Glyph("file".into()),
                    };
                    items.push(SearchItem {
                        id: file_id,
                        title: f.name.clone(),
                        subtitle: format!("{} · {}", f.short_dir, files::human_size(f.size)),
                        hint: match f.kind {
                            FileKind::Image => "Image".into(),
                            FileKind::Doc => "Doc".into(),
                            FileKind::Video => "Video".into(),
                            FileKind::Audio => "Audio".into(),
                            FileKind::Other => "File".into(),
                        },
                        category_tag: "Files".into(),
                        icon,
                        action: ItemAction::File(f.path.clone()),
                        preview_path: Some(f.path.clone()),
                        preview_url: None,
                        preview_subtitle: None,
                        file_size: Some(f.size),
                        file_kind: Some(f.kind),
                        score,
                    });
                }
            }
        }

        // 6. Blend external provider items with calibration, SERP suppression, host deduplication,
        //    and per-provider diversity caps in unscoped `All` mode.
        let has_strong_local = !scoped_to_provider && items.iter().any(|i| i.score >= 1050.0);
        let has_any_local = !scoped_to_provider && !items.is_empty();

        for pr in &provider_results {
            let mut candidates: Vec<(SearchItem, bool, Option<String>)> = Vec::new();
            for pi in &pr.response.items {
                let full_id = format!("provider:{}:{}", pr.provider_id, pi.id);
                let icon = convert_provider_icon(pi.icon.as_ref(), &pr.provider_icon);
                let cat_tag = if pi.category.is_empty() {
                    pr.provider_name.clone()
                } else {
                    pi.category.clone()
                };
                let hint = if pi.hint.is_empty() {
                    pr.provider_name.clone()
                } else {
                    pi.hint.clone()
                };
                let (preview_path, preview_url) = match pi.preview_image.as_deref() {
                    Some(img) if img.starts_with("http://") || img.starts_with("https://") => {
                        (None, Some(img.to_string()))
                    }
                    Some(img) if img.starts_with("file://") => {
                        (Some(PathBuf::from(img.trim_start_matches("file://"))), None)
                    }
                    Some(img) if !img.is_empty() => (Some(PathBuf::from(img)), None),
                    _ => (None, None),
                };

                let is_history = hint.eq_ignore_ascii_case("history")
                    || cat_tag.eq_ignore_ascii_case("history");
                let is_serp = is_history && rank::is_serp_history(&pi.title, &pi.subtitle);

                let score = if pr.scoped || q.is_empty() {
                    let base = if pr.scoped {
                        pi.score
                    } else {
                        pi.score + pr.priority * 0.65
                    };
                    base + frec_boost(&full_id) * 0.35 + query_boost(&full_id) * 0.5
                } else {
                    // Never clutter global results with Google/Bing/DDG search-engine history pages
                    // whenever any real local or non-SERP result exists.
                    if is_serp && (has_strong_local || has_any_local) {
                        continue;
                    }
                    let calibrated = rank::calibrate_global_provider_score(
                        q,
                        &pr.provider_id,
                        &pi.title,
                        &pi.subtitle,
                        &hint,
                        &cat_tag,
                        pi.score,
                        pr.priority,
                        pat.as_ref(),
                        &mut self.matcher,
                    );
                    if calibrated <= hero_min_score.max(1.0) {
                        continue;
                    }
                    calibrated + frec_boost(&full_id) * 0.30 + query_boost(&full_id) * 0.60
                };

                let host_key = if !pr.scoped && is_history {
                    rank::extract_host_key(&pi.subtitle)
                } else {
                    None
                };

                candidates.push((
                    SearchItem {
                        id: full_id,
                        title: pi.title.clone(),
                        subtitle: pi.subtitle.clone(),
                        hint,
                        category_tag: cat_tag,
                        icon,
                        action: ItemAction::Provider {
                            provider_id: pr.provider_id.clone(),
                            action: pi.action.clone(),
                            secondary: pi.secondary_action.clone(),
                        },
                        preview_path,
                        preview_url,
                        preview_subtitle: pi.preview_subtitle.clone(),
                        file_size: None,
                        file_kind: None,
                        score,
                    },
                    is_serp,
                    host_key,
                ));
            }

            if pr.scoped || q.is_empty() {
                items.extend(candidates.into_iter().map(|(item, _, _)| item));
            } else {
                // Drop SERPs if this provider itself produced non-SERP items
                let has_non_serp = candidates.iter().any(|(_, serp, _)| !*serp);
                if has_non_serp {
                    candidates.retain(|(_, serp, _)| !*serp);
                }

                candidates.sort_by(|a, b| {
                    b.0.score
                        .partial_cmp(&a.0.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.0.title.cmp(&b.0.title))
                });

                let max_per_provider = if has_strong_local { 2 } else { 5 };
                let mut seen_hosts: HashSet<String> = HashSet::new();
                let mut kept = 0usize;
                for (item, _, host_key) in candidates {
                    if let Some(host) = host_key
                        && !seen_hosts.insert(host)
                    {
                        continue;
                    }
                    items.push(item);
                    kept += 1;
                    if kept >= max_per_provider {
                        break;
                    }
                }
            }
        }

        drop(frec);

        items.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.title.cmp(&b.title))
        });
        items.truncate(limit);

        // If user typed something and nothing matched (no hero, no items, not scoped, not loading), offer Google search
        if !q.is_empty()
            && !scoped_to_provider
            && !providers_loading
            && hero.is_none()
            && items.is_empty()
        {
            let url = format!("https://www.google.com/search?q={}", q.replace(' ', "+"));
            items.push(SearchItem {
                id: format!("web:search:{}", q),
                title: format!("Search Google for “{}”", q),
                subtitle: "Web Search · Enter to open in browser".into(),
                hint: "Web".into(),
                category_tag: "Web".into(),
                icon: IconHint::Glyph("web".into()),
                action: ItemAction::Url(url),
                preview_path: None,
                preview_url: None,
                preview_subtitle: None,
                file_size: None,
                file_kind: None,
                score: 1.0,
            });
        }

        SearchResponse {
            hero,
            items,
            elapsed_ms: t0.elapsed().as_secs_f32() * 1000.0,
            active_scope,
            providers_loading,
        }
    }

    pub fn execute_item(&self, item: &SearchItem, query: &str, secondary: bool) -> ExecuteOutcome {
        // Window addresses are ephemeral. Only persist usage against a stable app ID.
        match &item.action {
            ItemAction::Window { app: Some(app), .. } => self.record_use(&app.id, query),
            ItemAction::Window { app: None, .. } => {}
            _ => self.record_use(&item.id, query),
        }
        match &item.action {
            ItemAction::App { .. } | ItemAction::Window { .. } => {
                let needs_window =
                    !secondary || matches!(item.action, ItemAction::Window { app: None, .. });
                let live = needs_window.then(windows::discover).flatten();
                let apps = self.apps.read().unwrap_or_else(|e| e.into_inner());
                let selected = windows::select(&item.action, secondary, &apps, live.as_deref());
                drop(apps);
                match selected {
                    windows::Activation::Launch(app, new_window) => {
                        apps::launch_desktop_app(app, new_window)
                    }
                    windows::Activation::Focus(client) if client.focus() => {}
                    _ => {
                        return ExecuteOutcome::KeepOpen {
                            toast: Some("Window unavailable".into()),
                            refresh: true,
                        };
                    }
                }
                ExecuteOutcome::Close
            }
            ItemAction::Command { exec, .. } => {
                apps::launch_shell_command(exec);
                ExecuteOutcome::Close
            }
            ItemAction::File(path) => {
                if secondary {
                    apps::reveal_in_files(path);
                } else if let Some(s) = path.to_str() {
                    apps::open_path_or_url(s);
                }
                ExecuteOutcome::Close
            }
            ItemAction::Url(url) => {
                apps::open_path_or_url(url);
                ExecuteOutcome::Close
            }
            ItemAction::Copy { text, label } => {
                apps::copy_to_clipboard(text);
                ExecuteOutcome::KeepOpen {
                    toast: Some(format!("Copied {}", label)),
                    refresh: false,
                }
            }
            ItemAction::SetQuery(q) => ExecuteOutcome::SetQuery(q.clone()),
            ItemAction::Provider {
                provider_id,
                action,
                secondary: sec_action,
            } => {
                let chosen = if secondary {
                    sec_action.as_ref().unwrap_or(action)
                } else {
                    action
                };
                self.execute_provider_action(provider_id, chosen, secondary)
            }
        }
    }

    pub fn execute_hero(&self, hero: &HeroKind, secondary: bool) -> ExecuteOutcome {
        match hero {
            HeroKind::Rich {
                provider_id,
                action,
                secondary_action,
                copy_raw,
                title,
                ..
            } => {
                let chosen = if secondary {
                    secondary_action.as_ref().or(action.as_ref())
                } else {
                    action.as_ref()
                };
                if let Some(act) = chosen {
                    self.execute_provider_action(provider_id, act, secondary)
                } else {
                    apps::copy_to_clipboard(copy_raw);
                    ExecuteOutcome::KeepOpen {
                        toast: Some(format!("Copied {}", title)),
                        refresh: false,
                    }
                }
            }
            _ => {
                let msg = self.copy_hero(hero);
                ExecuteOutcome::KeepOpen {
                    toast: Some(msg),
                    refresh: false,
                }
            }
        }
    }

    fn execute_provider_action(
        &self,
        provider_id: &str,
        action: &ProviderAction,
        secondary: bool,
    ) -> ExecuteOutcome {
        match action.kind.as_str() {
            "query" => {
                let q = action.value.clone().unwrap_or_default();
                ExecuteOutcome::SetQuery(q)
            }
            "exec" => {
                if let Some(cmd) = action.value.as_deref() {
                    apps::launch_shell_command(cmd);
                }
                if action.keep_open {
                    ExecuteOutcome::KeepOpen {
                        toast: action.toast.clone(),
                        refresh: action.refresh,
                    }
                } else {
                    ExecuteOutcome::Close
                }
            }
            "url" => {
                if let Some(url) = action.value.as_deref() {
                    apps::open_path_or_url(url);
                }
                if action.keep_open {
                    ExecuteOutcome::KeepOpen {
                        toast: action.toast.clone(),
                        refresh: action.refresh,
                    }
                } else {
                    ExecuteOutcome::Close
                }
            }
            "file" => {
                if let Some(path) = action.value.as_deref() {
                    if secondary {
                        apps::reveal_in_files(std::path::Path::new(path));
                    } else {
                        apps::open_path_or_url(path);
                    }
                }
                ExecuteOutcome::Close
            }
            "copy" => {
                let text = action.value.clone().unwrap_or_default();
                apps::copy_to_clipboard(&text);
                ExecuteOutcome::KeepOpen {
                    toast: action
                        .toast
                        .clone()
                        .or_else(|| Some("Copied to clipboard".to_string())),
                    refresh: false,
                }
            }
            _ => {
                // "provider": dispatch `op: "execute"` asynchronously to the provider
                let action_id = action.action_id.clone().unwrap_or_default();
                let payload = action.payload.clone();
                let mods = ProviderModifiers {
                    ctrl: secondary,
                    alt: false,
                    shift: false,
                };
                let cb_holder = self.action_done_cb.read().ok().and_then(|g| g.clone());
                self.providers.execute_async(
                    provider_id.to_string(),
                    action_id,
                    payload,
                    mods,
                    action.refresh,
                    move |toast, refresh| {
                        if let Some(cb) = cb_holder {
                            cb(toast, refresh);
                        }
                    },
                );
                if action.keep_open {
                    ExecuteOutcome::KeepOpen {
                        toast: action.toast.clone(),
                        refresh: action.refresh,
                    }
                } else {
                    ExecuteOutcome::Close
                }
            }
        }
    }

    pub fn copy_hero(&self, hero: &HeroKind) -> String {
        let (raw, label) = match hero {
            HeroKind::Calc {
                copy_raw, answer, ..
            } => (copy_raw.as_str(), answer.as_str()),
            HeroKind::Convert { copy_raw, to, .. } => (copy_raw.as_str(), to.as_str()),
            HeroKind::Time {
                copy_raw, headline, ..
            } => (copy_raw.as_str(), headline.as_str()),
            HeroKind::Rich {
                copy_raw, title, ..
            } => (copy_raw.as_str(), title.as_str()),
        };
        apps::copy_to_clipboard(raw);
        format!("Copied {}", label)
    }

    fn record_use(&self, id: &str, query: &str) {
        if let Ok(mut guard) = self.frecency.write() {
            guard.record(id, query, now_unix());
            save_frecency(&guard);
        }
    }
}

fn provider_hero_to_hero_kind(pr: &ProviderQueryResult, ph: &ProviderHero) -> HeroKind {
    let icon = convert_provider_icon(ph.icon.as_ref(), &pr.provider_icon);
    let accent = ph
        .accent
        .as_deref()
        .or(pr.provider_accent.as_deref())
        .and_then(parse_hex_rgba);
    let copy_raw = ph
        .copy_text
        .clone()
        .unwrap_or_else(|| format!("{} — {}", ph.title, ph.subtitle));
    HeroKind::Rich {
        provider_id: pr.provider_id.clone(),
        title: ph.title.clone(),
        subtitle: ph.subtitle.clone(),
        badge: ph.badge.clone(),
        meta: ph.meta.clone(),
        progress: ph.progress.map(|p| p.clamp(0.0, 1.0)),
        icon,
        accent,
        action: ph.action.clone(),
        secondary_action: ph.secondary_action.clone(),
        copy_raw,
    }
}

fn convert_provider_icon(icon: Option<&ProviderIcon>, fallback_desktop: &str) -> IconHint {
    if let Some(ic) = icon {
        match ic.kind.as_str() {
            "url" if !ic.value.is_empty() => return IconHint::ImageUrl(ic.value.clone()),
            "path" if !ic.value.is_empty() => return IconHint::ImageThumb(PathBuf::from(&ic.value)),
            "desktop" if !ic.value.is_empty() => return IconHint::DesktopIcon(ic.value.clone()),
            "glyph" if !ic.value.is_empty() => return IconHint::Glyph(ic.value.clone()),
            _ => {}
        }
    }
    if !fallback_desktop.is_empty() {
        IconHint::DesktopIcon(fallback_desktop.to_string())
    } else {
        IconHint::Glyph("action".into())
    }
}

pub fn parse_hex_rgba(s: &str) -> Option<[f32; 4]> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&h[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&h[4..6], 16).ok()? as f32 / 255.0;
    Some([r, g, b, 1.0])
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FrecencyDisk {
    V2(FrecencyStore),
    Legacy(HashMap<String, FrecencyEntry>),
}

fn parse_frecency_json(raw: &str) -> FrecencyStore {
    match serde_json::from_str::<FrecencyDisk>(raw) {
        Ok(FrecencyDisk::V2(store)) => store,
        Ok(FrecencyDisk::Legacy(global)) => FrecencyStore {
            global,
            queries: HashMap::new(),
        },
        Err(_) => FrecencyStore::default(),
    }
}

fn load_frecency() -> FrecencyStore {
    let path = config::state_dir().join("frecency.json");
    std::fs::read_to_string(path)
        .ok()
        .map(|s| parse_frecency_json(&s))
        .unwrap_or_default()
}

fn save_frecency(store: &FrecencyStore) {
    let dir = config::state_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(json) = serde_json::to_string(store) {
        let _ = std::fs::write(dir.join("frecency.json"), json);
    }
}
