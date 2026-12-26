use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct OmarchyCommand {
    pub id: String,
    pub title: String,
    pub breadcrumb: String,
    pub exec: String,
    pub keywords: String,
}

pub fn load_commands() -> Vec<OmarchyCommand> {
    let default_path = Path::new("/usr/share/omarchy/default/omarchy/omarchy-menu.jsonc");
    let ext_path = dirs::home_dir()
        .map(|h| h.join(".config/omarchy/extensions/omarchy-menu.jsonc"));

    let mut merged: HashMap<String, Value> = HashMap::new();
    if let Some(entries) = parse_jsonc_map(default_path) {
        merged.extend(entries);
    }
    if let Some(ext) = ext_path
        && let Some(entries) = parse_jsonc_map(&ext)
    {
        for (k, v) in entries {
            if v.is_null() {
                merged.remove(&k);
            } else {
                merged.insert(k, v);
            }
        }
    }

    let mut out = Vec::new();
    for (id, val) in merged {
        let Some(obj) = val.as_object() else {
            continue;
        };
        if obj.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        let action = obj
            .get("action")
            .or_else(|| obj.get("command"))
            .or_else(|| obj.get("exec"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if action.is_empty() {
            continue;
        }
        let title = obj
            .get("label")
            .or_else(|| obj.get("title"))
            .or_else(|| obj.get("name"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format_slug(id.rsplit('.').next().unwrap_or(&id)));

        let breadcrumb = make_breadcrumb(&id);
        let desc = obj
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let kw = format!("{} {} {}", breadcrumb, id.replace('.', " "), desc);

        out.push(OmarchyCommand {
            id: format!("cmd:{}", id),
            title,
            breadcrumb,
            exec: action.to_string(),
            keywords: kw,
        });
    }

    out.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    out
}

fn parse_jsonc_map(path: &Path) -> Option<HashMap<String, Value>> {
    let raw = std::fs::read_to_string(path).ok()?;
    let clean = strip_jsonc(&raw);
    let val: Value = serde_json::from_str(&clean).ok()?;
    let obj = val.as_object()?;
    let mut map = HashMap::new();
    for (k, v) in obj {
        if v.is_object() || v.is_null() {
            map.insert(k.clone(), v.clone());
        }
    }
    Some(map)
}

fn strip_jsonc(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        out.push(b as char);
        i += 1;
    }

    // Remove trailing commas before } or ]
    let mut cleaned = String::with_capacity(out.len());
    let chars: Vec<char> = out.chars().collect();
    let mut in_s = false;
    let mut j = 0;
    while j < chars.len() {
        let c = chars[j];
        if in_s {
            cleaned.push(c);
            if c == '\\' && j + 1 < chars.len() {
                j += 1;
                cleaned.push(chars[j]);
            } else if c == '"' {
                in_s = false;
            }
            j += 1;
            continue;
        }
        if c == '"' {
            in_s = true;
            cleaned.push(c);
            j += 1;
            continue;
        }
        if c == ',' {
            let mut k = j + 1;
            while k < chars.len() && chars[k].is_whitespace() {
                k += 1;
            }
            if k < chars.len() && matches!(chars[k], '}' | ']') {
                j += 1;
                continue;
            }
        }
        cleaned.push(c);
        j += 1;
    }
    cleaned
}

fn make_breadcrumb(id: &str) -> String {
    id.split('.')
        .map(format_slug)
        .collect::<Vec<_>>()
        .join(" · ")
}

fn format_slug(seg: &str) -> String {
    seg.split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
