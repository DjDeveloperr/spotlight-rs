//! Application and window results share a single calibrated ranking pass.
use super::{
    IconHint, ItemAction, SearchItem,
    apps::DesktopApp,
    rank,
    windows::{self, Client},
};
use nucleo_matcher::{Matcher, pattern::Pattern};

pub fn bare_app(raw: &str, apps: &[DesktopApp]) -> bool {
    let q = raw.trim_start();
    !q.is_empty() && apps.iter().any(|app| app.name.eq_ignore_ascii_case(q))
}

pub fn search(
    apps: &[DesktopApp],
    clients: &[Client],
    query: &str,
    pattern: Option<&Pattern>,
    matcher: &mut Matcher,
    app_score: impl Fn(&str) -> f64,
    min_score: f64,
) -> Vec<SearchItem> {
    let groups = windows::group(apps, clients);
    let mut items = Vec::new();
    let q_trim = query.trim();
    let lower = rank::fold_text(q_trim);
    let key = windows::normalize(q_trim);
    let has_query = pattern.is_some() && !q_trim.is_empty();

    for (app, windows) in apps.iter().zip(groups.by_app) {
        let name_fold = rank::fold_text(&app.name);
        let name_score = if has_query {
            rank::score_primary(q_trim, &app.name, pattern, matcher)
        } else {
            0.0
        };
        let prefix = has_query && name_fold.starts_with(&lower);
        let running = !windows.is_empty();
        let alias = running && !key.is_empty() && app.window_keys.iter().any(|(k, _)| k == &key);

        // Exec basename match (e.g. "code" -> Visual Studio Code, "nautilus" -> Files)
        let exec_score = if has_query && name_score < 820.0 && !app.exec_name.is_empty() {
            let s = rank::score_primary(q_trim, &app.exec_name, pattern, matcher);
            if s >= 730.0 { s * 0.86 } else { 0.0 }
        } else {
            0.0
        };

        // GenericName / comment / keywords match (strict word-prefix / multi-token — zero scattered junk!)
        let meta_score = if has_query && name_score == 0.0 && exec_score == 0.0 {
            let g_score = if !app.generic_name.is_empty() {
                rank::score_metadata(q_trim, &app.generic_name) * 1.05
            } else {
                0.0
            };
            let combined = format!(
                "{} {} {} {}",
                app.name, app.generic_name, app.comment, app.keywords
            );
            let m_score = rank::score_metadata(q_trim, &combined);
            g_score.max(m_score)
        } else {
            0.0
        };

        let base = name_score.max(exec_score).max(meta_score);
        let matched = !has_query || base > min_score || alias;
        let by_name = name_score > min_score || exec_score > min_score || alias;
        let mut title_match = false;

        if has_query {
            for (rank_idx, client) in windows.iter().enumerate() {
                let title_fold = rank::fold_text(client.label());
                let direct = title_fold.contains(&lower) && !name_fold.contains(&lower) && !alias;
                let title_score = rank::score_primary(q_trim, client.label(), pattern, matcher);
                let list_each = windows.len() > 1 && by_name;
                if !list_each && (title_score <= min_score || (by_name && !direct)) {
                    continue;
                }
                title_match = true;
                let points = if direct {
                    let direct_boost = if lower.len() >= 3 { 240.0 } else { 80.0 };
                    let start_boost = if title_fold.starts_with(&lower) {
                        60.0
                    } else {
                        0.0
                    };
                    title_score + direct_boost + start_boost
                } else if list_each {
                    // Keep the application row first, followed by its windows in MRU order.
                    240.0
                        + name_score.max(exec_score).max(if alias { 950.0 } else { 0.0 })
                        - (rank_idx as f64 + 1.0) * 12.0
                } else {
                    title_score + 110.0
                };
                let mut item = window_item(client, Some(app), points);
                if windows.len() > 1 {
                    item.subtitle.push_str(&format!(" · Window {}", rank_idx + 1));
                }
                items.push(item);
            }
        }
        if !matched || (title_match && (windows.len() == 1 || !by_name)) {
            continue;
        }

        let initial = app_score(&app.id);
        let points = if !has_query {
            initial
        } else {
            let effective_base = if alias { base.max(980.0) } else { base };
            let running_bonus = if running && by_name {
                if name_fold == lower || alias || (prefix && lower.len() >= 2) {
                    110.0
                } else {
                    55.0
                }
            } else {
                0.0
            };
            let domain_weight = if by_name { 300.0 } else { 150.0 };
            effective_base + domain_weight + running_bonus + initial
        };

        let subtitle = match windows.as_slice() {
            [] => app.comment.clone(),
            [one] => format!("{} · {}", one.location(), one.label()),
            [first, ..] => format!(
                "{} windows · {} · {}",
                windows.len(),
                first.location(),
                first.label()
            ),
        };
        items.push(SearchItem {
            id: app.id.clone(),
            title: app.name.clone(),
            subtitle,
            hint: if running { "Switch" } else { "App" }.into(),
            category_tag: "Apps".into(),
            icon: IconHint::DesktopIcon(app.icon.clone()),
            action: ItemAction::App {
                app: Box::new(app.clone()),
                running,
            },
            preview_path: None,
            preview_url: None,
            preview_subtitle: None,
            file_size: None,
            file_kind: None,
            score: points,
        });
    }

    if has_query {
        for client in groups.unmatched {
            let base = rank::score_primary(q_trim, client.label(), pattern, matcher)
                .max(rank::score_primary(q_trim, &client.class, pattern, matcher) * 0.92)
                .max(rank::score_primary(q_trim, &client.initial_class, pattern, matcher) * 0.90);
            if base > min_score {
                let direct = rank::fold_text(client.label()).contains(&lower);
                let boost = if direct && lower.len() >= 3 {
                    240.0
                } else {
                    100.0
                };
                items.push(window_item(client, None, base + boost));
            }
        }
    }
    items
}

fn window_item(client: &Client, app: Option<&DesktopApp>, points: f64) -> SearchItem {
    let name = app.map_or_else(
        || {
            if client.class.is_empty() {
                &client.initial_class
            } else {
                &client.class
            }
        },
        |a| &a.name,
    );
    SearchItem {
        id: format!("window:{}", client.address),
        title: client.label().into(),
        subtitle: if name.is_empty() {
            client.location()
        } else {
            format!("{name} · {}", client.location())
        },
        hint: "Switch".into(),
        category_tag: "Windows".into(),
        icon: app.map_or_else(
            || IconHint::Glyph("action".into()),
            |a| IconHint::DesktopIcon(a.icon.clone()),
        ),
        action: ItemAction::Window {
            address: client.address.clone(),
            pid: client.pid,
            app: app.cloned().map(Box::new),
        },
        preview_path: None,
        preview_url: None,
        preview_subtitle: None,
        file_size: None,
        file_kind: None,
        score: points,
    }
}
