use std::collections::HashSet;
use std::ffi::CString;
use std::hash::{Hash, Hasher};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct DesktopApp {
    pub id: String,
    pub name: String,
    pub generic_name: String,
    pub exec_name: String,
    pub comment: String,
    pub keywords: String,
    pub icon: String,
    pub exec: String,
    pub window_keys: Vec<(String, u8)>,
    pub new_window: Option<Vec<String>>,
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

pub fn app_dirs() -> Vec<PathBuf> {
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

/// Fast (<0.05 ms) fingerprint of all `.desktop` application directories based on
/// directory paths and modification timestamps, used as a fallback if a new dir
/// was created after startup.
pub fn app_dirs_fingerprint() -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for dir in app_dirs() {
        dir.hash(&mut hasher);
        if let Ok(meta) = std::fs::metadata(&dir)
            && let Ok(mtime) = meta.modified()
            && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
        {
            dur.as_secs().hash(&mut hasher);
            dur.subsec_nanos().hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Spawn a zero-CPU-idle Linux `inotify` watcher thread over all `.desktop`
/// application directories and optional extra directories (e.g. Spotlight
/// providers). Coalesces burst filesystem events over a 150 ms window before
/// invoking callbacks.
pub fn spawn_fs_watcher(
    providers_dir: Option<PathBuf>,
    on_apps_changed: impl Fn() + Send + 'static,
    on_providers_changed: impl Fn() + Send + 'static,
) {
    std::thread::spawn(move || {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return;
        }

        let mask: u32 = libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_CLOSE_WRITE
            | libc::IN_MOVED_TO
            | libc::IN_MOVED_FROM
            | libc::IN_ATTRIB;

        let mut app_wds = HashSet::new();
        for dir in app_dirs() {
            if let Ok(cpath) = CString::new(dir.as_os_str().as_bytes()) {
                let wd = unsafe { libc::inotify_add_watch(fd, cpath.as_ptr(), mask) };
                if wd >= 0 {
                    app_wds.insert(wd);
                }
            }
        }

        let mut provider_wd: Option<i32> = None;
        if let Some(pdir) = providers_dir {
            let _ = std::fs::create_dir_all(&pdir);
            if let Ok(cpath) = CString::new(pdir.as_os_str().as_bytes()) {
                let wd = unsafe { libc::inotify_add_watch(fd, cpath.as_ptr(), mask) };
                if wd >= 0 {
                    provider_wd = Some(wd);
                }
            }
        }

        if app_wds.is_empty() && provider_wd.is_none() {
            unsafe { libc::close(fd) };
            return;
        }

        let mut buf = [0u8; 4096];
        let hdr_size = std::mem::size_of::<libc::inotify_event>();

        loop {
            let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                if n < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                }
                break;
            }

            let mut apps_dirty = false;
            let mut providers_dirty = false;
            let mut classify = |bytes: &[u8]| {
                let mut offset = 0usize;
                while offset + hdr_size <= bytes.len() {
                    let ev = unsafe {
                        std::ptr::read_unaligned(bytes.as_ptr().add(offset) as *const libc::inotify_event)
                    };
                    if app_wds.contains(&ev.wd) {
                        apps_dirty = true;
                    }
                    if provider_wd == Some(ev.wd) {
                        providers_dirty = true;
                    }
                    offset += hdr_size + ev.len as usize;
                }
            };

            classify(&buf[..n as usize]);

            // Debounce burst writes (e.g. package install creating .desktop + updating cache)
            loop {
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ready = unsafe { libc::poll(&mut pfd, 1, 150) };
                if ready <= 0 {
                    break;
                }
                let m = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if m <= 0 {
                    break;
                }
                classify(&buf[..m as usize]);
            }

            if apps_dirty {
                on_apps_changed();
            }
            if providers_dirty {
                on_providers_changed();
            }
        }

        unsafe { libc::close(fd) };
    });
}

fn parse_desktop_file(path: &Path, fname: &str) -> Option<DesktopApp> {
    let content = std::fs::read_to_string(path).ok()?;
    parse_desktop(&content, path, fname)
}

pub(super) fn parse_desktop(content: &str, path: &Path, fname: &str) -> Option<DesktopApp> {
    let mut in_entry = false;
    let mut startup_wm_class = String::new();
    let mut in_new_window = false;
    let mut new_window = None;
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
            in_new_window = matches!(
                line, "[Desktop Action new-window]" | "[Desktop Action NewWindow]"
                    | "[Desktop Action new-empty-window]"
            );
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        if !in_entry {
            if in_new_window && k == "Exec" {
                // Tokenize the desktop action, never run its Exec line through a shell.
                new_window = shlex::split(v).map(|mut args| {
                    args.retain(|arg| !matches!(arg.as_str(), "%U" | "%u" | "%F" | "%f"));
                    args
                });
            }
            continue;
        }
        match k {
            "Type" => typ = v.to_string(),
            "Name" => name = v.to_string(),
            "Comment" => comment = v.to_string(),
            "GenericName" => generic = v.to_string(),
            "Keywords" => keywords = v.replace(';', " "),
            "Icon" => icon = v.to_string(),
            "Exec" => exec = v.to_string(),
            "StartupWMClass" => startup_wm_class = v.to_string(),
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
        generic.clone()
    } else {
        "Application".into()
    };

    let exec_name = extract_exec_basename(&exec);
    let window_keys = super::windows::keys(fname, &startup_wm_class, &exec, &name);
    Some(DesktopApp {
        id: format!("app:{}", fname),
        name,
        generic_name: generic,
        exec_name,
        comment: subtitle,
        keywords,
        icon,
        exec,
        window_keys,
        new_window,
        path: path.to_path_buf(),
        terminal,
    })
}

fn extract_exec_basename(exec: &str) -> String {
    let Some(parts) = shlex::split(exec) else {
        return String::new();
    };
    let mut iter = parts.into_iter().peekable();
    // Skip `env KEY=VAL ...` wrapper
    if iter.peek().is_some_and(|p| p == "env" || p.ends_with("/env")) {
        iter.next();
    }
    for tok in iter {
        if tok.contains('=') && !tok.starts_with('/') {
            continue;
        }
        if tok.starts_with('-') {
            continue;
        }
        let base = Path::new(&tok)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&tok);
        return base.to_string();
    }
    String::new()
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

pub fn launch_desktop_app(app: &DesktopApp, new_window: bool) {
    if new_window && !app.terminal
        && let Some((program, args)) = app.new_window.as_deref().and_then(|a| a.split_first())
    {
        launch_detached(program, &args.iter().map(String::as_str).collect::<Vec<_>>());
        return;
    }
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
