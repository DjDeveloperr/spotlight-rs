//! Unified, calibrated relevance ranker for Spotlight.
//!
//! All primary matches return scores on a normalized `0.0 ..= 1000.0` scale:
//! - `1000.0`        : Exact match (case- & diacritic-insensitive, or compact alnum exact)
//! - `840.0..950.0`  : Prefix match (scaled by query coverage)
//! - `730.0..835.0`  : Word-boundary prefix match (including CamelCase / `-` / `_` / `.`)
//! - `690.0..790.0`  : Acronym / initials match (`am` -> `Activity Monitor`, `vsc` -> `Visual Studio Code`)
//! - `620.0..860.0`  : Multi-token AND match (every query token must match)
//! - `560.0..660.0`  : Contiguous substring match
//! - `430.0..640.0`  : Typo-tolerant Damerau-Levenshtein match (1–2 edits, incl. transpositions)
//! - `320.0..460.0`  : Compact-span subsequence match via `nucleo_matcher` (never scattered prose)
//!
//! Metadata fields (app comments, keywords, breadcrumbs, parent directories) use
//! `score_metadata`, which strictly matches word prefixes / exact tokens / multi-token AND
//! and NEVER allows scattered subsequence matches across long descriptions.

use nucleo_matcher::{Matcher, Utf32Str, pattern::Pattern};

/// Fold to lowercase ASCII-friendly text while stripping common Latin diacritics
/// so `"resume"` matches `"Résumé"` and `"cafe"` matches `"Café"`.
pub fn fold_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        for lc in ch.to_lowercase() {
            out.push(fold_char(lc));
        }
    }
    out
}

fn fold_char(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' | 'ŧ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        other => other,
    }
}

/// Compact alphanumeric form (`"T3 Code"` -> `"t3code"`, `"iCloud Drive"` -> `"iclouddrive"`).
pub fn compact_alnum(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        for lc in ch.to_lowercase() {
            let f = fold_char(lc);
            if f.is_alphanumeric() {
                out.push(f);
            }
        }
    }
    out
}

/// Split text into lowercase folded words along separators and CamelCase boundaries.
/// Example: `"ActivityMonitor"` -> `["activity", "monitor"]`,
/// `"iCloud Drive"` -> `["i", "cloud", "drive", "icloud"]` (keeps separator-split tokens too).
pub fn extract_words(raw: &str) -> Vec<String> {
    let mut words = Vec::new();
    let chars: Vec<char> = raw.chars().collect();
    let n = chars.len();
    let mut i = 0;

    while i < n {
        if !chars[i].is_alphanumeric() {
            i += 1;
            continue;
        }
        let seg_start = i;
        while i < n && chars[i].is_alphanumeric() {
            i += 1;
        }
        let seg = &chars[seg_start..i];
        let full: String = seg
            .iter()
            .flat_map(|c| c.to_lowercase())
            .map(fold_char)
            .collect();
        if !full.is_empty() {
            words.push(full.clone());
        }

        // Also emit CamelCase subwords if the segment has internal uppercase transitions
        // (e.g. "ActivityMonitor" -> "activity", "monitor"; "iCloud" -> "cloud").
        let mut sub_start = 0;
        let mut subwords = Vec::new();
        for j in 1..seg.len() {
            let prev = seg[j - 1];
            let curr = seg[j];
            let next_lower = j + 1 < seg.len() && seg[j + 1].is_lowercase();
            let boundary = (prev.is_lowercase() && curr.is_uppercase())
                || (prev.is_uppercase() && curr.is_uppercase() && next_lower)
                || (prev.is_ascii_digit() && curr.is_alphabetic());
            if boundary && j > sub_start {
                let sw: String = seg[sub_start..j]
                    .iter()
                    .flat_map(|c| c.to_lowercase())
                    .map(fold_char)
                    .collect();
                if !sw.is_empty() {
                    subwords.push(sw);
                }
                sub_start = j;
            }
        }
        if !subwords.is_empty() && sub_start < seg.len() {
            let tail: String = seg[sub_start..]
                .iter()
                .flat_map(|c| c.to_lowercase())
                .map(fold_char)
                .collect();
            if !tail.is_empty() {
                subwords.push(tail);
            }
            for sw in subwords {
                if sw != full {
                    words.push(sw);
                }
            }
        }
    }
    words
}

/// Ordered primary word list (one entry per logical word, used for acronyms & ordering).
fn primary_words(raw: &str) -> Vec<String> {
    let mut words = Vec::new();
    let chars: Vec<char> = raw.chars().collect();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        if !chars[i].is_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < n && chars[i].is_alphanumeric() {
            let prev = chars[i - 1];
            let curr = chars[i];
            let next_lower = i + 1 < n && chars[i + 1].is_lowercase();
            let camel = (prev.is_lowercase() && curr.is_uppercase())
                || (prev.is_uppercase() && curr.is_uppercase() && next_lower);
            if camel {
                break;
            }
            i += 1;
        }
        let w: String = chars[start..i]
            .iter()
            .flat_map(|c| c.to_lowercase())
            .map(fold_char)
            .collect();
        if !w.is_empty() {
            words.push(w);
        }
    }
    words
}

/// Score a primary identifier (app name, window title, action title, filename).
/// Returns `0.0` when there is no quality match, or a calibrated score in `300.0..=1000.0`.
pub fn score_primary(
    query: &str,
    target: &str,
    pattern: Option<&Pattern>,
    matcher: &mut Matcher,
) -> f64 {
    let q_trim = query.trim();
    if q_trim.is_empty() || target.trim().is_empty() {
        return 0.0;
    }

    let q_fold = fold_text(q_trim);
    let t_fold = fold_text(target.trim());
    if q_fold.is_empty() || t_fold.is_empty() {
        return 0.0;
    }

    // Multi-token query ("act mon", "google chrome", "dark theme", "build logs")
    let q_tokens: Vec<&str> = q_fold.split_whitespace().collect();
    if q_tokens.len() > 1 {
        return score_multi_token_primary(&q_fold, &q_tokens, target, &t_fold);
    }

    score_single_token_primary(&q_fold, target, &t_fold, pattern, matcher)
}

fn score_single_token_primary(
    q: &str,
    raw_target: &str,
    t_fold: &str,
    pattern: Option<&Pattern>,
    matcher: &mut Matcher,
) -> f64 {
    let q_len = q.chars().count();
    let t_len = t_fold.chars().count().max(1);

    // 1. Exact match (direct or compact alnum, e.g. "t3code" == "T3 Code")
    if t_fold == q {
        return 1000.0;
    }
    let q_compact = compact_alnum(q);
    let t_compact = compact_alnum(raw_target);
    if !q_compact.is_empty() && t_compact == q_compact {
        return 985.0;
    }

    let mut best = 0.0f64;

    // 2. Direct prefix match
    if t_fold.starts_with(q) {
        let cov = (q_len as f64 / t_len as f64).min(1.0);
        best = best.max(845.0 + 110.0 * cov);
    } else if q_compact.len() >= 2 && t_compact.starts_with(&q_compact) {
        let cov = (q_compact.len() as f64 / t_compact.len().max(1) as f64).min(1.0);
        best = best.max(820.0 + 100.0 * cov);
    }

    // 3. Word-boundary exact / prefix match
    let words = extract_words(raw_target);
    for (idx, w) in words.iter().enumerate() {
        if w == q {
            let cov = (q_len as f64 / t_len as f64).min(1.0);
            let pos_pen = (idx as f64 * 12.0).min(48.0);
            best = best.max(810.0 + 60.0 * cov - pos_pen);
        } else if w.starts_with(q) {
            let w_cov = (q_len as f64 / w.chars().count().max(1) as f64).min(1.0);
            let pos_pen = (idx as f64 * 14.0).min(60.0);
            best = best.max(735.0 + 70.0 * w_cov - pos_pen);
        }
    }

    // 4. Acronym / initials match (e.g. "am" -> "Activity Monitor", "vsc" -> "Visual Studio Code")
    if q_len >= 2 && q.chars().all(|c| c.is_alphanumeric()) {
        let pwords = primary_words(raw_target);
        if pwords.len() >= 2 {
            let initials: String = pwords
                .iter()
                .filter_map(|w| w.chars().next())
                .collect();
            if initials == q {
                best = best.max(785.0);
            } else if initials.starts_with(q) {
                let cov = (q_len as f64 / initials.chars().count().max(1) as f64).min(1.0);
                best = best.max(710.0 + 60.0 * cov);
            } else if acronym_subsequence(q, &pwords) {
                let cov = (q_len as f64 / t_len as f64).min(1.0);
                best = best.max(675.0 + 55.0 * cov);
            }
        }
    }

    // 5. Contiguous substring match (len >= 2)
    if q_len >= 2
        && let Some(byte_pos) = t_fold.find(q)
    {
        let char_pos = t_fold[..byte_pos].chars().count();
        let cov = (q_len as f64 / t_len as f64).min(1.0);
        let pos_pen = (char_pos as f64 * 4.5).min(65.0);
        best = best.max(575.0 + 95.0 * cov - pos_pen);
    }

    // If we already have a strong exact/prefix/word/acronym/substring hit, return immediately!
    if best >= 620.0 {
        return best;
    }

    // 6. Typo-tolerant Damerau-Levenshtein (handles transpositions like "lyar" -> "Lyra",
    //    "chorme" -> "Chrome", "discrod" -> "Discord", "passowrd" -> "Passwords")
    if q_len >= 3 && q.chars().all(|c| c.is_alphanumeric()) {
        let typo = best_typo_score(q, &t_compact, &words);
        best = best.max(typo);
    }

    if best >= 520.0 {
        return best;
    }

    // 7. Strict compact-span subsequence match (never scattered across long titles)
    if q_len >= 3 && q_len <= t_len {
        let compact_sub = compact_subsequence_score(q, raw_target, pattern, matcher);
        best = best.max(compact_sub);
    }

    best
}

fn score_multi_token_primary(
    q_fold: &str,
    q_tokens: &[&str],
    raw_target: &str,
    t_fold: &str,
) -> f64 {
    if t_fold == q_fold {
        return 1000.0;
    }
    if t_fold.starts_with(q_fold) {
        let cov = (q_fold.len() as f64 / t_fold.len().max(1) as f64).min(1.0);
        return 865.0 + 100.0 * cov;
    }
    if let Some(pos) = t_fold.find(q_fold) {
        let cov = (q_fold.len() as f64 / t_fold.len().max(1) as f64).min(1.0);
        let pen = (pos as f64 * 2.5).min(55.0);
        return 760.0 + 95.0 * cov - pen;
    }

    let words = extract_words(raw_target);
    let mut sum = 0.0;
    let mut last_pos = 0usize;
    let mut in_order = true;

    for tok in q_tokens {
        let tok_len = tok.chars().count();
        let mut best_tok = 0.0f64;
        let mut best_pos = usize::MAX;

        for (i, w) in words.iter().enumerate() {
            let s = if w == tok {
                920.0
            } else if w.starts_with(tok) {
                let cov = (tok_len as f64 / w.chars().count().max(1) as f64).min(1.0);
                780.0 + 90.0 * cov
            } else if tok_len >= 3 && w.contains(tok) {
                640.0
            } else if tok_len >= 4 {
                typo_word_score(tok, w)
            } else {
                0.0
            };
            if s > best_tok {
                best_tok = s;
                best_pos = i;
            }
        }
        if best_tok <= 0.0 {
            return 0.0;
        }
        if best_pos < last_pos {
            in_order = false;
        }
        last_pos = best_pos;
        sum += best_tok;
    }

    let avg = sum / q_tokens.len() as f64;
    let order_bonus = if in_order { 35.0 } else { -20.0 };
    (avg * 0.90 + order_bonus).clamp(0.0, 930.0)
}

/// Score secondary metadata (`comment`, `keywords`, `generic_name`, `breadcrumb`, `short_dir`).
/// Strictly matches word boundaries / exact tokens / multi-token AND — NEVER scattered subsequences.
/// Returns `0.0` or a calibrated score in `360.0..=760.0`.
pub fn score_metadata(query: &str, text: &str) -> f64 {
    let q_trim = query.trim();
    if q_trim.is_empty() || text.trim().is_empty() {
        return 0.0;
    }
    let q_fold = fold_text(q_trim);
    let q_tokens: Vec<&str> = q_fold.split_whitespace().collect();
    if q_tokens.is_empty() {
        return 0.0;
    }

    let words = extract_words(text);
    if words.is_empty() {
        return 0.0;
    }

    if q_tokens.len() == 1 {
        let tok = q_tokens[0];
        let tok_len = tok.chars().count();
        if tok_len < 2 {
            return 0.0;
        }
        let mut best = 0.0f64;
        for w in &words {
            if w == tok {
                best = best.max(660.0);
            } else if tok_len >= 3 && w.starts_with(tok) {
                let cov = (tok_len as f64 / w.chars().count().max(1) as f64).min(1.0);
                best = best.max(460.0 + 130.0 * cov);
            }
        }
        return best;
    }

    // Multi-token: every token must match a word exact or prefix (len >= 2)
    let mut sum = 0.0;
    for tok in &q_tokens {
        let tok_len = tok.chars().count();
        let mut best_tok = 0.0f64;
        for w in &words {
            if w == tok {
                best_tok = best_tok.max(720.0);
            } else if tok_len >= 2 && w.starts_with(tok) {
                let cov = (tok_len as f64 / w.chars().count().max(1) as f64).min(1.0);
                best_tok = best_tok.max(520.0 + 140.0 * cov);
            }
        }
        if best_tok <= 0.0 {
            return 0.0;
        }
        sum += best_tok;
    }

    // Bonus if the whole phrase appears contiguously (e.g. "apple music" in Lyra's description)
    let t_fold = fold_text(text);
    let phrase_bonus = if t_fold.contains(&q_fold) { 75.0 } else { 0.0 };
    (sum / q_tokens.len() as f64 + phrase_bonus).min(760.0)
}

/// Checks if `query` matches word prefixes in order across `pwords` (e.g. `"am"` -> `["activity", "monitor"]`,
/// `"acmo"` -> `["activity", "monitor"]`, `"vsc"` -> `["visual", "studio", "code"]`).
fn acronym_subsequence(q: &str, pwords: &[String]) -> bool {
    let q_chars: Vec<char> = q.chars().collect();
    if q_chars.len() < 2 || q_chars.len() > pwords.len() * 2 {
        return false;
    }
    // Check subsequence strictly over word initials first
    let initials: Vec<char> = pwords.iter().filter_map(|w| w.chars().next()).collect();
    let mut qi = 0;
    for &ic in &initials {
        if qi < q_chars.len() && ic == q_chars[qi] {
            qi += 1;
        }
    }
    if qi == q_chars.len() {
        return true;
    }

    // Also allow 2-char prefixes from consecutive words ("acmo" -> Activity Monitor)
    if q_chars.len() >= 4 && pwords.len() >= 2 {
        for split in 2..=(q_chars.len() - 2) {
            let p1: String = q_chars[..split].iter().collect();
            let p2: String = q_chars[split..].iter().collect();
            if pwords[0].starts_with(&p1) && pwords[1].starts_with(&p2) {
                return true;
            }
        }
    }
    false
}

/// Strict compact-span subsequence match: requires matched characters to stay tightly clustered
/// (no jumping 30 chars across unrelated words!) and hit a word boundary.
fn compact_subsequence_score(
    q: &str,
    raw_target: &str,
    pattern: Option<&Pattern>,
    matcher: &mut Matcher,
) -> f64 {
    let p = match pattern {
        Some(p) => p,
        None => return 0.0,
    };
    let mut buf = Vec::new();
    let mut indices = Vec::new();
    let Some(raw_score) = p.indices(Utf32Str::new(raw_target, &mut buf), matcher, &mut indices)
    else {
        return 0.0;
    };
    if indices.is_empty() {
        return 0.0;
    }
    indices.sort_unstable();
    let first = indices[0] as usize;
    let last = *indices.last().unwrap() as usize;
    let span = last - first + 1;
    let q_len = q.chars().count();

    // Reject scattered matches: e.g. "lyra" spanning 28 chars of "Easily create..."
    let max_span = (q_len * 2 + 2).min(q_len + 6);
    if span > max_span {
        return 0.0;
    }

    // Require the match to start at index 0 or right after a separator / CamelCase boundary
    let chars: Vec<char> = raw_target.chars().collect();
    let starts_at_boundary = first == 0
        || chars.get(first.saturating_sub(1)).is_some_and(|prev| {
            !prev.is_alphanumeric()
                || (prev.is_lowercase()
                    && chars.get(first).is_some_and(|cur| cur.is_uppercase()))
        });
    if !starts_at_boundary {
        return 0.0;
    }

    let density = (q_len as f64 / span as f64).clamp(0.0, 1.0);
    let norm = ((raw_score as f64) / (q_len as f64 * 26.0 + 16.0)).clamp(0.0, 1.0);
    let start_bonus = if first == 0 { 45.0 } else { 0.0 };
    (320.0 + 95.0 * density + 45.0 * norm + start_bonus).min(480.0)
}

fn best_typo_score(q: &str, t_compact: &str, words: &[String]) -> f64 {
    let mut best = typo_word_score(q, t_compact);
    for (idx, w) in words.iter().enumerate() {
        let s = typo_word_score(q, w);
        if s > 0.0 {
            let pos_pen = (idx as f64 * 12.0).min(40.0);
            best = best.max(s - pos_pen);
        }
    }
    best
}

fn typo_word_score(q: &str, word: &str) -> f64 {
    let qc: Vec<char> = q.chars().collect();
    let wc: Vec<char> = word.chars().collect();
    let ql = qc.len();
    let wl = wc.len();
    if ql < 3 || wl < 3 {
        return 0.0;
    }

    let max_dist = if ql >= 7 { 2 } else { 1 };

    // Compare against both the full word and the prefix of length `ql` (or `ql+1`)
    // so partial typing with a typo ("discro" -> "discord", "chorm" -> "chrome") works too!
    let mut best_dist = usize::MAX;
    let mut is_full = false;

    if wl.abs_diff(ql) <= max_dist {
        let d = osa_distance(&qc, &wc, max_dist);
        if d <= max_dist {
            best_dist = d;
            is_full = true;
        }
    }

    if best_dist > 1 && wl > ql {
        let pref_len = (ql + 1).min(wl);
        let d1 = osa_distance(&qc, &wc[..ql], 1);
        let d2 = osa_distance(&qc, &wc[..pref_len], 1);
        let dp = d1.min(d2);
        if dp <= 1 && dp < best_dist {
            best_dist = dp;
            is_full = false;
        }
    }

    if best_dist == 0 || best_dist > max_dist {
        return 0.0;
    }

    // For short 3-char queries, require same first character so we don't match random 3-char words
    if ql == 3 && qc[0] != wc[0] {
        return 0.0;
    }
    // For 4-char queries, require at least one shared character in the first 2 positions (allows transpositions like "lyar" -> "lyra")
    if ql == 4 && qc[0] != wc[0] && qc[0] != wc[1] && qc[1] != wc[0] {
        return 0.0;
    }

    let cov = (ql as f64 / wl.max(ql) as f64).min(1.0);
    match (best_dist, is_full) {
        (1, true) => 565.0 + 75.0 * cov,
        (1, false) => 515.0 + 55.0 * cov,
        (2, true) => 450.0 + 60.0 * cov,
        _ => 420.0 + 40.0 * cov,
    }
}

/// Optimal String Alignment (Damerau-Levenshtein) distance with early exit above `max_dist`.
pub fn osa_distance(a: &[char], b: &[char], max_dist: usize) -> usize {
    let m = a.len();
    let n = b.len();
    if m.abs_diff(n) > max_dist {
        return max_dist + 1;
    }
    let mut prev2 = vec![0usize; n + 1];
    let mut prev1: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];

    for i in 1..=m {
        curr[0] = i;
        let mut row_min = curr[0];
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut val = (prev1[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev1[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                val = val.min(prev2[j - 2] + 1);
            }
            curr[j] = val;
            row_min = row_min.min(val);
        }
        if row_min > max_dist {
            return max_dist + 1;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut curr);
    }
    prev1[n]
}

/// Returns `true` if a browser history title/URL looks like a search-engine results page
/// (e.g. `google.com/search?q=...`, `... - Google Search`, `duckduckgo.com/?q=...`).
pub fn is_serp_history(title: &str, subtitle: &str) -> bool {
    let t = title.to_ascii_lowercase();
    let s = subtitle.to_ascii_lowercase();
    t.ends_with(" - google search")
        || t.ends_with(" - bing")
        || t.ends_with(" at duckduckgo")
        || t.ends_with(" - brave search")
        || t.ends_with(" - kagi search")
        || s.contains("google.com/search")
        || s.contains("bing.com/search")
        || s.contains("duckduckgo.com/?q=")
        || s.contains("search.brave.com/search")
        || s.contains("kagi.com/search")
}

/// Extract a coarse normalized host key from a browser subtitle/URL for history deduplication.
pub fn extract_host_key(subtitle: &str) -> Option<String> {
    let s = subtitle.trim().to_ascii_lowercase();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(&s);
    let host = s.split(['/', '?', '#', ' ']).next()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    if host.contains('.') && host.len() >= 4 {
        Some(host.to_string())
    } else {
        None
    }
}

/// Re-score an external provider item in unscoped `All` mode onto the unified Spotlight scale
/// so noisy history / unrelated catalog hits can never bury installed apps or open windows.
pub fn calibrate_global_provider_score(
    query: &str,
    provider_id: &str,
    title: &str,
    subtitle: &str,
    hint: &str,
    category: &str,
    raw_score: f64,
    provider_priority: f64,
    pattern: Option<&Pattern>,
    matcher: &mut Matcher,
) -> f64 {
    let title_match = score_primary(query, title, pattern, matcher);
    let sub_match = score_metadata(query, subtitle);
    let best_text = title_match.max(sub_match * 0.92);

    let hint_low = hint.to_ascii_lowercase();
    let cat_low = category.to_ascii_lowercase();

    // Browser items (Cirrus)
    if provider_id == "cirrus"
        || matches!(
            hint_low.as_str(),
            "tab" | "bookmark" | "history" | "open tab"
        )
    {
        if hint_low.contains("tab") || cat_low.contains("tab") {
            // Live open browser tabs are genuinely valuable (near window switching)
            if best_text <= 0.0 {
                return 0.0;
            }
            return (best_text * 0.88 + 140.0).min(1020.0);
        }
        if hint_low.contains("bookmark") || cat_low.contains("bookmark") {
            if best_text <= 0.0 {
                return 0.0;
            }
            return (best_text * 0.78 + 70.0).min(860.0);
        }
        // History: never outscore exact/prefix installed apps, and heavily demote Google SERPs
        if is_serp_history(title, subtitle) {
            return (best_text * 0.30).min(240.0);
        }
        if best_text <= 0.0 {
            return 0.0;
        }
        return (best_text * 0.68 + 20.0).min(710.0);
    }

    // Apple Music / media catalog items
    if provider_id == "apple-music" || cat_low == "apple music" {
        // Music catalog returns songs/albums/artists: reward real matches to title or artist,
        // keep weak/incidental matches ("Never Good With Horses" by LYR for "Lyr") low.
        let artist_part = subtitle.split('·').next().unwrap_or(subtitle).trim();
        let artist_match = score_primary(query, artist_part, pattern, matcher);
        let media_match = title_match.max(artist_match * 0.95);
        if media_match <= 0.0 {
            // Trust provider's semantic/catalog relevance slightly for multi-word music queries
            let multi_word = query.trim().contains(' ');
            if multi_word {
                return (340.0 + (raw_score * 0.25).min(180.0)).min(520.0);
            }
            return 280.0;
        }
        let kind_bonus = match hint_low.as_str() {
            "song" => 40.0,
            "artist" => 35.0,
            "album" => 25.0,
            _ => 10.0,
        };
        return (media_match * 0.78 + kind_bonus).min(840.0);
    }

    // Generic third-party provider
    let norm_raw = (raw_score.clamp(0.0, 1000.0) * 0.55) + (provider_priority.clamp(0.0, 100.0) * 0.4);
    if best_text > 0.0 {
        (best_text * 0.72 + norm_raw * 0.25).min(880.0)
    } else {
        norm_raw.min(620.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucleo_matcher::Config;
    use nucleo_matcher::pattern::{CaseMatching, Normalization};

    fn score(q: &str, t: &str) -> f64 {
        let pat = Pattern::parse(q, CaseMatching::Ignore, Normalization::Smart);
        let mut m = Matcher::new(Config::DEFAULT);
        score_primary(q, t, Some(&pat), &mut m)
    }

    #[test]
    fn lyra_never_falsely_matches_unrelated_app_descriptions() {
        assert_eq!(
            score_metadata(
                "Lyra",
                "Monitor CPU, Memory, Energy, Disk, and Network activity on Linux"
            ),
            0.0
        );
        assert_eq!(score_metadata("Lyra", "Easily create and edit images"), 0.0);
        assert_eq!(score_metadata("Lyra", "Manage Drives and Media"), 0.0);
        assert_eq!(score("Lyra", "Activity Monitor"), 0.0);
        assert_eq!(score("Lyra", "Pinta"), 0.0);
        assert_eq!(score("Lyra", "LibreOffice Draw"), 0.0);
        assert_eq!(score("Lyra", "Disks"), 0.0);
    }

    #[test]
    fn exact_prefix_word_acronym_typo_hierarchy() {
        let exact = score("lyra", "Lyra");
        let prefix = score("lyr", "Lyra");
        let word = score("mon", "Activity Monitor");
        let acronym = score("am", "Activity Monitor");
        let typo = score("lyar", "Lyra");

        assert_eq!(exact, 1000.0);
        assert!(prefix > 850.0 && prefix < exact);
        assert!(word > 730.0);
        assert!(acronym >= 750.0);
        assert!(typo > 540.0 && typo < prefix);
    }

    #[test]
    fn typos_and_transpositions_match_cleanly() {
        assert!(score("lyar", "Lyra") > 540.0);
        assert!(score("discrod", "Discord") > 540.0);
        assert!(score("chorme", "Google Chrome") > 540.0);
        assert!(score("passowrds", "Passwords") > 540.0);
        assert!(score("actvity", "Activity Monitor") > 540.0);
    }

    #[test]
    fn multi_token_and_metadata_queries_work() {
        assert!(score("act mon", "Activity Monitor") > 720.0);
        assert_eq!(score("act xyz", "Activity Monitor"), 0.0);
        assert!(
            score_metadata(
                "apple music",
                "Native Linux Apple Music desktop client with lossless ALAC playback"
            ) > 650.0
        );
        assert!(score_metadata("music", "Music Player music audio player") >= 660.0);
    }

    #[test]
    fn diacritics_and_acronyms_match() {
        assert_eq!(score("resume", "Résumé"), 1000.0);
        assert!(score("vsc", "Visual Studio Code") >= 750.0);
        assert!(score("gc", "Google Chrome") >= 750.0);
        assert!(score("t3c", "T3 Code") > 820.0);
    }

    #[test]
    fn serp_history_is_demoted_below_apps() {
        let pat = Pattern::parse("lyr", CaseMatching::Ignore, Normalization::Smart);
        let mut m = Matcher::new(Config::DEFAULT);
        let serp = calibrate_global_provider_score(
            "lyr",
            "cirrus",
            "lyra apple music github linux - Google Search",
            "google.com/search?q=lyra+apple+music+github+linux",
            "History",
            "History",
            727.0,
            92.0,
            Some(&pat),
            &mut m,
        );
        assert!(serp <= 240.0);
    }
}
