use super::{apps::DesktopApp, hyprland};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Workspace {
    id: i32,
    name: String,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Client {
    pub address: String,
    pub class: String,
    pub initial_class: String,
    pub title: String,
    pub initial_title: String,
    pub pid: i64,
    workspace: Workspace,
    #[serde(rename = "focusHistoryID")]
    history: i32,
    mapped: bool,
    hidden: bool,
    floating: bool,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            address: String::new(),
            class: String::new(),
            initial_class: String::new(),
            title: String::new(),
            initial_title: String::new(),
            pid: 0,
            workspace: Workspace::default(),
            history: -1,
            mapped: true,
            hidden: false,
            floating: false,
        }
    }
}

impl Client {
    fn minimized(&self) -> bool {
        self.workspace.name == "special:minimized"
    }

    pub fn location(&self) -> String {
        if self.minimized() {
            "Minimized".into()
        } else if !self.workspace.name.is_empty() {
            format!("Workspace {}", self.workspace.name)
        } else if self.workspace.id != 0 {
            format!("Workspace {}", self.workspace.id)
        } else {
            "Open window".into()
        }
    }

    pub fn label(&self) -> &str {
        [
            &self.title,
            &self.initial_title,
            &self.class,
            &self.initial_class,
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .map_or("Window", String::as_str)
    }

    pub fn focus(&self) -> bool {
        hyprland::focus(&self.address, self.minimized(), self.floating)
    }
}

pub(super) fn switchable(mut clients: Vec<Client>) -> Vec<Client> {
    clients.retain(|c| {
        c.mapped
            && (!c.hidden || c.minimized())
            && hyprland::valid_address(&c.address)
            && c.pid != i64::from(std::process::id())
            && ![&c.class, &c.initial_class].iter().any(|s| {
                s.eq_ignore_ascii_case("spotlight-rs") || s.eq_ignore_ascii_case("spotlight")
            })
    });
    // -1 means the client has never received focus. Keep ties deterministic.
    clients.sort_by(|a, b| {
        let rank = |c: &Client| (u32::try_from(c.history).unwrap_or(u32::MAX), c.minimized());
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.address.cmp(&b.address))
    });
    clients
}

pub fn discover() -> Option<Vec<Client>> {
    hyprland::query("clients").map(switchable)
}

pub type Snapshot = Arc<RwLock<Vec<Client>>>;

/// Each opening owns a fresh snapshot. Dropping it on close also retires the
/// worker, so late replies can't overwrite a later opening and idle cost is zero.
pub fn watch(wakeup: impl Fn() + Send + 'static) -> Snapshot {
    let snapshot = Snapshot::default();
    if hyprland::active() {
        let weak = Arc::downgrade(&snapshot);
        std::thread::spawn(move || {
            while weak.strong_count() != 0 {
                if let Some(clients) = discover()
                    && let Some(snapshot) = weak.upgrade()
                    && let Ok(mut current) = snapshot.write()
                    && *current != clients
                {
                    *current = clients;
                    drop(current);
                    wakeup();
                }
                std::thread::sleep(Duration::from_millis(750));
            }
        });
    }
    snapshot
}

pub fn normalize(s: &str) -> String {
    let key: String = s
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    match key.as_str() {
        "googlechromestable" | "comgooglechrome" => "googlechrome".into(),
        "chromiumbrowser" => "chromium".into(),
        "footclient" => "foot".into(),
        _ => key,
    }
}

// Keep the complete ID as the stronger key. Never reduce a web app class
// (chrome-host.example__path-Default) to a shared domain/profile suffix.
fn short_id(id: &str) -> Option<&str> {
    if id.contains("__") || id.matches('.').count() < 2 {
        return None;
    }
    let mut parts = id.rsplit('.');
    let last = parts.next()?;
    if last.eq_ignore_ascii_case("native") {
        parts.next()
    } else {
        Some(last)
    }
}

fn executable(exec: &str) -> Option<String> {
    let mut words = shlex::Shlex::new(exec);
    let mut cmd = words.next()?;
    if cmd.rsplit('/').next()? == "env" {
        cmd = words.find(|s| !s.contains('=') && !s.starts_with('-'))?;
    }
    let base = cmd.rsplit('/').next()?;
    if matches!(
        base,
        "sh" | "bash"
            | "python"
            | "python3"
            | "flatpak"
            | "electron"
            | "wine"
            | "java"
            | "snap"
            | "xdg-open"
            | "omarchy-launch-webapp"
            | "omarchy-agent"
    ) {
        return None;
    }
    Some(base.to_owned())
}

/// Precompute during .desktop indexing. Prefer declared classes and full IDs
/// over names, short IDs and executables shared by multiple launchers.
pub fn keys(id: &str, wm_class: &str, exec: &str, name: &str) -> Vec<(String, u8)> {
    let id = id.strip_suffix(".desktop").unwrap_or(id);
    let mut keys = vec![
        (normalize(wm_class), 10),
        (normalize(id), 9),
        (normalize(name), 6),
    ];
    for key in [wm_class, id] {
        if let Some(short) = short_id(key) {
            keys.push((normalize(short), 7));
        }
    }
    if !exec.contains("--app-id=")
        && !exec.contains("--app=")
        && let Some(exe) = executable(exec)
    {
        keys.push((normalize(&exe), 5));
    }
    keys.retain(|(k, _)| !k.is_empty());
    keys
}

fn owner(apps: &[DesktopApp], client: &Client) -> Option<usize> {
    let mut candidates = HashMap::new();
    for (class, priority) in [(&client.class, 4), (&client.initial_class, 3)] {
        let key = normalize(class);
        candidates.entry(key).or_insert(priority);
        if let Some(short) = short_id(class) {
            candidates.entry(normalize(short)).or_insert(priority - 2);
        }
    }
    apps.iter()
        .enumerate()
        .filter_map(|(i, app)| {
            let best = app
                .window_keys
                .iter()
                .filter_map(|(key, strength)| {
                    candidates
                        .get(key)
                        .map(|priority| (strength + priority, *priority))
                })
                .max()?;
            Some((best, std::cmp::Reverse(i)))
        })
        .max()
        .map(|(_, i)| i.0)
}

pub struct Groups<'a> {
    pub by_app: Vec<Vec<&'a Client>>,
    pub unmatched: Vec<&'a Client>,
}

pub fn group<'a>(apps: &[DesktopApp], clients: &'a [Client]) -> Groups<'a> {
    let mut groups = Groups {
        by_app: vec![Vec::new(); apps.len()],
        unmatched: Vec::new(),
    };
    for client in clients {
        if let Some(i) = owner(apps, client) {
            groups.by_app[i].push(client);
        } else {
            groups.unmatched.push(client);
        }
    }
    groups
}

pub enum Activation<'a> {
    Launch(&'a DesktopApp, bool),
    Focus(&'a Client),
    Unavailable,
}

/// Recheck at activation, even if the first background snapshot hasn't arrived.
/// A vanished title result must never open a new window or focus a different one.
pub fn select<'a>(
    action: &'a super::ItemAction,
    secondary: bool,
    apps: &[DesktopApp],
    live: Option<&'a [Client]>,
) -> Activation<'a> {
    use super::ItemAction;
    match action {
        ItemAction::App { app, .. } | ItemAction::Window { app: Some(app), .. } if secondary => {
            Activation::Launch(app, true)
        }
        ItemAction::App { app, running } => {
            let Some(clients) = live else {
                return if *running {
                    Activation::Unavailable
                } else {
                    Activation::Launch(app, false)
                };
            };
            match clients
                .iter()
                .find(|c| owner(apps, c).is_some_and(|i| apps[i].id == app.id))
            {
                Some(c) => Activation::Focus(c),
                None if *running => Activation::Unavailable,
                None => Activation::Launch(app, false),
            }
        }
        ItemAction::Window { address, pid, .. } => live
            .and_then(|clients| {
                clients
                    .iter()
                    .find(|c| c.address == *address && c.pid == *pid)
            })
            .map_or(Activation::Unavailable, Activation::Focus),
        _ => Activation::Unavailable,
    }
}
