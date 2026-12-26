use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct DesktopApp {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub keywords: String,
    pub icon: String,
    pub exec: String,
    pub path: PathBuf,
    pub terminal: bool,
}

pub fn scan_apps() -> Vec<DesktopApp> {
    let dirs = app_dirs();
    let mut seen = HashSet::new();
    let mut apps = Vec::new();

    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !seen.insert(fname.to_string()) {
                continue;
            }
            if let Some(app) = parse_desktop_file(&path, fname) {
                apps.push(app);
            }
        }
    }

    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

fn app_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if seen.insert(p.clone()) && p.is_dir() {
            out.push(p);
        }
    };

    if let Some(home) = dirs::home_dir() {
        push(home.join(".local/share/applications"));
        push(home.join(".local/share/flatpak/exports/share/applications"));
    }
    if let Ok(xdd) = std::env::var("XDG_DATA_DIRS") {
        for part in xdd.split(':') {
            if !part.is_empty() {
                push(PathBuf::from(part).join("applications"));
            }
        }
    }
    push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    push(PathBuf::from("/usr/local/share/applications"));
    push(PathBuf::from("/usr/share/applications"));
    out
}

fn parse_desktop_file(path: &Path, fname: &str) -> Option<DesktopApp> {
    let content = std::fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name = String::new();
    let mut comment = String::new();
    let mut generic = String::new();
    let mut keywords = String::new();
    let mut icon = String::new();
    let mut exec = String::new();
    let mut typ = String::new();
    let mut no_display = false;
    let mut hidden = false;
    let mut terminal = false;

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        match k {
            "Type" => typ = v.to_string(),
            "Name" => name = v.to_string(),
            "Comment" => comment = v.to_string(),
            "GenericName" => generic = v.to_string(),
            "Keywords" => keywords = v.replace(';', " "),
            "Icon" => icon = v.to_string(),
            "Exec" => exec = v.to_string(),
            "NoDisplay" => no_display = v.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = v.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = v.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if no_display || hidden || (!typ.is_empty() && typ != "Application") {
        return None;
    }
    if name.is_empty() || exec.is_empty() {
        return None;
    }

    let subtitle = if !comment.is_empty() {
        comment
    } else if !generic.is_empty() {
        generic
    } else {
        "Application".into()
    };

    Some(DesktopApp {
        id: format!("app:{}", fname),
        name,
        comment: subtitle,
        keywords,
        icon,
        exec,
        path: path.to_path_buf(),
        terminal,
    })
}

pub fn launch_detached(program: &str, args: &[&str]) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let unit = format!("app-spotlight-{}-{}", sanitize_unit(program), stamp);

    // Prefer systemd-run transient service in app.slice so launched apps never
    // belong to spotlight's cgroup or inherit any nice value.
    let mut cmd = Command::new("systemd-run");
    cmd.args([
        "--user",
        "--quiet",
        "--collect",
        "--no-block",
        "--slice=app.slice",
        &format!("--unit={}", unit),
        "--property=ExitType=cgroup",
        "--property=KillMode=process",
        "--",
        program,
    ]);
    cmd.args(args);
    if cmd.spawn().is_ok() {
        return;
    }

    // Fallback: direct spawn
    let _ = Command::new(program).args(args).spawn();
}

pub fn launch_desktop_app(app: &DesktopApp) {
    if let Some(p) = app.path.to_str() {
        launch_detached("gio", &["launch", p]);
    }
}

pub fn launch_shell_command(cmdline: &str) {
    launch_detached("sh", &["-c", cmdline]);
}

pub fn open_path_or_url(target: &str) {
    launch_detached("xdg-open", &[target]);
}

pub fn reveal_in_files(path: &Path) {
    if let Some(parent) = path.parent().and_then(|p| p.to_str()) {
        launch_detached("xdg-open", &[parent]);
    }
}

pub fn copy_to_clipboard(text: &str) {
    let mut cmd = Command::new("wl-copy");
    cmd.args(["--", text]);
    let _ = cmd.spawn();
}

fn sanitize_unit(s: &str) -> String {
    let base = Path::new(s)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("cmd");
    base.chars()
        .take(28)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}
