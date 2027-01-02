#[derive(Debug, Clone)]
pub struct WebAnswer {
    pub title: String,
    pub subtitle: String,
    pub url: String,
}

pub fn evaluate(query: &str) -> Option<WebAnswer> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }

    // 1. Search bangs: "g rust", "gh wgpu", "yt lofi", "w linux", "aw hyprland", "ddg ...", "r ..."
    if let Some((prefix, rest)) = q.split_once(' ') {
        let term = rest.trim();
        if !term.is_empty() {
            let enc = url_encode(term);
            let bang = match prefix.to_ascii_lowercase().as_str() {
                "g" | "google" => Some((format!("Search Google for “{}”", term), format!("https://www.google.com/search?q={}", enc), "Google")),
                "ddg" => Some((format!("Search DuckDuckGo for “{}”", term), format!("https://duckduckgo.com/?q={}", enc), "DuckDuckGo")),
                "gh" | "github" => Some((format!("Search GitHub for “{}”", term), format!("https://github.com/search?q={}", enc), "GitHub")),
                "yt" | "youtube" => Some((format!("Search YouTube for “{}”", term), format!("https://www.youtube.com/results?search_query={}", enc), "YouTube")),
                "w" | "wiki" => Some((format!("Search Wikipedia for “{}”", term), format!("https://en.wikipedia.org/w/index.php?search={}", enc), "Wikipedia")),
                "aw" | "arch" => Some((format!("Search Arch Wiki for “{}”", term), format!("https://wiki.archlinux.org/index.php?search={}", enc), "Arch Wiki")),
                "r" | "reddit" => Some((format!("Search Reddit for “{}”", term), format!("https://www.reddit.com/search/?q={}", enc), "Reddit")),
                "crates" | "rs" => Some((format!("Search crates.io for “{}”", term), format!("https://crates.io/search?q={}", enc), "crates.io")),
                "mdn" => Some((format!("Search MDN for “{}”", term), format!("https://developer.mozilla.org/en-US/search?q={}", enc), "MDN")),
                "npm" => Some((format!("Search npm for “{}”", term), format!("https://www.npmjs.com/search?q={}", enc), "npm")),
                "pypi" | "py" => Some((format!("Search PyPI for “{}”", term), format!("https://pypi.org/search/?q={}", enc), "PyPI")),
                "aur" => Some((format!("Search AUR for “{}”", term), format!("https://aur.archlinux.org/packages?K={}", enc), "AUR")),
                "so" => Some((format!("Search Stack Overflow for “{}”", term), format!("https://stackoverflow.com/search?q={}", enc), "Stack Overflow")),
                "maps" => Some((format!("Search Google Maps for “{}”", term), format!("https://www.google.com/maps/search/{}", enc), "Google Maps")),
                "x" | "tw" => Some((format!("Search X for “{}”", term), format!("https://x.com/search?q={}", enc), "X")),
                _ => None,
            };
            if let Some((title, url, engine)) = bang {
                return Some(WebAnswer {
                    title,
                    subtitle: format!("Web Search · {}", engine),
                    url,
                });
            }
        }
    }

    // 2. Direct URL: "https://...", "http://...", "localhost:3000", "github.com/..."
    if !q.contains(' ') {
        let low = q.to_ascii_lowercase();
        if low.starts_with("https://") || low.starts_with("http://") {
            return Some(WebAnswer {
                title: format!("Open {}", q),
                subtitle: "Open URL in browser".into(),
                url: q.to_string(),
            });
        }
        if low.starts_with("localhost:") || low.starts_with("127.0.0.1:") {
            let url = format!("http://{}", q);
            return Some(WebAnswer {
                title: format!("Open {}", q),
                subtitle: url.clone(),
                url,
            });
        }
        if looks_like_domain(&low) {
            let url = format!("https://{}", q);
            return Some(WebAnswer {
                title: format!("Open {}", q),
                subtitle: url.clone(),
                url,
            });
        }
    }

    None
}

fn looks_like_domain(s: &str) -> bool {
    let host = s.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    if !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    let tld = host.rsplit('.').next().unwrap_or("");
    if tld.len() < 2 || tld.len() > 10 || !tld.chars().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    // Avoid matching filenames like "main.rs", "foo.py", "bar.png"
    if matches!(
        tld,
        "rs" | "py" | "js" | "ts" | "go" | "md" | "txt" | "png" | "jpg" | "jpeg" | "webp"
            | "pdf" | "lua" | "toml" | "json" | "yaml" | "yml" | "css" | "html" | "sh"
            | "mp4" | "mkv" | "zip" | "tar" | "gz" | "conf" | "log" | "cpp" | "hpp" | "c" | "h"
    ) {
        return false;
    }
    host.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}
