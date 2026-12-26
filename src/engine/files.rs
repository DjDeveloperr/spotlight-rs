use crate::config::Config;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Image,
    Doc,
    Video,
    Audio,
    Other,
}

#[derive(Debug, Clone)]
pub struct IndexedFile {
    pub path: PathBuf,
    pub name: String,
    pub short_dir: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime: u64,
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "__pycache__",
    ".cache",
    ".venv",
    "venv",
    "build",
    "dist",
    ".cargo",
    ".rustup",
    ".steam",
];

pub fn scan_files(cfg: &Config) -> Vec<IndexedFile> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for root_name in &cfg.index_roots {
        let root = if Path::new(root_name).is_absolute() {
            PathBuf::from(root_name)
        } else {
            home.join(root_name)
        };
        if !root.is_dir() {
            continue;
        }
        let iter = WalkDir::new(&root)
            .max_depth(cfg.max_file_depth)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                let name = e.file_name().to_str().unwrap_or("");
                if name.starts_with('.') {
                    return false;
                }
                if e.file_type().is_dir() {
                    if SKIP_DIRS.contains(&name) {
                        return false;
                    }
                    // Skip subdirectories that are git repositories so huge checkouts never flood Spotlight
                    if e.path().join(".git").exists() {
                        return false;
                    }
                }
                true
            });

        for entry in iter.flatten() {
            if out.len() >= cfg.max_files {
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            if let Some(item) = inspect_file(entry.path(), &home) {
                out.push(item);
            }
        }
    }
    out.sort_by(|a, b| b.mtime.cmp(&a.mtime));
    out
}

pub fn inspect_file(path: &Path, home: &Path) -> Option<IndexedFile> {
    let name = path.file_name()?.to_str()?.to_string();
    if name.starts_with('.') || name.ends_with('~') || name.ends_with(".tmp") || name.ends_with(".part") {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let kind = classify_ext(&ext);

    let parent = path.parent().unwrap_or(Path::new("/"));
    let short_dir = if let Ok(rel) = parent.strip_prefix(home) {
        let s = rel.to_string_lossy();
        if s.is_empty() {
            "~".into()
        } else {
            format!("~/{}", s)
        }
    } else {
        parent.to_string_lossy().into_owned()
    };

    Some(IndexedFile {
        path: path.to_path_buf(),
        name,
        short_dir,
        kind,
        size,
        mtime,
    })
}

fn classify_ext(ext: &str) -> FileKind {
    match ext {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "avif" | "heic" => FileKind::Image,
        "md" | "txt" | "pdf" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "go" | "c" | "h"
        | "cpp" | "lua" | "toml" | "json" | "yaml" | "yml" | "css" | "html" | "sh" | "csv"
        | "org" | "docx" | "xlsx" | "pptx" | "conf" | "log" => FileKind::Doc,
        "mp4" | "mkv" | "mov" | "webm" | "m4v" | "avi" => FileKind::Video,
        "mp3" | "flac" | "wav" | "ogg" | "m4a" | "opus" => FileKind::Audio,
        _ => FileKind::Other,
    }
}

pub fn human_size(n: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let f = n as f64;
    if f >= GB {
        format!("{:.1} GB", f / GB)
    } else if f >= MB {
        format!("{:.1} MB", f / MB)
    } else if f >= KB {
        format!("{:.0} KB", f / KB)
    } else {
        format!("{} B", n)
    }
}

pub fn read_text_preview(path: &Path, max_lines: usize) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "pdf" | "docx" | "xlsx" | "pptx") {
        if ext == "pdf"
            && let Ok(out) = std::process::Command::new("pdftotext")
                .args(["-f", "1", "-l", "1", "-q"])
                .arg(path)
                .arg("-")
                .output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let lines: Vec<&str> = text
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .take(max_lines)
                .collect();
            if !lines.is_empty() {
                return Some(lines.join("\n"));
            }
        }
        return None;
    }

    let bytes = std::fs::read(path).ok()?;
    let slice = &bytes[..bytes.len().min(8192)];
    if slice.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(slice);
    let lines: Vec<String> = text
        .lines()
        .take(max_lines)
        .map(|l| {
            let trimmed: String = l.chars().take(72).collect();
            trimmed
        })
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}
