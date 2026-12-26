use chrono::{Datelike, Local, NaiveTime, Offset, TimeZone, Utc};
use chrono_tz::Tz;

#[derive(Debug, Clone)]
pub struct TimeAnswer {
    pub headline: String,
    pub left_label: String,
    pub subtitle: String,
    pub copy_raw: String,
}

pub fn evaluate(query: &str) -> Option<TimeAnswer> {
    let q = query.trim();
    if q.is_empty() || q.len() > 80 {
        return None;
    }
    let low = q.to_ascii_lowercase();

    // 1. "now" / "time" / "utc" / "unix"
    if matches!(low.as_str(), "now" | "time" | "current time") {
        let local = Local::now();
        let utc = Utc::now();
        let headline = local.format("%-I:%M %p").to_string();
        return Some(TimeAnswer {
            copy_raw: local.format("%Y-%m-%d %H:%M:%S %Z").to_string(),
            headline,
            left_label: local.format("%a, %b %-d").to_string(),
            subtitle: format!(
                "Local · UTC {} · Unix {}",
                utc.format("%H:%M"),
                utc.timestamp()
            ),
        });
    }
    if low == "utc" || low == "gmt" {
        let utc = Utc::now();
        return Some(TimeAnswer {
            headline: utc.format("%H:%M UTC").to_string(),
            left_label: utc.format("%a, %b %-d").to_string(),
            subtitle: format!("ISO {} · Enter to copy", utc.format("%Y-%m-%dT%H:%M:%SZ")),
            copy_raw: utc.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        });
    }
    if matches!(low.as_str(), "unix" | "epoch" | "timestamp") {
        let ts = Utc::now().timestamp();
        return Some(TimeAnswer {
            headline: ts.to_string(),
            left_label: "Unix Timestamp".into(),
            subtitle: format!("UTC {} · Enter to copy", Utc::now().format("%Y-%m-%d %H:%M:%S")),
            copy_raw: ts.to_string(),
        });
    }

    // 2. Timezone conversion: "3pm pst to est", "14:30 utc in tokyo", "9:15 am nyc to london"
    if let Some((lhs, rhs)) = low.rsplit_once(" to ").or_else(|| low.rsplit_once(" in ")) {
        let rhs_trim = rhs.trim();
        if let Some((target_tz, target_name)) = resolve_tz(rhs_trim) {
            // Case A: "time in tokyo"
            if matches!(lhs.trim(), "time" | "now" | "current time" | "what time") {
                return Some(world_clock(target_tz, target_name));
            }
            // Case B: "<time> [source_tz] to/in <target_tz>"
            if let Some(ans) = convert_time(lhs.trim(), target_tz, target_name) {
                return Some(ans);
            }
        }
    }

    // 3. "tokyo time", "time tokyo", "time sf"
    if let Some(place) = low.strip_suffix(" time")
        && let Some((tz, name)) = resolve_tz(place.trim())
    {
        return Some(world_clock(tz, name));
    }
    if let Some(place) = low.strip_prefix("time ")
        && let Some((tz, name)) = resolve_tz(place.trim())
    {
        return Some(world_clock(tz, name));
    }

    None
}

fn world_clock(tz: Tz, name: &str) -> TimeAnswer {
    let now_utc = Utc::now();
    let local = Local::now();
    let target = now_utc.with_timezone(&tz);

    let local_off = local.offset().fix().local_minus_utc();
    let target_off = target.offset().fix().local_minus_utc();
    let diff_mins = (target_off - local_off) / 60;
    let diff_str = format_offset_diff(diff_mins);

    let day_str = day_relation(local.date_naive(), target.date_naive());
    let headline = target.format("%-I:%M %p").to_string();
    let date_24 = target.format("%H:%M · %a, %b %-d").to_string();
    TimeAnswer {
        copy_raw: target.format("%Y-%m-%d %H:%M %Z").to_string(),
        headline,
        left_label: format!("{} ({})", name, target.format("%Z")),
        subtitle: format!("{} · {} · {}", date_24, day_str, diff_str),
    }
}

fn convert_time(lhs: &str, target_tz: Tz, target_name: &str) -> Option<TimeAnswer> {
    let parts: Vec<&str> = lhs.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }

    // Try matching time at the start (1 or 2 tokens: "3pm" or "3:30 pm") + optional source tz
    let (naive_time, tz_tokens) = if parts.len() >= 2 && matches!(parts[1], "am" | "pm") {
        let joined = format!("{}{}", parts[0], parts[1]);
        (parse_clock_time(&joined)?, &parts[2..])
    } else {
        (parse_clock_time(parts[0])?, &parts[1..])
    };

    let (src_dt, src_label) = if tz_tokens.is_empty() {
        let today = Local::now().date_naive();
        let naive = today.and_time(naive_time);
        let dt = Local.from_local_datetime(&naive).earliest()?;
        (dt.with_timezone(&Utc), format!("{} Local", dt.format("%-I:%M %p")))
    } else {
        let tz_query = tz_tokens.join(" ");
        let (src_tz, src_name) = resolve_tz(&tz_query)?;
        let today = Utc::now().with_timezone(&src_tz).date_naive();
        let naive = today.and_time(naive_time);
        let dt = src_tz.from_local_datetime(&naive).earliest()?;
        (
            dt.with_timezone(&Utc),
            format!("{} {}", dt.format("%-I:%M %p"), src_name),
        )
    };

    let dst_dt = src_dt.with_timezone(&target_tz);
    let src_day = if tz_tokens.is_empty() {
        Local::now().date_naive()
    } else {
        let (src_tz, _) = resolve_tz(&tz_tokens.join(" "))?;
        src_dt.with_timezone(&src_tz).date_naive()
    };
    let day_str = day_relation(src_day, dst_dt.date_naive());
    let headline = dst_dt.format("%-I:%M %p").to_string();
    Some(TimeAnswer {
        copy_raw: dst_dt.format("%-I:%M %p %Z").to_string(),
        headline,
        left_label: format!("{} → {}", src_label, target_name),
        subtitle: format!(
            "{} {} · {} · Enter to copy",
            dst_dt.format("%H:%M"),
            dst_dt.format("%Z"),
            day_str
        ),
    })
}

fn parse_clock_time(s: &str) -> Option<NaiveTime> {
    let s = s.trim();
    let (core, is_pm, has_meridiem) = if let Some(c) = s.strip_suffix("pm") {
        (c, true, true)
    } else if let Some(c) = s.strip_suffix("am") {
        (c, false, true)
    } else {
        (s, false, false)
    };

    let (mut h, m): (u32, u32) = if let Some((hs, ms)) = core.split_once(':') {
        (hs.parse().ok()?, ms.parse().ok()?)
    } else if has_meridiem {
        (core.parse().ok()?, 0)
    } else {
        return None;
    };

    if m >= 60 {
        return None;
    }
    if has_meridiem {
        if h == 0 || h > 12 {
            return None;
        }
        if is_pm && h != 12 {
            h += 12;
        } else if !is_pm && h == 12 {
            h = 0;
        }
    } else if h >= 24 {
        return None;
    }
    NaiveTime::from_hms_opt(h, m, 0)
}

fn format_offset_diff(diff_mins: i32) -> String {
    if diff_mins == 0 {
        return "Same offset".into();
    }
    let sign = if diff_mins > 0 { "+" } else { "−" };
    let abs = diff_mins.abs();
    let h = abs / 60;
    let m = abs % 60;
    if m == 0 {
        format!("{}{}h", sign, h)
    } else {
        format!("{}{}h {}m", sign, h, m)
    }
}

fn day_relation(base: chrono::NaiveDate, other: chrono::NaiveDate) -> &'static str {
    let d = other.num_days_from_ce() - base.num_days_from_ce();
    match d {
        -1 => "Yesterday",
        0 => "Today",
        1 => "Tomorrow",
        _ if d > 1 => "Later",
        _ => "Earlier",
    }
}

fn resolve_tz(s: &str) -> Option<(Tz, &'static str)> {
    let key = s.trim();
    let entry: (Tz, &'static str) = match key {
        "utc" | "gmt" | "z" => (chrono_tz::UTC, "UTC"),
        // US / Americas
        "pst" | "pdt" | "pt" | "pacific" | "sf" | "san francisco" | "la" | "los angeles"
        | "seattle" | "vancouver" | "cupertino" | "silicon valley" => {
            (chrono_tz::America::Los_Angeles, "Pacific")
        }
        "mst" | "mdt" | "mt" | "mountain" | "denver" | "salt lake" | "calgary" => {
            (chrono_tz::America::Denver, "Mountain")
        }
        "phoenix" | "arizona" => (chrono_tz::America::Phoenix, "Phoenix"),
        "cst" | "cdt" | "ct" | "central" | "chicago" | "austin" | "dallas" | "houston" => {
            (chrono_tz::America::Chicago, "Central")
        }
        "est" | "edt" | "et" | "eastern" | "nyc" | "new york" | "ny" | "boston" | "miami"
        | "dc" | "washington" | "toronto" | "montreal" | "atlanta" => {
            (chrono_tz::America::New_York, "Eastern")
        }
        "mexico" | "mexico city" | "cdmx" => (chrono_tz::America::Mexico_City, "Mexico City"),
        "sao paulo" | "brazil" | "rio" => (chrono_tz::America::Sao_Paulo, "São Paulo"),
        "buenos aires" | "argentina" => (chrono_tz::America::Argentina::Buenos_Aires, "Buenos Aires"),
        "hawaii" | "hst" | "honolulu" => (chrono_tz::Pacific::Honolulu, "Honolulu"),
        "alaska" | "akst" | "akdt" | "anchorage" => (chrono_tz::America::Anchorage, "Anchorage"),
        // Europe
        "london" | "uk" | "bst" | "dublin" | "lisbon" => (chrono_tz::Europe::London, "London"),
        "cet" | "cest" | "paris" | "berlin" | "amsterdam" | "madrid" | "rome" | "zurich"
        | "munich" | "vienna" | "prague" | "warsaw" | "stockholm" | "oslo" | "copenhagen"
        | "brussels" | "frankfurt" => (chrono_tz::Europe::Berlin, "Central Europe"),
        "eet" | "eest" | "athens" | "helsinki" | "bucharest" | "kyiv" | "sofia" | "tallinn" => {
            (chrono_tz::Europe::Helsinki, "Eastern Europe")
        }
        "istanbul" | "turkey" | "trt" => (chrono_tz::Europe::Istanbul, "Istanbul"),
        "moscow" | "msk" => (chrono_tz::Europe::Moscow, "Moscow"),
        "reykjavik" | "iceland" => (chrono_tz::Atlantic::Reykjavik, "Reykjavík"),
        // Middle East / Africa
        "dubai" | "gst" | "uae" | "abu dhabi" => (chrono_tz::Asia::Dubai, "Dubai"),
        "riyadh" => (chrono_tz::Asia::Riyadh, "Riyadh"),
        "tel aviv" | "israel" | "jerusalem" => (chrono_tz::Asia::Jerusalem, "Tel Aviv"),
        "cairo" => (chrono_tz::Africa::Cairo, "Cairo"),
        "johannesburg" | "cape town" | "sast" => (chrono_tz::Africa::Johannesburg, "Johannesburg"),
        "lagos" => (chrono_tz::Africa::Lagos, "Lagos"),
        // Asia / Pacific
        "ist" | "india" | "mumbai" | "delhi" | "bangalore" | "bengaluru" => {
            (chrono_tz::Asia::Kolkata, "India")
        }
        "bangkok" | "vietnam" | "hanoi" | "jakarta" => (chrono_tz::Asia::Bangkok, "Bangkok"),
        "singapore" | "sgt" | "hk" | "hong kong" | "hkt" | "taipei" | "shanghai" | "beijing"
        | "china" | "manila" | "kuala lumpur" | "perth" => {
            (chrono_tz::Asia::Singapore, "Singapore / HK")
        }
        "tokyo" | "jst" | "japan" | "osaka" => (chrono_tz::Asia::Tokyo, "Tokyo"),
        "seoul" | "kst" | "korea" => (chrono_tz::Asia::Seoul, "Seoul"),
        "sydney" | "aest" | "aedt" | "melbourne" | "brisbane" => {
            (chrono_tz::Australia::Sydney, "Sydney")
        }
        "auckland" | "nzst" | "nzdt" | "new zealand" => (chrono_tz::Pacific::Auckland, "Auckland"),
        _ => {
            // Try direct IANA parse (e.g. "America/New_York")
            if let Ok(tz) = key.parse::<Tz>() {
                return Some((tz, tz.name()));
            }
            return None;
        }
    };
    Some(entry)
}
