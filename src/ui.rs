use crate::config::Theme;
use crate::engine::files::{self, FileKind};
use crate::engine::{
    Category, ExecuteOutcome, HeroKind, IconHint, ItemAction, SearchEngine, SearchItem,
    SearchResponse, parse_hex_rgba,
};
use crate::icons::IconLoader;
use crate::renderer::text::{FontFace, FontWeight};
use crate::renderer::{DrawList, GlassUniform, GpuRenderer, RectInstance, TexInstance};
use crate::spring::Spring;
use std::path::PathBuf;
use std::time::Instant;

// =============================================================================
// Concentric macOS Capsule Layout Metrics (all in logical pixels)
// =============================================================================
pub const CANVAS_W: f32 = 1040.0;
pub const CANVAS_H: f32 = 660.0;

pub const GLASS_BASE_W: f32 = 640.0;
pub const GLASS_QL_EXTRA_W: f32 = 310.0;
pub const GLASS_TOP_PAD: f32 = 46.0; // room above glass for top shadow + appear slide

pub const PILL_H: f32 = 62.0;
pub const PILL_RADIUS: f32 = 31.0; // exact semicircular macOS capsule (PILL_H / 2)
pub const CARD_RADIUS: f32 = 31.0; // keep lush macOS 26/27 capsule corner radius on expand!

pub const OUTER_PAD: f32 = 11.0; // exact concentric inset: CARD_RADIUS - OUTER_PAD = 20.0
pub const INNER_RADIUS: f32 = CARD_RADIUS - OUTER_PAD; // 20.0 exact concentric curve!

pub const TABS_H: f32 = 38.0;
pub const HERO_H: f32 = 84.0;
pub const HERO_GAP: f32 = 8.0;
pub const ROW_H: f32 = 48.0;
pub const ROW_GAP: f32 = 2.0;
pub const LIST_MAX_H: f32 = 7.0 * ROW_H + 6.0 * ROW_GAP; // 348.0: exact 7 full rows, zero partial row peeking!
pub const BOTTOM_PAD: f32 = 11.0;

pub enum UiOutcome {
    Continue,
    Close,
}

#[derive(Debug, Clone)]
struct QuickLookCache {
    key: String,
    path: PathBuf,
    image_url: Option<String>,
    text_snippet: Option<String>,
    is_image: bool,
    is_file: bool,
    action_verb: String,
    secondary_hint: Option<String>,
    title: String,
    meta: String,
}

pub struct SpotlightUi {
    pub theme: Theme,
    pub query: String,
    pub cursor: usize, // byte offset in query (always on char boundary)
    pub selection_anchor: Option<usize>,
    pub category: Category,
    pub categories: Vec<Category>,
    pub browse_open: bool,
    pub quick_look: bool,
    pub response: SearchResponse,
    /// Selected index into unified list:
    /// When `response.hero.is_some()`, index 0 is the Hero card, and 1..=N are `response.items`.
    /// When `response.hero.is_none()`, index 0..N are `response.items`.
    pub selected: usize,
    pub hovered_row: Option<usize>,
    pub scroll_target: f32,

    // Springs (all critically-damped / snappy macOS feel)
    pub open_progress: Spring, // 0 -> 1 on show, 1 -> 0 on hide
    pub glass_h: Spring,
    pub glass_w: Spring,
    pub glass_radius: Spring,
    pub selection_y: Spring,
    pub selection_h: Spring,
    pub selection_alpha: Spring,
    pub scroll_y: Spring,
    pub tab_x: Spring,
    pub tab_w: Spring,
    pub ql_alpha: Spring,
    pub toast_alpha: Spring,

    pub closing: bool,
    pub clear_on_next_open: bool,
    pub opened_at: Instant,
    pub last_type_at: Instant,
    pub toast_msg: Option<(String, Instant)>,

    ql_cache: Option<QuickLookCache>,
    pub icon_loader: IconLoader,

    // Cached layout geometry for pointer hit-testing & Wayland input region
    pub last_glass_rect: [f32; 4],
    last_list_rect: [f32; 4],
    last_tab_rects: Vec<(Category, [f32; 4])>,
    last_row_rects: Vec<(usize, [f32; 4])>,
    last_clear_rect: Option<[f32; 4]>,
}

impl SpotlightUi {
    pub fn new(theme: Theme) -> Self {
        let now = Instant::now();
        Self {
            theme,
            query: String::new(),
            cursor: 0,
            selection_anchor: None,
            category: Category::All,
            categories: vec![
                Category::All,
                Category::Apps,
                Category::Actions,
                Category::Files,
            ],
            browse_open: false,
            quick_look: false,
            response: SearchResponse::default(),
            selected: 0,
            hovered_row: None,
            scroll_target: 0.0,

            // Lively, slightly springy Apple-style physics (~4-6% organic overshoot, crisp settle!)
            open_progress: Spring::new(0.0, 480.0, 29.0).with_epsilon(0.0015),
            glass_h: Spring::new(PILL_H, 380.0, 27.5).with_epsilon(0.10),
            glass_w: Spring::new(GLASS_BASE_W, 360.0, 26.5).with_epsilon(0.10),
            glass_radius: Spring::new(PILL_RADIUS, 400.0, 29.0).with_epsilon(0.05),
            selection_y: Spring::new(0.0, 520.0, 32.0).with_epsilon(0.08),
            selection_h: Spring::new(ROW_H, 520.0, 32.0).with_epsilon(0.08),
            selection_alpha: Spring::new(0.0, 480.0, 36.0).with_epsilon(0.005),
            scroll_y: Spring::new(0.0, 520.0, 40.0).with_epsilon(0.1),
            tab_x: Spring::new(16.0, 520.0, 32.0).with_epsilon(0.08),
            tab_w: Spring::new(36.0, 520.0, 32.0).with_epsilon(0.08),
            ql_alpha: Spring::new(0.0, 440.0, 34.0).with_epsilon(0.005),
            toast_alpha: Spring::new(0.0, 460.0, 30.0).with_epsilon(0.005),

            closing: false,
            clear_on_next_open: false,
            opened_at: now,
            last_type_at: now,
            toast_msg: None,
            ql_cache: None,
            icon_loader: IconLoader::new(),

            last_glass_rect: [0.0; 4],
            last_list_rect: [0.0; 4],
            last_tab_rects: Vec::new(),
            last_row_rects: Vec::new(),
            last_clear_rect: None,
        }
    }

    pub fn reset_for_open(&mut self, theme: Theme, engine: &mut SearchEngine) {
        self.theme = theme;
        self.categories = engine.categories();
        self.query.clear();
        self.cursor = 0;
        self.selection_anchor = None;
        self.category = Category::All;
        self.browse_open = false;
        self.quick_look = false;
        self.selected = 0;
        self.hovered_row = None;
        self.scroll_target = 0.0;
        self.closing = false;
        self.clear_on_next_open = false;
        self.toast_msg = None;
        self.ql_cache = None;
        let now = Instant::now();
        self.opened_at = now;
        self.last_type_at = now;

        self.open_progress.stiffness = 480.0;
        self.open_progress.damping = 29.0;
        self.open_progress.snap(0.0);
        self.open_progress.set_target(1.0);
        self.glass_h.snap(PILL_H);
        self.glass_w.snap(GLASS_BASE_W);
        self.glass_radius.snap(PILL_RADIUS);
        self.scroll_y.snap(0.0);
        self.ql_alpha.snap(0.0);
        self.selection_alpha.snap(0.0);
        self.toast_alpha.snap(0.0);

        self.run_search(engine);
    }

    /// Open Spotlight while preserving query, selection, category tab, browse mode,
    /// Quick Look, and scroll offset (used when toggling with Cmd+Space).
    pub fn prepare_for_open(
        &mut self,
        theme: Theme,
        engine: &mut SearchEngine,
        preserve_state: bool,
    ) {
        if !preserve_state || self.clear_on_next_open {
            self.reset_for_open(theme, engine);
            return;
        }

        self.theme = theme;
        self.hovered_row = None;
        self.closing = false;
        self.toast_msg = None;
        let now = Instant::now();
        self.opened_at = now;
        self.last_type_at = now;

        self.refresh_search(engine);

        self.open_progress.stiffness = 480.0;
        self.open_progress.damping = 29.0;
        self.open_progress.snap(0.0);
        self.open_progress.set_target(1.0);
        self.glass_h.snap(self.glass_h.target);
        self.glass_w.snap(self.glass_w.target);
        self.glass_radius.snap(self.glass_radius.target);
        self.scroll_y.snap(self.scroll_y.target);
        self.ql_alpha.snap(self.ql_alpha.target);
        self.selection_y.snap(self.selection_y.target);
        self.selection_h.snap(self.selection_h.target);
        self.selection_alpha.snap(self.selection_alpha.target);
        self.toast_alpha.snap(0.0);
    }

    /// Snap all springs directly to their target state (used for offscreen screenshots).
    pub fn snap_all_springs(&mut self) {
        self.update_targets();
        self.open_progress.snap(1.0);
        self.glass_h.snap(self.glass_h.target);
        self.glass_w.snap(self.glass_w.target);
        self.glass_radius.snap(self.glass_radius.target);
        self.selection_y.snap(self.selection_y.target);
        self.selection_h.snap(self.selection_h.target);
        self.selection_alpha.snap(self.selection_alpha.target);
        self.scroll_y.snap(self.scroll_y.target);
        self.ql_alpha.snap(self.ql_alpha.target);
        self.toast_alpha.snap(self.toast_alpha.target);
    }

    pub fn begin_close(&mut self) {
        if !self.closing {
            self.closing = true;
            self.open_progress.stiffness = 780.0;
            self.open_progress.damping = 48.0;
            self.open_progress.set_target(0.0);
        }
    }

    pub fn is_fully_closed(&self) -> bool {
        self.closing && self.open_progress.value <= 0.015
    }

    pub fn is_expanded(&self) -> bool {
        !self.query.is_empty() || self.browse_open || self.category != Category::All
    }

    pub fn total_selectable(&self) -> usize {
        let hero_n = usize::from(self.response.hero.is_some());
        hero_n + self.response.items.len()
    }

    fn selected_item(&self) -> Option<&SearchItem> {
        let offset = usize::from(self.response.hero.is_some());
        if self.selected >= offset {
            self.response.items.get(self.selected - offset)
        } else {
            None
        }
    }

    pub fn run_search(&mut self, engine: &mut SearchEngine) {
        self.categories = engine.categories();
        if !self.categories.contains(&self.category) {
            self.category = Category::All;
        }
        self.response = engine.search(&self.query, &self.category, 28);
        let total = self.total_selectable();
        if total == 0 {
            self.selected = 0;
        } else if self.selected >= total {
            self.selected = 0;
        }
        self.scroll_target = 0.0;
        self.refresh_quick_look_cache();
        self.update_targets();
    }

    /// Re-queries while preserving current selection and scroll position (for async provider wakeups).
    pub fn refresh_search(&mut self, engine: &mut SearchEngine) {
        self.categories = engine.categories();
        if !self.categories.contains(&self.category) {
            self.category = Category::All;
        }
        let saved_scroll = self.scroll_target;
        // Preserve an explicitly selected window if provider results arrive or MRU order changes.
        let window_id = self.selected_item()
            .filter(|item| matches!(item.action, ItemAction::Window { .. }))
            .map(|item| item.id.clone());
        self.response = engine.search(&self.query, &self.category, 28);
        if let Some(id) = window_id
            && let Some(index) = self.response.items.iter().position(|item| item.id == id)
        {
            self.selected = index + usize::from(self.response.hero.is_some());
        }
        let total = self.total_selectable();
        if total == 0 {
            self.selected = 0;
        } else if self.selected >= total {
            self.selected = total - 1;
        }
        self.refresh_quick_look_cache();
        self.update_targets();
        let max_scroll = (self.content_height() - LIST_MAX_H).max(0.0);
        self.scroll_target = saved_scroll.clamp(0.0, max_scroll);
        self.scroll_y.set_target(self.scroll_target);
    }

    /// Synchronous search + artwork pre-warming for `--screenshot`.
    pub fn run_search_blocking(&mut self, engine: &mut SearchEngine) {
        self.categories = engine.categories();
        if !self.categories.contains(&self.category) {
            self.category = Category::All;
        }
        self.response = engine.search_blocking(&self.query, &self.category, 28);
        let total = self.total_selectable();
        if total == 0 || self.selected >= total {
            self.selected = 0;
        }
        self.scroll_target = 0.0;
        self.refresh_quick_look_cache();
        self.update_targets();

        // Pre-warm remote artwork so offscreen screenshots render real covers
        if let Some(HeroKind::Rich {
            icon: IconHint::ImageUrl(url),
            ..
        }) = &self.response.hero
        {
            let _ = self.icon_loader.load_image_url_blocking(url, 128);
        }
        for item in self.response.items.iter().take(8) {
            if let IconHint::ImageUrl(url) = &item.icon {
                let _ = self.icon_loader.load_image_url_blocking(url, 128);
            }
        }
        if self.quick_look
            && let Some(url) = self.selected_item().and_then(|item| item.preview_url.clone())
        {
            let _ = self.icon_loader.load_image_url_blocking(&url, 512);
        }
    }

    fn update_targets(&mut self) {
        let expanded = self.is_expanded();
        if !expanded {
            self.glass_h.set_target(PILL_H);
            self.glass_w.set_target(GLASS_BASE_W);
            self.glass_radius.set_target(PILL_RADIUS);
            self.selection_alpha.set_target(0.0);
            self.ql_alpha.set_target(0.0);
            return;
        }

        let has_hero = self.response.hero.is_some();
        let n_items = self.response.items.len();
        let hero_block = if has_hero {
            HERO_H + if n_items > 0 { HERO_GAP } else { 0.0 }
        } else {
            0.0
        };
        let items_h = if n_items > 0 {
            n_items as f32 * ROW_H + (n_items.saturating_sub(1)) as f32 * ROW_GAP
        } else if !has_hero {
            72.0 // empty state message
        } else {
            0.0
        };
        let list_h = (hero_block + items_h).min(LIST_MAX_H);
        let min_ql_h = if self.quick_look { 340.0 } else { 0.0 };
        let total_h = (PILL_H + 1.0 + TABS_H + 2.0 + list_h + BOTTOM_PAD).max(min_ql_h);

        self.glass_h.set_target(total_h);
        self.glass_radius.set_target(CARD_RADIUS);

        let show_ql = self.quick_look && self.selected_item().is_some();
        self.glass_w.set_target(if show_ql {
            GLASS_BASE_W + GLASS_QL_EXTRA_W
        } else {
            GLASS_BASE_W
        });
        self.ql_alpha.set_target(if show_ql { 1.0 } else { 0.0 });

        // Compute selected item vertical slot inside list content
        let total = self.total_selectable();
        if total > 0 {
            let (sel_y, sel_h) = self.slot_y_and_h(self.selected);
            self.selection_y.set_target(sel_y);
            self.selection_h.set_target(sel_h);
            self.selection_alpha.set_target(1.0);
            if self.selection_alpha.value < 0.05 {
                self.selection_y.snap(sel_y);
                self.selection_h.snap(sel_h);
            }
            self.ensure_selected_visible(list_h);
        } else {
            self.selection_alpha.set_target(0.0);
        }

        self.scroll_y.set_target(self.scroll_target);
    }

    fn slot_y_and_h(&self, idx: usize) -> (f32, f32) {
        let has_hero = self.response.hero.is_some();
        if has_hero {
            if idx == 0 {
                return (0.0, HERO_H);
            }
            let row_i = idx - 1;
            return (HERO_H + HERO_GAP + row_i as f32 * (ROW_H + ROW_GAP), ROW_H);
        }
        (idx as f32 * (ROW_H + ROW_GAP), ROW_H)
    }

    fn content_height(&self) -> f32 {
        let has_hero = self.response.hero.is_some();
        let n_items = self.response.items.len();
        let hero_block = if has_hero {
            HERO_H + if n_items > 0 { HERO_GAP } else { 0.0 }
        } else {
            0.0
        };
        let items_h = if n_items > 0 {
            n_items as f32 * ROW_H + (n_items.saturating_sub(1)) as f32 * ROW_GAP
        } else {
            0.0
        };
        hero_block + items_h
    }

    fn ensure_selected_visible(&mut self, viewport_h: f32) {
        let (y, h) = self.slot_y_and_h(self.selected);
        let max_scroll = (self.content_height() - viewport_h).max(0.0);
        if y < self.scroll_target {
            self.scroll_target = y;
        } else if y + h > self.scroll_target + viewport_h {
            self.scroll_target = y + h - viewport_h;
        }
        self.scroll_target = self.scroll_target.clamp(0.0, max_scroll);
        self.scroll_y.set_target(self.scroll_target);
    }

    fn refresh_quick_look_cache(&mut self) {
        if !self.quick_look {
            return;
        }
        let Some(item) = self.selected_item() else {
            self.ql_cache = None;
            return;
        };
        if let Some(url) = &item.preview_url {
            let key = format!("url:{}:{}", item.id, url);
            if self.ql_cache.as_ref().map(|c| c.key.as_str()) == Some(key.as_str()) {
                return;
            }
            let (verb, sec) = provider_action_labels(&item.action);
            self.ql_cache = Some(QuickLookCache {
                key,
                path: PathBuf::new(),
                image_url: Some(url.clone()),
                text_snippet: item.preview_subtitle.clone(),
                is_image: true,
                is_file: false,
                action_verb: verb,
                secondary_hint: sec,
                title: item.title.clone(),
                meta: if item.subtitle.is_empty() {
                    item.category_tag.clone()
                } else {
                    item.subtitle.clone()
                },
            });
            return;
        }
        if let Some(path) = &item.preview_path {
            let key = format!("path:{}", path.display());
            if self.ql_cache.as_ref().map(|c| c.key.as_str()) == Some(key.as_str()) {
                return;
            }
            let is_image = item.file_kind == Some(FileKind::Image)
                || matches!(
                    path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
                    Some("png" | "jpg" | "jpeg" | "webp" | "gif")
                );
            let text_snippet = if !is_image {
                files::read_text_preview(path, 16)
            } else {
                None
            };
            let size_str = item
                .file_size
                .map(files::human_size)
                .unwrap_or_default();
            let meta = if size_str.is_empty() {
                item.subtitle.clone()
            } else {
                format!("{} · {}", item.hint, size_str)
            };
            self.ql_cache = Some(QuickLookCache {
                key,
                path: path.clone(),
                image_url: None,
                text_snippet,
                is_image,
                is_file: item.file_kind.is_some(),
                action_verb: "Open".into(),
                secondary_hint: if item.file_kind.is_some() {
                    Some("Reveal".into())
                } else {
                    None
                },
                title: item.title.clone(),
                meta,
            });
        } else {
            let (snippet, verb, sec) = match &item.action {
                ItemAction::App { app, running } => {
                    let mut lines = Vec::new();
                    if !app.comment.is_empty() {
                        lines.push(app.comment.clone());
                    }
                    lines.push(format!("Desktop Entry:\n{}", app.path.display()));
                    if !app.exec.is_empty() {
                        lines.push(format!("Command:\n{}", app.exec));
                    }
                    if *running {
                        lines.insert(0, item.subtitle.clone());
                        (lines.join("\n\n"), "Switch".into(), Some("New Window".into()))
                    } else {
                        (lines.join("\n\n"), "Launch".into(), None)
                    }
                }
                ItemAction::Window { app, .. } => {
                    (
                        item.subtitle.clone(),
                        "Switch".into(),
                        app.as_ref().map(|_| "New Window".into()),
                    )
                }
                ItemAction::Command { exec, .. } => {
                    let text = format!("Menu Path:\n{}\n\nCommand:\n{}", item.subtitle, exec);
                    (text, "Run".to_string(), None)
                }
                ItemAction::Url(url) => (format!("Destination:\n{}", url), "Open".to_string(), None),
                ItemAction::Provider { .. } => {
                    let (v, s) = provider_action_labels(&item.action);
                    let body = item
                        .preview_subtitle
                        .clone()
                        .unwrap_or_else(|| item.subtitle.clone());
                    (body, v, s)
                }
                _ => (item.subtitle.clone(), "Run".to_string(), None),
            };
            self.ql_cache = Some(QuickLookCache {
                key: format!("item:{}", item.id),
                path: PathBuf::new(),
                image_url: None,
                text_snippet: Some(snippet),
                is_image: false,
                is_file: false,
                action_verb: verb,
                secondary_hint: sec,
                title: item.title.clone(),
                meta: item.category_tag.clone(),
            });
        }
    }

    /// Step all spring animations by `dt` seconds. Returns true if another frame is needed.
    pub fn tick(&mut self, dt: f32) -> bool {
        // Expire toast after 1.6s
        if let Some((_, t0)) = &self.toast_msg
            && t0.elapsed().as_secs_f32() > 1.6
        {
            self.toast_alpha.set_target(0.0);
            if self.toast_alpha.value < 0.02 {
                self.toast_msg = None;
            }
        }

        let mut active = false;
        active |= self.open_progress.step(dt);
        active |= self.glass_h.step(dt);
        active |= self.glass_w.step(dt);
        active |= self.glass_radius.step(dt);
        active |= self.selection_y.step(dt);
        active |= self.selection_h.step(dt);
        active |= self.selection_alpha.step(dt);
        active |= self.scroll_y.step(dt);
        active |= self.tab_x.step(dt);
        active |= self.tab_w.step(dt);
        active |= self.ql_alpha.step(dt);
        active |= self.toast_alpha.step(dt);

        // Keep rendering gently for caret pulse while visible
        active || (!self.closing && self.open_progress.value > 0.01)
    }

    // =========================================================================
    // Input Handling
    // =========================================================================

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let a = self.selection_anchor?;
        let a = a.min(self.query.len());
        let b = self.cursor.min(self.query.len());
        if a == b {
            None
        } else {
            Some((a.min(b), a.max(b)))
        }
    }

    pub fn select_all(&mut self) {
        if self.query.is_empty() {
            self.selection_anchor = None;
            self.cursor = 0;
        } else {
            self.selection_anchor = Some(0);
            self.cursor = self.query.len();
        }
        self.last_type_at = Instant::now();
    }

    fn delete_selection(&mut self) -> bool {
        if let Some((start, end)) = self.selection_range() {
            self.query.drain(start..end);
            self.cursor = start;
            self.selection_anchor = None;
            true
        } else {
            self.selection_anchor = None;
            false
        }
    }

    pub fn cut_selection(&mut self, engine: &mut SearchEngine) {
        if let Some((start, end)) = self.selection_range() {
            let text = self.query[start..end].to_string();
            crate::engine::apps::copy_to_clipboard(&text);
            self.delete_selection();
            self.selected = 0;
            self.last_type_at = Instant::now();
            self.run_search(engine);
        }
    }

    pub fn insert_text(&mut self, text: &str, engine: &mut SearchEngine) {
        let filtered: String = text
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        if filtered.is_empty() {
            return;
        }
        self.delete_selection();
        self.query.insert_str(self.cursor, &filtered);
        self.cursor += filtered.len();
        self.selected = 0;
        self.last_type_at = Instant::now();
        self.run_search(engine);
    }

    pub fn handle_backspace(&mut self, ctrl: bool, engine: &mut SearchEngine) {
        if self.delete_selection() {
            self.selected = 0;
            self.last_type_at = Instant::now();
            self.run_search(engine);
            return;
        }
        if self.cursor == 0 {
            return;
        }
        if ctrl {
            // Delete previous word
            let before = &self.query[..self.cursor];
            let trimmed = before.trim_end();
            let new_end = trimmed
                .rfind(|c: char| c.is_whitespace() || matches!(c, '/' | '.' | '-' | '_'))
                .map(|i| i + 1)
                .unwrap_or(0);
            self.query.drain(new_end..self.cursor);
            self.cursor = new_end;
        } else {
            let prev = self.query[..self.cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.query.drain(prev..self.cursor);
            self.cursor = prev;
        }
        self.selected = 0;
        self.last_type_at = Instant::now();
        self.run_search(engine);
    }

    pub fn handle_delete(&mut self, engine: &mut SearchEngine) {
        if self.delete_selection() {
            self.selected = 0;
            self.last_type_at = Instant::now();
            self.run_search(engine);
            return;
        }
        if self.cursor >= self.query.len() {
            return;
        }
        let next = self.query[self.cursor..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| self.cursor + i)
            .unwrap_or(self.query.len());
        self.query.drain(self.cursor..next);
        self.selected = 0;
        self.last_type_at = Instant::now();
        self.run_search(engine);
    }

    pub fn clear_query(&mut self, engine: &mut SearchEngine) {
        self.query.clear();
        self.cursor = 0;
        self.selection_anchor = None;
        self.selected = 0;
        self.quick_look = false;
        self.last_type_at = Instant::now();
        self.run_search(engine);
    }

    pub fn move_selection(&mut self, delta: isize) {
        if !self.is_expanded() {
            self.browse_open = true;
            self.update_targets();
        }
        let total = self.total_selectable();
        if total == 0 {
            return;
        }
        let next = (self.selected as isize + delta).rem_euclid(total as isize) as usize;
        self.selected = next;
        self.refresh_quick_look_cache();
        self.update_targets();
    }

    pub fn cycle_category(&mut self, reverse: bool, engine: &mut SearchEngine) {
        self.browse_open = true;
        self.categories = engine.categories();
        let len = self.categories.len().max(1);
        let idx = self
            .categories
            .iter()
            .position(|c| c == &self.category)
            .unwrap_or(0);
        let next = if reverse {
            (idx + len - 1) % len
        } else {
            (idx + 1) % len
        };
        self.category = self
            .categories
            .get(next)
            .cloned()
            .unwrap_or(Category::All);
        self.selected = 0;
        self.run_search(engine);
    }

    pub fn set_category(&mut self, cat: Category, engine: &mut SearchEngine) {
        self.browse_open = true;
        self.category = cat;
        self.selected = 0;
        self.run_search(engine);
    }

    pub fn set_category_index(&mut self, idx: usize, engine: &mut SearchEngine) {
        self.categories = engine.categories();
        if let Some(cat) = self.categories.get(idx).cloned() {
            self.set_category(cat, engine);
        }
    }

    pub fn toggle_quick_look(&mut self) {
        if !self.is_expanded() {
            return;
        }
        self.quick_look = !self.quick_look;
        self.refresh_quick_look_cache();
        self.update_targets();
    }

    pub fn move_cursor_left(&mut self, shift: bool, word: bool) {
        if !shift && self.quick_look && self.cursor == self.query.len() && self.selection_range().is_none() {
            self.quick_look = false;
            self.update_targets();
            return;
        }
        if shift {
            self.selection_anchor.get_or_insert(self.cursor);
        } else if let Some((start, _)) = self.selection_range() {
            self.cursor = start;
            self.selection_anchor = None;
            self.last_type_at = Instant::now();
            return;
        } else {
            self.selection_anchor = None;
        }
        if self.cursor > 0 {
            if word {
                let before = &self.query[..self.cursor];
                let trimmed = before.trim_end();
                self.cursor = trimmed
                    .rfind(|c: char| c.is_whitespace() || matches!(c, '/' | '.' | '-' | '_'))
                    .map(|i| i + 1)
                    .unwrap_or(0);
            } else {
                self.cursor = self.query[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
            }
            self.last_type_at = Instant::now();
        }
    }

    pub fn move_cursor_right(&mut self, shift: bool, word: bool) {
        if shift {
            self.selection_anchor.get_or_insert(self.cursor);
        } else if let Some((_, end)) = self.selection_range() {
            self.cursor = end;
            self.selection_anchor = None;
            self.last_type_at = Instant::now();
            return;
        } else {
            self.selection_anchor = None;
        }
        if self.cursor < self.query.len() {
            if word {
                let after = &self.query[self.cursor..];
                let skip_ws = after
                    .find(|c: char| !c.is_whitespace())
                    .unwrap_or(after.len());
                let rest = &after[skip_ws..];
                let next_sep = rest
                    .find(|c: char| c.is_whitespace() || matches!(c, '/' | '.' | '-' | '_'))
                    .unwrap_or(rest.len());
                self.cursor = (self.cursor + skip_ws + next_sep).min(self.query.len());
            } else {
                self.cursor = self.query[self.cursor..]
                    .char_indices()
                    .nth(1)
                    .map(|(i, _)| self.cursor + i)
                    .unwrap_or(self.query.len());
            }
            self.last_type_at = Instant::now();
        } else if !shift && self.is_expanded() && self.selected_item().is_some() {
            self.quick_look = true;
            self.refresh_quick_look_cache();
            self.update_targets();
        }
    }

    pub fn move_cursor_home(&mut self, shift: bool) {
        if shift {
            self.selection_anchor.get_or_insert(self.cursor);
        } else {
            self.selection_anchor = None;
        }
        self.cursor = 0;
        self.last_type_at = Instant::now();
    }

    pub fn move_cursor_end(&mut self, shift: bool) {
        if shift {
            self.selection_anchor.get_or_insert(self.cursor);
        } else {
            self.selection_anchor = None;
        }
        self.cursor = self.query.len();
        self.last_type_at = Instant::now();
    }

    pub fn handle_escape(&mut self, engine: &mut SearchEngine) -> UiOutcome {
        if self.quick_look {
            self.quick_look = false;
            self.update_targets();
            return UiOutcome::Continue;
        }
        if !self.query.is_empty() {
            self.clear_query(engine);
            return UiOutcome::Continue;
        }
        if self.browse_open || self.category != Category::All {
            self.browse_open = false;
            self.category = Category::All;
            self.run_search(engine);
            return UiOutcome::Continue;
        }
        self.begin_close();
        UiOutcome::Close
    }

    pub fn activate_selected(&mut self, engine: &mut SearchEngine, secondary: bool) -> UiOutcome {
        if !self.is_expanded() {
            return UiOutcome::Continue;
        }
        let outcome = if let Some(hero) = self.response.hero.clone()
            && self.selected == 0
        {
            engine.execute_hero(&hero, secondary)
        } else if let Some(item) = self.selected_item().cloned() {
            engine.execute_item(&item, &self.query, secondary)
        } else {
            return UiOutcome::Continue;
        };

        match outcome {
            ExecuteOutcome::Close => {
                self.clear_on_next_open = true;
                self.begin_close();
                UiOutcome::Close
            }
            ExecuteOutcome::KeepOpen { toast, refresh } => {
                if let Some(msg) = toast {
                    self.show_toast(msg);
                }
                if refresh {
                    self.refresh_search(engine);
                }
                UiOutcome::Continue
            }
            ExecuteOutcome::SetQuery(new_q) => {
                self.query = new_q;
                self.cursor = self.query.len();
                self.selection_anchor = None;
                self.selected = 0;
                self.browse_open = true;
                self.last_type_at = Instant::now();
                self.run_search(engine);
                UiOutcome::Continue
            }
        }
    }

    pub fn copy_selected(&mut self, engine: &SearchEngine) {
        if let Some((start, end)) = self.selection_range() {
            let text = self.query[start..end].to_string();
            crate::engine::apps::copy_to_clipboard(&text);
            self.show_toast("Copied selection".to_string());
            return;
        }
        if let Some(hero) = &self.response.hero
            && self.selected == 0
        {
            let msg = engine.copy_hero(hero);
            self.show_toast(msg);
            return;
        }
        if let Some(item) = self.selected_item() {
            let text = item
                .preview_path
                .as_ref()
                .and_then(|p| p.to_str())
                .unwrap_or(&item.title)
                .to_string();
            crate::engine::apps::copy_to_clipboard(&text);
            self.show_toast(format!("Copied {}", item.title));
        }
    }

    pub fn show_toast(&mut self, msg: String) {
        self.toast_msg = Some((msg, Instant::now()));
        self.toast_alpha.set_target(1.0);
    }

    pub fn handle_pointer_move(&mut self, x: f32, y: f32) {
        self.hovered_row = None;
        if point_in_rect(x, y, self.last_list_rect) {
            for &(idx, rect) in &self.last_row_rects {
                if point_in_rect(x, y, rect) {
                    self.hovered_row = Some(idx);
                    break;
                }
            }
        }
    }

    pub fn handle_pointer_click(&mut self, x: f32, y: f32, engine: &mut SearchEngine) -> UiOutcome {
        // Click outside glass -> dismiss Spotlight!
        if !point_in_rect(x, y, self.last_glass_rect) {
            self.clear_on_next_open = true;
            self.begin_close();
            return UiOutcome::Close;
        }
        // Clear button
        if let Some(cr) = self.last_clear_rect
            && point_in_rect(x, y, cr)
        {
            self.clear_query(engine);
            return UiOutcome::Continue;
        }
        // Category tabs
        for (cat, rect) in self.last_tab_rects.clone() {
            if point_in_rect(x, y, rect) {
                self.set_category(cat, engine);
                return UiOutcome::Continue;
            }
        }
        // Result rows / hero card
        if point_in_rect(x, y, self.last_list_rect) {
            for &(idx, rect) in &self.last_row_rects.clone() {
                if point_in_rect(x, y, rect) {
                    self.selected = idx;
                    self.update_targets();
                    return self.activate_selected(engine, false);
                }
            }
        }
        UiOutcome::Continue
    }

    pub fn handle_scroll(&mut self, dy: f32) {
        if !self.is_expanded() {
            return;
        }
        let viewport_h = self.last_list_rect[3].max(1.0);
        let max_scroll = (self.content_height() - viewport_h).max(0.0);
        self.scroll_target = (self.scroll_target + dy * 28.0).clamp(0.0, max_scroll);
        self.scroll_y.set_target(self.scroll_target);
    }

    // =========================================================================
    // Frame Layout & GPU DrawList Construction
    // =========================================================================

    pub fn build_draw_list(&mut self, renderer: &mut GpuRenderer) -> DrawList {
        // Unclamped spring value lets scale pop lively past 1.0 (~5.5% Apple bounce) while opacity stays [0..1]!
        let open_raw = self.open_progress.value;
        let open = open_raw.clamp(0.0, 1.0);
        let scale = (0.84 + 0.16 * open_raw).max(0.5);

        let gw = self.glass_w.value.max(GLASS_BASE_W - 24.0);
        let gh = self.glass_h.value.max(PILL_H - 4.0);
        let gx = (CANVAS_W - gw) * 0.5;
        let gy = GLASS_TOP_PAD;
        let radius = self.glass_radius.value.min(gh * 0.5);

        self.last_glass_rect = [gx, gy, gw, gh];
        self.last_tab_rects.clear();
        self.last_row_rects.clear();
        self.last_clear_rect = None;

        let glass = GlassUniform {
            canvas_size: [CANVAS_W, CANVAS_H],
            glass_pos: [gx, gy],
            glass_size: [gw, gh],
            radius,
            opacity: open,
            scale,
            dpi_scale: renderer.dpi_scale,
            is_light: if self.theme.is_light { 1.0 } else { 0.0 },
            has_backdrop: if renderer.has_backdrop { 1.0 } else { 0.0 },
            tint: self.theme.glass_tint,
            accent: self.theme.accent,
        };

        let mut rects: Vec<RectInstance> = Vec::with_capacity(64);
        let mut glyphs: Vec<TexInstance> = Vec::with_capacity(1024);
        let mut icons: Vec<TexInstance> = Vec::with_capacity(32);

        let no_clip = [0.0; 4];
        let glass_clip = [gx + 1.0, gy + 1.0, (gw - 2.0).max(0.0), (gh - 2.0).max(0.0)];
        let stem_gamma = if self.theme.is_light { 0.94 } else { 0.86 }; // crisp macOS-like stem weight in sRGB space
        let main_w = GLASS_BASE_W;

        // ---------------------------------------------------------------------
        // 1. Search Capsule Header (62 px tall, true semicircular macOS capsule)
        // ---------------------------------------------------------------------
        let search_cy = gy + PILL_H * 0.5;
        let mag_size = 20.0;
        let mag_x = gx + 23.0;
        let mag_y = search_cy - mag_size * 0.5;
        push_glyph_icon(
            renderer,
            &mut self.icon_loader,
            &mut icons,
            "search",
            [mag_x, mag_y, mag_size, mag_size],
            self.theme.fg_secondary,
            no_clip,
            0.0,
        );

        let text_x = gx + 55.0;
        let query_font = 19.5;

        // Pre-measure active provider scope chip (if any) so query text never overlaps it
        let scope_chip = self.response.active_scope.as_ref().map(|sc| {
            let accent = sc
                .provider_accent
                .as_deref()
                .and_then(parse_hex_rgba)
                .unwrap_or(self.theme.accent);
            (sc.provider_name.clone(), accent)
        });
        let scope_reserved = if let Some((ref label, _)) = scope_chip {
            let w = renderer.text.measure_line(label, 11.5, FontFace::Sans, FontWeight::Semibold);
            w + 34.0
        } else {
            0.0
        };
        let text_max_w = (main_w - 118.0 - scope_reserved).max(160.0);

        if self.query.is_empty() {
            let ph_col = [
                self.theme.fg_muted[0],
                self.theme.fg_muted[1],
                self.theme.fg_muted[2],
                0.62,
            ];
            let placeholder = if let Some((ref name, _)) = scope_chip {
                format!("Search {}…", name)
            } else {
                "Spotlight Search".to_string()
            };
            let (pls, _, lh) = renderer.text.layout_line(
                &renderer.queue,
                &placeholder,
                query_font,
                FontFace::Sans,
                FontWeight::Regular,
                Some(text_max_w),
            );
            let ty = search_cy - lh * 0.5 - 0.5;
            emit_glyphs(&mut glyphs, &pls, text_x, ty, ph_col, glass_clip, stem_gamma);
        } else {
            // Draw native text selection highlight behind selected range (Ctrl+A / Shift+Arrows)
            if let Some((sel_s, sel_e)) = self.selection_range() {
                let x0 = renderer.text.measure_line(
                    &self.query[..sel_s],
                    query_font,
                    FontFace::Sans,
                    FontWeight::Regular,
                );
                let x1 = renderer.text.measure_line(
                    &self.query[..sel_e],
                    query_font,
                    FontFace::Sans,
                    FontWeight::Regular,
                );
                let sx = text_x + x0.min(text_max_w);
                let sw = (x1.min(text_max_w) - x0.min(text_max_w)).max(4.0);
                let sh = 26.0;
                rects.push(RectInstance {
                    rect: [sx - 2.0, search_cy - sh * 0.5, sw + 4.0, sh],
                    color: [
                        self.theme.accent[0],
                        self.theme.accent[1],
                        self.theme.accent[2],
                        0.34,
                    ],
                    border_color: [0.0; 4],
                    clip_rect: glass_clip,
                    params: [6.0, 0.0, 0.0, 2.0],
                });
            }

            let (pls, _, lh) = renderer.text.layout_line(
                &renderer.queue,
                &self.query,
                query_font,
                FontFace::Sans,
                FontWeight::Regular,
                Some(text_max_w),
            );
            let ty = search_cy - lh * 0.5 - 0.5;
            emit_glyphs(
                &mut glyphs,
                &pls,
                text_x,
                ty,
                self.theme.fg,
                glass_clip,
                stem_gamma,
            );
        }

        // Smooth breathing caret (hidden while a range is highlighted, just like native macOS!)
        if self.selection_range().is_none() {
            let caret_offset = renderer.text.measure_line(
                &self.query[..self.cursor],
                query_font,
                FontFace::Sans,
                FontWeight::Regular,
            );
            let since_type = self.last_type_at.elapsed().as_secs_f32();
            let caret_alpha = if since_type < 0.45 {
                1.0
            } else {
                0.35 + 0.65 * (0.5 + 0.5 * ((since_type - 0.45) * 5.2).cos())
            };
            let caret_x = (text_x + caret_offset.min(text_max_w)).round();
            let caret_h = 24.0;
            rects.push(RectInstance {
                rect: [caret_x, search_cy - caret_h * 0.5, 2.0, caret_h],
                color: [
                    self.theme.accent[0],
                    self.theme.accent[1],
                    self.theme.accent[2],
                    caret_alpha,
                ],
                border_color: [0.0; 4],
                clip_rect: glass_clip,
                params: [1.0, 0.0, 0.0, 0.0],
            });
        }

        // Right side of search bar: active provider scope badge + clear button, or idle hint capsule
        let mut right_edge = gx + main_w - 16.0;
        if !self.query.is_empty() {
            let cx = gx + main_w - 41.0;
            let cy = search_cy - 10.0;
            self.last_clear_rect = Some([cx - 4.0, cy - 4.0, 28.0, 28.0]);
            push_glyph_icon(
                renderer,
                &mut self.icon_loader,
                &mut icons,
                "clear",
                [cx, cy, 20.0, 20.0],
                self.theme.fg_secondary,
                glass_clip,
                0.0,
            );
            right_edge = cx - 10.0;
        }
        if let Some((ref label, accent)) = scope_chip {
            let (pls, sw, lh) = renderer.text.layout_line(
                &renderer.queue,
                label,
                11.5,
                FontFace::Sans,
                FontWeight::Semibold,
                None,
            );
            let pill_w = sw + 22.0;
            let pill_h = 26.0;
            let px = right_edge - pill_w;
            let py = search_cy - pill_h * 0.5;
            rects.push(RectInstance {
                rect: [px, py, pill_w, pill_h],
                color: [accent[0], accent[1], accent[2], 0.22],
                border_color: [accent[0], accent[1], accent[2], 0.42],
                clip_rect: glass_clip,
                params: [13.0, 0.85, 0.14, 2.0],
            });
            emit_glyphs(
                &mut glyphs,
                &pls,
                px + 11.0,
                search_cy - lh * 0.5,
                self.theme.fg,
                glass_clip,
                stem_gamma,
            );
        } else if self.query.is_empty() && !self.is_expanded() {
            // Exact concentric inner capsule (h = 30, r = 15, inset = 16 -> 15 + 16 = 31 = PILL_RADIUS!)
            let hint_text = "Tab · Browse";
            let (pls, hw, lh) = renderer.text.layout_line(
                &renderer.queue,
                hint_text,
                11.5,
                FontFace::Sans,
                FontWeight::Medium,
                None,
            );
            let pill_w = hw + 24.0;
            let pill_h = 30.0;
            let px = gx + main_w - pill_w - 16.0;
            let py = search_cy - pill_h * 0.5;
            rects.push(RectInstance {
                rect: [px, py, pill_w, pill_h],
                color: self.theme.pill_fill,
                border_color: [0.0; 4],
                clip_rect: glass_clip,
                params: [15.0, 0.0, 0.14, 2.0],
            });
            emit_glyphs(
                &mut glyphs,
                &pls,
                px + 12.0,
                search_cy - lh * 0.5,
                self.theme.fg_secondary,
                glass_clip,
                stem_gamma,
            );
        }

        // ---------------------------------------------------------------------
        // 2. Expanded Body: Whisper Hairline + Capsule Tabs + Hero + List
        // ---------------------------------------------------------------------
        let body_reveal = smoothstep(PILL_H + 4.0, PILL_H + 56.0, gh);
        let glass_bottom = gy + gh - BOTTOM_PAD;
        if body_reveal > 0.01 {
            let tabs_slide = (1.0 - body_reveal) * -6.0;
            // Subtle inset horizontal hairline under search capsule
            let div_y = gy + PILL_H;
            rects.push(RectInstance {
                rect: [gx + 22.0, div_y, main_w - 44.0, 1.0],
                color: mul_alpha(self.theme.divider, body_reveal),
                border_color: [0.0; 4],
                clip_rect: glass_clip,
                params: [0.5, 0.0, 0.0, 2.0],
            });

            // Category filter tabs strip (pure semicircular capsules!)
            let tabs_y = div_y + 1.0 + tabs_slide;
            let tabs_cy = tabs_y + TABS_H * 0.5;
            let mut tx = gx + 16.0;
            let mut active_tab_rect = [tx, tabs_cy - 13.0, 42.0, 26.0];

            // Pre-measure dynamic tabs (built-in + provider tabs) so we can draw the gliding capsule underneath
            let cats_snapshot = self.categories.clone();
            let mut tab_layouts = Vec::with_capacity(cats_snapshot.len());
            for cat in cats_snapshot {
                let is_active = cat == self.category;
                let (pls, tw, lh) = renderer.text.layout_line(
                    &renderer.queue,
                    cat.label(),
                    12.0,
                    FontFace::Sans,
                    if is_active {
                        FontWeight::Semibold
                    } else {
                        FontWeight::Medium
                    },
                    None,
                );
                let pw = tw + 24.0;
                let ph = 26.0;
                let r = [tx, tabs_cy - ph * 0.5, pw, ph];
                if is_active {
                    active_tab_rect = r;
                }
                self.last_tab_rects.push((cat.clone(), r));
                tab_layouts.push((cat, r, pls, lh));
                tx += pw + 4.0;
            }

            // Spring-glide active category capsule (exact semicircular r = 13, n = 2.0)
            self.tab_x.set_target(active_tab_rect[0] - gx);
            self.tab_w.set_target(active_tab_rect[2]);
            if body_reveal < 0.3 {
                self.tab_x.snap(active_tab_rect[0] - gx);
                self.tab_w.snap(active_tab_rect[2]);
            }
            rects.push(RectInstance {
                rect: [
                    gx + self.tab_x.value,
                    active_tab_rect[1],
                    self.tab_w.value,
                    active_tab_rect[3],
                ],
                color: mul_alpha(self.theme.pill_active, body_reveal),
                border_color: [0.0; 4],
                clip_rect: glass_clip,
                params: [13.0, 0.0, 0.18 * body_reveal, 2.0],
            });

            for (cat, r, pls, lh) in tab_layouts {
                let col = if cat == self.category {
                    mul_alpha(self.theme.fg, body_reveal)
                } else {
                    mul_alpha(self.theme.fg_muted, body_reveal)
                };
                emit_glyphs(
                    &mut glyphs,
                    &pls,
                    r[0] + 12.0,
                    tabs_cy - lh * 0.5,
                    col,
                    glass_clip,
                    stem_gamma,
                );
            }

            // Right side of tab bar: whisper-quiet timing / Searching indicator + Quick Look hint
            let timing = if self.response.providers_loading {
                "Searching…".to_string()
            } else if self.response.elapsed_ms < 1.0 {
                format!("{:.1} ms", self.response.elapsed_ms.max(0.1))
            } else {
                format!("{:.0} ms", self.response.elapsed_ms)
            };
            let meta_right = if self.selected_item().is_some() {
                format!("→ Preview  ·  {}", timing)
            } else {
                timing
            };
            let (pls, mw, lh) = renderer.text.layout_line(
                &renderer.queue,
                &meta_right,
                11.0,
                FontFace::Sans,
                FontWeight::Regular,
                None,
            );
            emit_glyphs(
                &mut glyphs,
                &pls,
                gx + main_w - mw - 18.0,
                tabs_cy - lh * 0.5 + 0.5,
                mul_alpha(self.theme.fg_muted, body_reveal * 0.85),
                glass_clip,
                stem_gamma,
            );

            // Results Viewport (strictly clipped to expanding glass interior!)
            let list_x = gx + OUTER_PAD;
            let list_y = div_y + 1.0 + TABS_H + 2.0;
            let list_w = main_w - OUTER_PAD * 2.0;
            let list_h = (glass_bottom - list_y).clamp(0.0, LIST_MAX_H);
            let list_clip = [list_x, list_y, list_w, list_h];
            self.last_list_rect = list_clip;

            let scroll = self.scroll_y.value;

            // Spring-gliding Selection Capsule (smoothly reveals with expanding glass!)
            let sy_raw = list_y + self.selection_y.value - scroll;
            let sh = self.selection_h.value;
            let sel_reveal = smoothstep(sy_raw - 10.0, sy_raw + sh * 0.65, glass_bottom);
            let sel_a = self.selection_alpha.value * body_reveal * sel_reveal;
            if sel_a > 0.01 && self.total_selectable() > 0 {
                let sy = sy_raw + (1.0 - sel_reveal) * -8.0;
                rects.push(RectInstance {
                    rect: [list_x, sy, list_w, sh],
                    color: mul_alpha(self.theme.selection, sel_a),
                    border_color: [0.0; 4],
                    clip_rect: list_clip,
                    params: [INNER_RADIUS, 0.0, 0.16 * sel_a, 2.25],
                });
            }

            // Subtle hover highlight (only when hovering a non-selected row)
            if let Some(h_idx) = self.hovered_row
                && h_idx != self.selected
                && h_idx < self.total_selectable()
            {
                let (hy, hh) = self.slot_y_and_h(h_idx);
                rects.push(RectInstance {
                    rect: [list_x, list_y + hy - scroll, list_w, hh],
                    color: mul_alpha([1.0, 1.0, 1.0, 0.045], body_reveal),
                    border_color: [0.0; 4],
                    clip_rect: list_clip,
                    params: [INNER_RADIUS, 0.0, 0.0, 2.25],
                });
            }

            // Render Hero Card (Calculator / Unit / Currency / Timezone)
            let mut cur_y = list_y - scroll;
            let mut item_index_base = 0usize;

            if let Some(hero) = self.response.hero.clone() {
                let hero_reveal = smoothstep(cur_y - 10.0, cur_y + HERO_H * 0.6, glass_bottom) * body_reveal;
                let hero_y = cur_y + (1.0 - hero_reveal) * -8.0;
                let hero_rect = [list_x, hero_y, list_w, HERO_H];
                self.last_row_rects.push((0, hero_rect));

                if hero_reveal > 0.01 {
                // Floating glass-on-glass Hero capsule (exact concentric INNER_RADIUS = 20.0 px)
                let hero_selected = self.selected == 0;
                let hero_fill = if self.theme.is_light {
                    [1.0, 1.0, 1.0, if hero_selected { 0.34 } else { 0.22 } * hero_reveal]
                } else {
                    [1.0, 1.0, 1.0, if hero_selected { 0.075 } else { 0.04 } * hero_reveal]
                };
                rects.push(RectInstance {
                    rect: hero_rect,
                    color: hero_fill,
                    border_color: [0.0; 4],
                    clip_rect: list_clip,
                    params: [INNER_RADIUS, 0.0, if hero_selected { 0.18 } else { 0.10 } * hero_reveal, 2.25],
                });

                match &hero {
                    HeroKind::Rich {
                        title,
                        subtitle,
                        badge,
                        meta,
                        progress,
                        icon,
                        accent,
                        ..
                    } => {
                        let hero_accent = accent.unwrap_or(self.theme.accent);
                        // 50x50 rounded artwork or frosted accent orb on left
                        let art_sz = 50.0;
                        let art_rect = [list_x + 15.0, hero_y + (HERO_H - art_sz) * 0.5, art_sz, art_sz];
                        match icon {
                            IconHint::Glyph(g) => {
                                rects.push(RectInstance {
                                    rect: art_rect,
                                    color: [hero_accent[0], hero_accent[1], hero_accent[2], 0.20 * hero_reveal],
                                    border_color: [0.0; 4],
                                    clip_rect: list_clip,
                                    params: [art_sz * 0.5, 0.0, 0.18 * hero_reveal, 2.0],
                                });
                                push_glyph_icon(
                                    renderer,
                                    &mut self.icon_loader,
                                    &mut icons,
                                    g,
                                    [art_rect[0] + 13.0, art_rect[1] + 13.0, 24.0, 24.0],
                                    mul_alpha(hero_accent, hero_reveal),
                                    list_clip,
                                    0.0,
                                );
                            }
                            _ => {
                                render_item_icon(
                                    renderer,
                                    &mut self.icon_loader,
                                    &mut rects,
                                    &mut icons,
                                    icon,
                                    art_rect,
                                    &self.theme,
                                    hero_reveal,
                                    list_clip,
                                );
                            }
                        }

                        // Right side: accent status pill (`Playing` / `Paused`) + right metadata (`1:24 / 5:20`)
                        let mut right_col_x = list_x + list_w - 16.0;
                        if !badge.is_empty() {
                            let (b_pls, bw, blh) = renderer.text.layout_line(
                                &renderer.queue,
                                badge,
                                11.5,
                                FontFace::Sans,
                                FontWeight::Semibold,
                                None,
                            );
                            let pill_w = bw + 20.0;
                            let pill_h = 24.0;
                            let bx = list_x + list_w - pill_w - 16.0;
                            let by = hero_y + if meta.is_empty() { (HERO_H - pill_h) * 0.5 } else { 18.0 };
                            rects.push(RectInstance {
                                rect: [bx, by, pill_w, pill_h],
                                color: [hero_accent[0], hero_accent[1], hero_accent[2], 0.24 * hero_reveal],
                                border_color: [hero_accent[0], hero_accent[1], hero_accent[2], 0.45 * hero_reveal],
                                clip_rect: list_clip,
                                params: [12.0, 0.8, 0.16 * hero_reveal, 2.0],
                            });
                            emit_glyphs(
                                &mut glyphs,
                                &b_pls,
                                bx + 10.0,
                                by + (pill_h - blh) * 0.5,
                                mul_alpha(self.theme.fg, hero_reveal),
                                list_clip,
                                stem_gamma,
                            );
                            right_col_x = right_col_x.min(bx);
                        }
                        if !meta.is_empty() {
                            let (m_pls, mw, _) = renderer.text.layout_line(
                                &renderer.queue,
                                meta,
                                11.0,
                                FontFace::Sans,
                                FontWeight::Medium,
                                Some(list_w * 0.36),
                            );
                            let mx = list_x + list_w - mw - 18.0;
                            let my = hero_y + if badge.is_empty() { 34.0 } else { 49.0 };
                            emit_glyphs(
                                &mut glyphs,
                                &m_pls,
                                mx,
                                my,
                                mul_alpha(self.theme.fg_muted, hero_reveal),
                                list_clip,
                                stem_gamma,
                            );
                            right_col_x = right_col_x.min(mx);
                        }

                        // Left side: title, subtitle, and optional sleek progress bar
                        let left_x = art_rect[0] + art_sz + 14.0;
                        let left_max_w = (right_col_x - left_x - 16.0).max(120.0);
                        let has_progress = progress.is_some();
                        let title_y = hero_y + if has_progress { 14.0 } else { 20.0 };
                        let sub_y = hero_y + if has_progress { 36.0 } else { 43.0 };

                        let (t_pls, _, _) = renderer.text.layout_line(
                            &renderer.queue,
                            title,
                            15.0,
                            FontFace::Sans,
                            FontWeight::Semibold,
                            Some(left_max_w),
                        );
                        emit_glyphs(
                            &mut glyphs,
                            &t_pls,
                            left_x,
                            title_y,
                            mul_alpha(self.theme.fg, hero_reveal),
                            list_clip,
                            stem_gamma,
                        );

                        if !subtitle.is_empty() {
                            let (s_pls, _, _) = renderer.text.layout_line(
                                &renderer.queue,
                                subtitle,
                                12.0,
                                FontFace::Sans,
                                FontWeight::Regular,
                                Some(left_max_w),
                            );
                            emit_glyphs(
                                &mut glyphs,
                                &s_pls,
                                left_x,
                                sub_y,
                                mul_alpha(self.theme.fg_secondary, hero_reveal * 0.88),
                                list_clip,
                                stem_gamma,
                            );
                        }

                        if let Some(p) = progress {
                            let bar_y = hero_y + 62.0;
                            let bar_h = 4.0;
                            let bar_w = left_max_w.min(340.0);
                            rects.push(RectInstance {
                                rect: [left_x, bar_y, bar_w, bar_h],
                                color: mul_alpha([1.0, 1.0, 1.0, 0.14], hero_reveal),
                                border_color: [0.0; 4],
                                clip_rect: list_clip,
                                params: [2.0, 0.0, 0.0, 2.0],
                            });
                            let fill_w = (bar_w * p.clamp(0.0, 1.0)).max(bar_h);
                            rects.push(RectInstance {
                                rect: [left_x, bar_y, fill_w, bar_h],
                                color: mul_alpha(hero_accent, hero_reveal * 0.92),
                                border_color: [0.0; 4],
                                clip_rect: list_clip,
                                params: [2.0, 0.0, 0.0, 2.0],
                            });
                        }
                    }
                    _ => {
                        let (glyph_name, top_left, sub_left, big_right) = match &hero {
                            HeroKind::Calc {
                                expression,
                                answer,
                                subtitle,
                                ..
                            } => ("calc", expression.as_str(), subtitle.as_str(), answer.as_str()),
                            HeroKind::Convert {
                                from,
                                to,
                                subtitle,
                                ..
                            } => ("convert", from.as_str(), subtitle.as_str(), to.as_str()),
                            HeroKind::Time {
                                left_label,
                                headline,
                                subtitle,
                                ..
                            } => ("clock", left_label.as_str(), subtitle.as_str(), headline.as_str()),
                            HeroKind::Rich { .. } => unreachable!(),
                        };

                        // Hero icon circular glass orb inside r=20 Hero capsule
                        let icon_box = [list_x + 16.0, hero_y + (HERO_H - 42.0) * 0.5, 42.0, 42.0];
                        rects.push(RectInstance {
                            rect: icon_box,
                            color: [
                                self.theme.accent[0],
                                self.theme.accent[1],
                                self.theme.accent[2],
                                0.18 * hero_reveal,
                            ],
                            border_color: [0.0; 4],
                            clip_rect: list_clip,
                            params: [21.0, 0.0, 0.18 * hero_reveal, 2.0],
                        });
                        push_glyph_icon(
                            renderer,
                            &mut self.icon_loader,
                            &mut icons,
                            glyph_name,
                            [icon_box[0] + 10.0, icon_box[1] + 10.0, 22.0, 22.0],
                            mul_alpha(self.theme.accent, hero_reveal),
                            list_clip,
                            0.0,
                        );

                        // Big answer on right
                        let (ans_pls, ans_w, ans_lh) = renderer.text.layout_line(
                            &renderer.queue,
                            big_right,
                            25.0,
                            FontFace::Sans,
                            FontWeight::Semibold,
                            Some(list_w * 0.48),
                        );
                        let ans_x = list_x + list_w - ans_w - 18.0;
                        let ans_y = hero_y + (HERO_H - ans_lh) * 0.5;
                        emit_glyphs(
                            &mut glyphs,
                            &ans_pls,
                            ans_x,
                            ans_y,
                            mul_alpha(self.theme.fg, hero_reveal),
                            list_clip,
                            stem_gamma,
                        );

                        // Expression + subtitle on left
                        let left_text_x = icon_box[0] + 52.0;
                        let left_max_w = (ans_x - left_text_x - 16.0).max(80.0);
                        let (e_pls, _, _) = renderer.text.layout_line(
                            &renderer.queue,
                            top_left,
                            14.5,
                            FontFace::Sans,
                            FontWeight::Medium,
                            Some(left_max_w),
                        );
                        emit_glyphs(
                            &mut glyphs,
                            &e_pls,
                            left_text_x,
                            hero_y + 21.0,
                            mul_alpha(self.theme.fg, hero_reveal),
                            list_clip,
                            stem_gamma,
                        );
                        let (s_pls, _, _) = renderer.text.layout_line(
                            &renderer.queue,
                            sub_left,
                            11.5,
                            FontFace::Sans,
                            FontWeight::Regular,
                            Some(left_max_w),
                        );
                        emit_glyphs(
                            &mut glyphs,
                            &s_pls,
                            left_text_x,
                            hero_y + 44.0,
                            mul_alpha(self.theme.fg_muted, hero_reveal),
                            list_clip,
                            stem_gamma,
                        );
                    }
                }
                }

                cur_y += HERO_H + HERO_GAP;
                item_index_base = 1;
            }

            // Render Result Rows
            let items_snapshot = self.response.items.clone();
            if items_snapshot.is_empty() && self.response.hero.is_none() {
                let empty_label = if self.response.providers_loading {
                    "Searching…"
                } else {
                    "No matching results"
                };
                let (pls, mw, lh) = renderer.text.layout_line(
                    &renderer.queue,
                    empty_label,
                    13.5,
                    FontFace::Sans,
                    FontWeight::Regular,
                    None,
                );
                emit_glyphs(
                    &mut glyphs,
                    &pls,
                    list_x + (list_w - mw) * 0.5,
                    list_y + 26.0 - lh * 0.5,
                    mul_alpha(self.theme.fg_muted, body_reveal),
                    list_clip,
                    stem_gamma,
                );
            }

            for (i, item) in items_snapshot.iter().enumerate() {
                let row_y_raw = cur_y + i as f32 * (ROW_H + ROW_GAP);
                let row_rect_raw = [list_x, row_y_raw, list_w, ROW_H];
                let unified_idx = item_index_base + i;
                self.last_row_rects.push((unified_idx, row_rect_raw));

                // Skip rows outside viewport clip
                if row_y_raw + ROW_H < list_y || row_y_raw > list_y + list_h {
                    continue;
                }

                // Progressive per-row unfurl as the expanding glass bottom sweeps past each row
                let row_reveal = smoothstep(row_y_raw - 8.0, row_y_raw + ROW_H * 0.72, glass_bottom) * body_reveal;
                if row_reveal <= 0.01 {
                    continue;
                }
                let row_y = row_y_raw + (1.0 - row_reveal) * -8.0;

                let is_sel = unified_idx == self.selected;

                // Row Icon (32x32 centered vertically, optically balanced inside r=20 pill)
                let icon_sz = 32.0;
                let ix = list_x + 14.0;
                let iy = row_y + (ROW_H - icon_sz) * 0.5;
                render_item_icon(
                    renderer,
                    &mut self.icon_loader,
                    &mut rects,
                    &mut icons,
                    &item.icon,
                    [ix, iy, icon_sz, icon_sz],
                    &self.theme,
                    row_reveal,
                    list_clip,
                );

                // Right hint pill ("App", "Action", "Image", etc.)
                let (h_pls, hw, hlh) = renderer.text.layout_line(
                    &renderer.queue,
                    &item.hint,
                    11.0,
                    FontFace::Sans,
                    FontWeight::Medium,
                    None,
                );
                let badge_w = hw + 18.0;
                let badge_h = 22.0;
                let bx = list_x + list_w - badge_w - 14.0;
                let by = row_y + (ROW_H - badge_h) * 0.5;
                if is_sel {
                    rects.push(RectInstance {
                        rect: [bx, by, badge_w, badge_h],
                        color: mul_alpha(self.theme.pill_fill, row_reveal),
                        border_color: [0.0; 4],
                        clip_rect: list_clip,
                        params: [11.0, 0.0, 0.14 * row_reveal, 2.0],
                    });
                }
                emit_glyphs(
                    &mut glyphs,
                    &h_pls,
                    bx + 9.0,
                    row_y + ROW_H * 0.5 - hlh * 0.5,
                    mul_alpha(
                        if is_sel {
                            self.theme.fg_secondary
                        } else {
                            self.theme.fg_muted
                        },
                        row_reveal,
                    ),
                    list_clip,
                    stem_gamma,
                );

                // Title & Subtitle
                let tx = ix + icon_sz + 12.0;
                let max_tw = (bx - tx - 14.0).max(80.0);
                let (t_pls, _, _) = renderer.text.layout_line(
                    &renderer.queue,
                    &item.title,
                    14.0,
                    FontFace::Sans,
                    if is_sel {
                        FontWeight::Semibold
                    } else {
                        FontWeight::Medium
                    },
                    Some(max_tw),
                );
                emit_glyphs(
                    &mut glyphs,
                    &t_pls,
                    tx,
                    row_y + 7.5,
                    mul_alpha(self.theme.fg, row_reveal),
                    list_clip,
                    stem_gamma,
                );

                let (s_pls, _, _) = renderer.text.layout_line(
                    &renderer.queue,
                    &item.subtitle,
                    11.5,
                    FontFace::Sans,
                    FontWeight::Regular,
                    Some(max_tw),
                );
                emit_glyphs(
                    &mut glyphs,
                    &s_pls,
                    tx,
                    row_y + 26.5,
                    mul_alpha(
                        if is_sel {
                            self.theme.fg_secondary
                        } else {
                            self.theme.fg_muted
                        },
                        row_reveal,
                    ),
                    list_clip,
                    stem_gamma,
                );
            }

            // Subtle scroll thumb if scrollable
            let total_ch = self.content_height();
            if total_ch > list_h + 2.0 && list_h > 40.0 {
                let thumb_h = (list_h * (list_h / total_ch)).clamp(24.0, list_h * 0.6);
                let frac = scroll / (total_ch - list_h).max(1.0);
                let thumb_y = list_y + frac * (list_h - thumb_h);
                rects.push(RectInstance {
                    rect: [gx + main_w - 6.0, thumb_y, 3.0, thumb_h],
                    color: mul_alpha([1.0, 1.0, 1.0, 0.22], body_reveal),
                    border_color: [0.0; 4],
                    clip_rect: list_clip,
                    params: [1.5, 0.0, 0.0, 0.0],
                });
            }
        }

        // ---------------------------------------------------------------------
        // 3. On-Demand Quick Look Right Pane (smooth spring slide-in)
        // ---------------------------------------------------------------------
        let ql_a = self.ql_alpha.value * body_reveal;
        if ql_a > 0.02
            && let Some(ql) = self.ql_cache.clone()
        {
            let ql_x = gx + main_w;
            let ql_w = (gw - main_w).max(0.0);
            let ql_clip = [ql_x, gy + 12.0, (ql_w - 10.0).max(0.0), (gh - 24.0).max(0.0)];

            // Vertical hairline separator
            rects.push(RectInstance {
                rect: [ql_x, gy + 14.0, 1.0, (gh - 28.0).max(0.0)],
                color: mul_alpha(self.theme.divider, ql_a),
                border_color: [0.0; 4],
                clip_rect: glass_clip,
                params: [0.5, 0.0, 0.0, 0.0],
            });

            let pad = 16.0;
            let inner_x = ql_x + pad;
            let inner_w = (ql_w - pad * 2.0).max(40.0);
            let mut py = gy + 18.0;

            // Header title & metadata
            let (t_pls, _, _) = renderer.text.layout_line(
                &renderer.queue,
                &ql.title,
                14.5,
                FontFace::Sans,
                FontWeight::Semibold,
                Some(inner_w),
            );
            emit_glyphs(
                &mut glyphs,
                &t_pls,
                inner_x,
                py,
                mul_alpha(self.theme.fg, ql_a),
                ql_clip,
                stem_gamma,
            );
            py += 21.0;

            let (m_pls, _, _) = renderer.text.layout_line(
                &renderer.queue,
                &ql.meta,
                11.5,
                FontFace::Sans,
                FontWeight::Regular,
                Some(inner_w),
            );
            emit_glyphs(
                &mut glyphs,
                &m_pls,
                inner_x,
                py,
                mul_alpha(self.theme.fg_muted, ql_a),
                ql_clip,
                stem_gamma,
            );
            py += 24.0;

            let caption_h = if ql.is_image && ql.text_snippet.is_some() {
                44.0
            } else {
                0.0
            };
            let well_h = (gy + gh - py - 40.0 - caption_h).max(80.0);
            let well_rect = [inner_x, py, inner_w, well_h];
            rects.push(RectInstance {
                rect: well_rect,
                color: mul_alpha([0.0, 0.0, 0.0, 0.22], ql_a),
                border_color: [0.0; 4],
                clip_rect: ql_clip,
                params: [INNER_RADIUS, 0.0, 0.12 * ql_a, 2.25],
            });

            if ql.is_image {
                let entry = if let Some(url) = &ql.image_url {
                    let key = format!("ql_url:{}", url);
                    renderer.icons.get(&key).or_else(|| {
                        let dec = self.icon_loader.load_image_url(url, 512)?;
                        renderer.icons.insert(&renderer.queue, key, &dec)
                    })
                } else if ql.path.is_file() {
                    let key = format!("ql_img:{}", ql.path.display());
                    renderer.icons.get(&key).or_else(|| {
                        let dec = self.icon_loader.load_image_thumb(&ql.path, 512)?;
                        renderer.icons.insert(&renderer.queue, key, &dec)
                    })
                } else {
                    None
                };
                if let Some(e) = entry {
                    let aspect = e.width as f32 / e.height.max(1) as f32;
                    let avail_w = inner_w - 14.0;
                    let avail_h = well_h - 14.0;
                    let (dw, dh) = if avail_w / avail_h > aspect {
                        (avail_h * aspect, avail_h)
                    } else {
                        (avail_w, avail_w / aspect)
                    };
                    let dx = inner_x + (inner_w - dw) * 0.5;
                    let dy = py + (well_h - dh) * 0.5;
                    icons.push(TexInstance {
                        rect: [dx, dy, dw, dh],
                        uv_rect: e.uv,
                        color: [1.0, 1.0, 1.0, ql_a],
                        clip_rect: ql_clip,
                        params: [1.0, 12.0, 1.0, 0.0],
                    });
                } else if ql.image_url.is_some() {
                    // Subtle loading glyph while album artwork downloads
                    push_glyph_icon(
                        renderer,
                        &mut self.icon_loader,
                        &mut icons,
                        "music",
                        [
                            inner_x + (inner_w - 40.0) * 0.5,
                            py + (well_h - 40.0) * 0.5,
                            40.0,
                            40.0,
                        ],
                        mul_alpha(self.theme.fg_muted, ql_a * 0.7),
                        ql_clip,
                        0.0,
                    );
                }

                if let Some(cap) = &ql.text_snippet {
                    let pls = renderer.text.layout_multiline(
                        &renderer.queue,
                        cap,
                        11.5,
                        15.5,
                        FontFace::Sans,
                        FontWeight::Regular,
                        inner_w,
                        caption_h,
                    );
                    emit_glyphs(
                        &mut glyphs,
                        &pls,
                        inner_x,
                        py + well_h + 8.0,
                        mul_alpha(self.theme.fg_secondary, ql_a * 0.9),
                        ql_clip,
                        stem_gamma,
                    );
                }
            } else if let Some(snippet) = &ql.text_snippet {
                let pls = renderer.text.layout_multiline(
                    &renderer.queue,
                    snippet,
                    11.5,
                    16.0,
                    FontFace::Mono,
                    FontWeight::Regular,
                    inner_w - 20.0,
                    well_h - 20.0,
                );
                emit_glyphs(
                    &mut glyphs,
                    &pls,
                    inner_x + 10.0,
                    py + 10.0,
                    mul_alpha(self.theme.fg_secondary, ql_a),
                    ql_clip,
                    stem_gamma,
                );
            }

            // Footer hints
            let footer_y = gy + gh - 26.0;
            let footer_text = if ql.is_file {
                "⏎ Open   ·   Ctrl+⏎ Reveal   ·   ← Close".to_string()
            } else if let Some(sec) = &ql.secondary_hint {
                format!("⏎ {}   ·   Ctrl+⏎ {}   ·   ← Close", ql.action_verb, sec)
            } else {
                format!("⏎ {}   ·   ← Close", ql.action_verb)
            };
            let (f_pls, _, _) = renderer.text.layout_line(
                &renderer.queue,
                &footer_text,
                11.0,
                FontFace::Sans,
                FontWeight::Regular,
                Some(inner_w),
            );
            emit_glyphs(
                &mut glyphs,
                &f_pls,
                inner_x,
                footer_y,
                mul_alpha(self.theme.fg_muted, ql_a),
                ql_clip,
                stem_gamma,
            );
        }

        // ---------------------------------------------------------------------
        // 4. Floating Copy Toast Pill
        // ---------------------------------------------------------------------
        let ta = self.toast_alpha.value;
        if ta > 0.02
            && let Some((msg, _)) = &self.toast_msg
        {
            let (pls, tw, lh) = renderer.text.layout_line(
                &renderer.queue,
                msg,
                12.5,
                FontFace::Sans,
                FontWeight::Semibold,
                None,
            );
            let pw = tw + 28.0;
            let ph = 30.0;
            let px = gx + (gw - pw) * 0.5;
            let py = gy + gh - ph - 14.0 + (1.0 - ta) * 8.0;
            rects.push(RectInstance {
                rect: [px, py, pw, ph],
                color: [0.08, 0.09, 0.11, 0.88 * ta],
                border_color: [self.theme.green[0], self.theme.green[1], self.theme.green[2], 0.55 * ta],
                clip_rect: glass_clip,
                params: [15.0, 1.0, 0.25 * ta, 0.0],
            });
            emit_glyphs(
                &mut glyphs,
                &pls,
                px + 14.0,
                py + (ph - lh) * 0.5 + 0.5,
                mul_alpha(self.theme.fg, ta),
                glass_clip,
                stem_gamma,
            );
        }

        DrawList {
            glass,
            rects,
            glyphs,
            icons,
            global_alpha: open,
        }
    }
}

fn emit_glyphs(
    out: &mut Vec<TexInstance>,
    placements: &[crate::renderer::text::GlyphPlacement],
    ox: f32,
    oy: f32,
    color: [f32; 4],
    clip_rect: [f32; 4],
    stem_gamma: f32,
) {
    for g in placements {
        out.push(TexInstance {
            rect: [ox + g.x, oy + g.y, g.w, g.h],
            uv_rect: g.uv,
            color,
            clip_rect,
            params: [0.0, 0.0, stem_gamma, 0.0],
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn push_glyph_icon(
    renderer: &mut GpuRenderer,
    loader: &mut IconLoader,
    icons: &mut Vec<TexInstance>,
    name: &str,
    rect: [f32; 4],
    color: [f32; 4],
    clip_rect: [f32; 4],
    corner_r: f32,
) {
    let px = (rect[2].max(rect[3]) * renderer.dpi_scale).ceil() as u32;
    let key = format!("g:{}:{}", name, px);
    let entry = renderer.icons.get(&key).or_else(|| {
        let dec = loader.load_glyph(name, px.max(16), [255, 255, 255, 255])?;
        renderer.icons.insert(&renderer.queue, key, &dec)
    });
    if let Some(e) = entry {
        icons.push(TexInstance {
            rect,
            uv_rect: e.uv,
            color,
            clip_rect,
            params: [1.0, corner_r, 1.0, 0.0],
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn render_item_icon(
    renderer: &mut GpuRenderer,
    loader: &mut IconLoader,
    rects: &mut Vec<RectInstance>,
    icons: &mut Vec<TexInstance>,
    hint: &IconHint,
    rect: [f32; 4],
    theme: &Theme,
    alpha: f32,
    clip_rect: [f32; 4],
) {
    let px = (rect[2] * renderer.dpi_scale).ceil() as u32;
    match hint {
        IconHint::DesktopIcon(name) => {
            let key = format!("app:{}:{}", name, px);
            let entry = renderer.icons.get(&key).or_else(|| {
                let dec = loader.load_desktop_icon(name, px.max(32))?;
                renderer.icons.insert(&renderer.queue, key, &dec)
            });
            if let Some(e) = entry {
                icons.push(TexInstance {
                    rect,
                    uv_rect: e.uv,
                    color: [1.0, 1.0, 1.0, alpha],
                    clip_rect,
                    params: [1.0, 9.0, 1.0, 0.0],
                });
                return;
            }
            // Fallback frosted icon tile
            draw_glyph_tile(renderer, loader, rects, icons, "app", rect, theme, alpha, clip_rect);
        }
        IconHint::ImageThumb(path) => {
            let key = format!("th:{}:{}", path.display(), px);
            let entry = renderer.icons.get(&key).or_else(|| {
                let dec = loader.load_image_thumb(path, px.max(48))?;
                renderer.icons.insert(&renderer.queue, key, &dec)
            });
            if let Some(e) = entry {
                icons.push(TexInstance {
                    rect,
                    uv_rect: e.uv,
                    color: [1.0, 1.0, 1.0, alpha],
                    clip_rect,
                    params: [1.0, 8.0, 1.0, 0.0],
                });
                return;
            }
            draw_glyph_tile(renderer, loader, rects, icons, "image", rect, theme, alpha, clip_rect);
        }
        IconHint::ImageUrl(url) => {
            let key = format!("url:{}:{}", url, px);
            let entry = renderer.icons.get(&key).or_else(|| {
                let dec = loader.load_image_url(url, px.max(48))?;
                renderer.icons.insert(&renderer.queue, key, &dec)
            });
            if let Some(e) = entry {
                icons.push(TexInstance {
                    rect,
                    uv_rect: e.uv,
                    color: [1.0, 1.0, 1.0, alpha],
                    clip_rect,
                    params: [1.0, 8.0, 1.0, 0.0],
                });
                return;
            }
            draw_glyph_tile(renderer, loader, rects, icons, "music", rect, theme, alpha, clip_rect);
        }
        IconHint::Glyph(name) => {
            draw_glyph_tile(renderer, loader, rects, icons, name.as_str(), rect, theme, alpha, clip_rect);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_glyph_tile(
    renderer: &mut GpuRenderer,
    loader: &mut IconLoader,
    rects: &mut Vec<RectInstance>,
    icons: &mut Vec<TexInstance>,
    name: &str,
    rect: [f32; 4],
    theme: &Theme,
    alpha: f32,
    clip_rect: [f32; 4],
) {
    rects.push(RectInstance {
        rect,
        color: mul_alpha(theme.pill_fill, alpha),
        border_color: [0.0; 4],
        clip_rect,
        params: [16.0, 0.0, 0.14 * alpha, 2.0],
    });
    let pad = 6.5;
    let tint = if matches!(name, "action" | "web" | "calc") {
        theme.accent
    } else {
        theme.fg_secondary
    };
    push_glyph_icon(
        renderer,
        loader,
        icons,
        name,
        [rect[0] + pad, rect[1] + pad, rect[2] - pad * 2.0, rect[3] - pad * 2.0],
        mul_alpha(tint, alpha),
        clip_rect,
        0.0,
    );
}

fn mul_alpha(mut c: [f32; 4], a: f32) -> [f32; 4] {
    c[3] *= a;
    c
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(0.0001)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn point_in_rect(x: f32, y: f32, r: [f32; 4]) -> bool {
    x >= r[0] && y >= r[1] && x <= r[0] + r[2] && y <= r[1] + r[3]
}

fn provider_action_labels(action: &ItemAction) -> (String, Option<String>) {
    match action {
        ItemAction::Provider {
            action, secondary, ..
        } => {
            let primary = match action.kind.as_str() {
                "query" => "View".to_string(),
                "url" => "Open".to_string(),
                "copy" => "Copy".to_string(),
                _ => match action.action_id.as_deref() {
                    Some(id) if id.contains("play") => "Play".to_string(),
                    Some(id) if id.contains("open") => "Open".to_string(),
                    _ => "Run".to_string(),
                },
            };
            let sec = secondary.as_ref().map(|s| match s.kind.as_str() {
                "query" => "View".to_string(),
                "url" => "Open".to_string(),
                "copy" => "Copy".to_string(),
                _ => match s.action_id.as_deref() {
                    Some(id) if id.contains("play") => "Play".to_string(),
                    _ => "More".to_string(),
                },
            });
            (primary, sec)
        }
        _ => ("Open".to_string(), None),
    }
}
