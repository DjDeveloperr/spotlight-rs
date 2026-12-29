//! Application and window results share a single ranking pass.
use super::{
    IconHint, ItemAction, SearchItem,
    apps::DesktopApp,
    windows::{self, Client},
};
use nucleo_matcher::{Matcher, Utf32Str, pattern::Pattern};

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
    let mut buf = Vec::new();
    let mut score = |text: &str| {
        pattern
            .and_then(|p| p.score(Utf32Str::new(text, &mut buf), matcher))
            .unwrap_or(0) as f64
    };
    let lower = query.to_lowercase();
    let key = windows::normalize(query);
    for (app, windows) in apps.iter().zip(groups.by_app) {
        let name = app.name.to_lowercase();
        let name_score = score(&app.name);
        let prefix = pattern.is_some() && name.starts_with(&lower);
        let running = !windows.is_empty();
        let alias = running && !key.is_empty() && app.window_keys.iter().any(|(k, _)| k == &key);
        let extra = if name_score == 0.0 && pattern.is_some() {
            score(&format!("{} {}", app.comment, app.keywords)) * 0.55
        } else {
            0.0
        };
        let base = name_score.max(extra);
        let matched = pattern.is_none() || base > min_score || alias;
        let by_name = name_score > min_score || alias;
        let mut title_match = false;
        if pattern.is_some() {
            for (rank, client) in windows.iter().enumerate() {
                let title = client.label().to_lowercase();
                let direct = title.contains(&lower) && !name.contains(&lower) && !alias;
                let title_score = score(client.label());
                let list_each = windows.len() > 1 && by_name;
                if !list_each && (title_score <= min_score || (by_name && !direct)) {
                    continue;
                }
                title_match = true;
                let points = if direct {
                    (if lower.len() >= 3 { 850.0 } else { 260.0 })
                        + title_score
                        + if title.starts_with(&lower) {
                            100.0
                        } else {
                            0.0
                        }
                } else if list_each {
                    // Keep the application first, followed by its windows in MRU order.
                    name_score + if prefix || alias { 360.0 } else { 155.0 } - rank as f64
                } else {
                    170.0 + title_score
                };
                let mut item = window_item(client, Some(app), points);
                if windows.len() > 1 {
                    item.subtitle.push_str(&format!(" · Window {}", rank + 1));
                }
                items.push(item);
            }
        }
        if !matched || (title_match && (windows.len() == 1 || !by_name)) {
            continue;
        }

        let initial = app_score(&app.id);
        let points = if pattern.is_none() {
            initial
        } else {
            let bonus = if name == lower || alias {
                1400.0
            } else if prefix && running && lower.len() >= 2 {
                800.0
            } else if prefix {
                220.0
            } else {
                0.0
            };
            base + bonus + initial + if running && by_name { 100.0 } else { 0.0 }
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

    if pattern.is_some() {
        for client in groups.unmatched {
            let base = score(client.label())
                .max(score(&client.class))
                .max(score(&client.initial_class));
            if base > min_score {
                let direct = client.label().to_lowercase().contains(&lower);
                items.push(window_item(
                    client,
                    None,
                    base + if direct && lower.len() >= 3 {
                        850.0
                    } else {
                        170.0
                    },
                ));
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
