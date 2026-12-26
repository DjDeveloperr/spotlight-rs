use crate::config;
use crate::engine::calc::format_number;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct ConvertAnswer {
    pub from_display: String,
    pub to_display: String,
    pub copy_raw: String,
    pub subtitle: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedRates {
    updated_unix: u64,
    rates: HashMap<String, f64>, // 1 USD -> X currency
}

pub struct CurrencyStore {
    inner: Arc<RwLock<CachedRates>>,
}

impl CurrencyStore {
    pub fn new() -> Self {
        let initial = load_cached_rates().unwrap_or_else(fallback_rates);
        let store = Self {
            inner: Arc::new(RwLock::new(initial)),
        };
        store.refresh_if_stale();
        store
    }

    fn refresh_if_stale(&self) {
        let now = now_unix();
        let stale = self
            .inner
            .read()
            .map(|r| now.saturating_sub(r.updated_unix) > 6 * 3600)
            .unwrap_or(true);
        if !stale {
            return;
        }
        let shared = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            if let Some(fresh) = fetch_live_rates() {
                save_cached_rates(&fresh);
                if let Ok(mut guard) = shared.write() {
                    *guard = fresh;
                }
            }
        });
    }

    pub fn convert(&self, amount: f64, from: &str, to: &str) -> Option<(f64, bool)> {
        let guard = self.inner.read().ok()?;
        let r_from = *guard.rates.get(from)?;
        let r_to = *guard.rates.get(to)?;
        if r_from <= 0.0 || r_to <= 0.0 {
            return None;
        }
        let live = guard.updated_unix > 0;
        Some((amount / r_from * r_to, live))
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_cached_rates() -> Option<CachedRates> {
    let path = config::cache_dir().join("currency_rates.json");
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_cached_rates(rates: &CachedRates) {
    let dir = config::cache_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(json) = serde_json::to_string_pretty(rates) {
        let _ = std::fs::write(dir.join("currency_rates.json"), json);
    }
}

fn fetch_live_rates() -> Option<CachedRates> {
    let resp = ureq::get("https://open.er-api.com/v6/latest/USD")
        .timeout(std::time::Duration::from_secs(5))
        .call()
        .ok()?;
    let val: serde_json::Value = resp.into_json().ok()?;
    let obj = val.get("rates")?.as_object()?;
    let mut map = HashMap::with_capacity(obj.len());
    for (k, v) in obj {
        if let Some(f) = v.as_f64() {
            map.insert(k.to_ascii_uppercase(), f);
        }
    }
    if map.len() < 10 {
        return None;
    }
    Some(CachedRates {
        updated_unix: now_unix(),
        rates: map,
    })
}

fn fallback_rates() -> CachedRates {
    let pairs: &[(&str, f64)] = &[
        ("USD", 1.0),
        ("EUR", 0.92),
        ("GBP", 0.79),
        ("JPY", 155.0),
        ("CAD", 1.40),
        ("AUD", 1.54),
        ("CHF", 0.88),
        ("CNY", 7.25),
        ("INR", 84.5),
        ("KRW", 1400.0),
        ("BRL", 5.80),
        ("MXN", 20.2),
        ("SEK", 10.9),
        ("NOK", 11.1),
        ("DKK", 6.86),
        ("PLN", 4.02),
        ("CZK", 23.4),
        ("HKD", 7.78),
        ("SGD", 1.34),
        ("NZD", 1.69),
        ("TRY", 34.5),
        ("ZAR", 18.1),
        ("AED", 3.67),
        ("SAR", 3.75),
        ("TWD", 32.4),
        ("THB", 34.5),
        ("PHP", 58.6),
        ("IDR", 15900.0),
        ("VND", 25400.0),
        ("ILS", 3.72),
        ("UAH", 41.3),
    ];
    let mut rates = HashMap::new();
    for &(k, v) in pairs {
        rates.insert(k.to_string(), v);
    }
    CachedRates {
        updated_unix: 0,
        rates,
    }
}

pub fn evaluate(query: &str, currencies: &CurrencyStore) -> Option<ConvertAnswer> {
    let q = query.trim();
    if q.is_empty() || q.len() > 100 {
        return None;
    }
    let low = q.to_ascii_lowercase();
    let (left, right) = low
        .rsplit_once(" to ")
        .or_else(|| low.rsplit_once(" in "))
        .or_else(|| low.rsplit_once(" as "))
        .or_else(|| low.rsplit_once(" -> "))?;

    let (val, from_raw) = parse_amount_and_unit(left.trim())?;
    let to_raw = right.trim();
    if to_raw.is_empty() {
        return None;
    }

    // 1. Try currency conversion
    if let (Some(c_from), Some(c_to)) = (normalize_currency(&from_raw), normalize_currency(to_raw))
        && c_from != c_to
        && let Some((out, live)) = currencies.convert(val, c_from, c_to)
    {
        let dec = if out.abs() >= 1000.0 && c_to == "JPY" { 0 } else { 2 };
        let (to_num, to_raw_num) = format_number(out, dec);
        let (from_num, _) = format_number(val, 4);
        let (rate_disp, _) = format_number(out / val.max(1e-12), 4);
        let tag = if live { "Live rate" } else { "Offline rate" };
        return Some(ConvertAnswer {
            from_display: format!("{} {}", from_num, c_from),
            to_display: format!("{} {}", to_num, c_to),
            copy_raw: to_raw_num,
            subtitle: format!("1 {} = {} {} · {} · Enter to copy", c_from, rate_disp, c_to, tag),
        });
    }

    // 2. Try temperature conversion
    if let (Some(tf), Some(tt)) = (parse_temp_unit(&from_raw), parse_temp_unit(to_raw))
        && tf != tt
    {
        let c = match tf {
            Temp::C => val,
            Temp::F => (val - 32.0) * 5.0 / 9.0,
            Temp::K => val - 273.15,
        };
        let out = match tt {
            Temp::C => c,
            Temp::F => c * 9.0 / 5.0 + 32.0,
            Temp::K => c + 273.15,
        };
        let (from_num, _) = format_number(val, 4);
        let (to_num, to_raw_num) = format_number(out, 2);
        return Some(ConvertAnswer {
            from_display: format!("{} {}", from_num, tf.symbol()),
            to_display: format!("{} {}", to_num, tt.symbol()),
            copy_raw: to_raw_num,
            subtitle: "Temperature · Enter to copy".into(),
        });
    }

    // 3. Try linear physical units
    if let (Some(uf), Some(ut)) = (parse_unit(&from_raw), parse_unit(to_raw))
        && uf.dim == ut.dim
        && uf.symbol != ut.symbol
    {
        let out = val * uf.to_base / ut.to_base;
        let (from_num, _) = format_number(val, 4);
        let (to_num, to_raw_num) = format_number(out, 4);
        return Some(ConvertAnswer {
            from_display: format!("{} {}", from_num, uf.symbol),
            to_display: format!("{} {}", to_num, ut.symbol),
            copy_raw: to_raw_num,
            subtitle: format!("{} · Enter to copy", uf.dim.label()),
        });
    }

    None
}

fn parse_amount_and_unit(s: &str) -> Option<(f64, String)> {
    // Support leading currency symbols: "$150", "€50", "£20", "¥5000"
    let prefix_currency = if let Some(rest) = s.strip_prefix('$') {
        Some(("usd", rest))
    } else if let Some(rest) = s.strip_prefix('€') {
        Some(("eur", rest))
    } else if let Some(rest) = s.strip_prefix('£') {
        Some(("gbp", rest))
    } else if let Some(rest) = s.strip_prefix('¥') {
        Some(("jpy", rest))
    } else if let Some(rest) = s.strip_prefix('₹') {
        Some(("inr", rest))
    } else {
        None
    };

    if let Some((cur, rest)) = prefix_currency {
        let num_str = rest.trim().replace([',', '_'], "");
        let v: f64 = num_str.parse().ok()?;
        return Some((v, cur.to_string()));
    }

    let bytes = s.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'-' || bytes[i] == b'+') {
        i += 1;
    }
    let num_start = i;
    while i < bytes.len()
        && (bytes[i].is_ascii_digit() || bytes[i] == b'.' || bytes[i] == b',' || bytes[i] == b'_')
    {
        i += 1;
    }
    if i == num_start {
        return None;
    }
    let num_str = s[..i].replace([',', '_'], "");
    let v: f64 = num_str.parse().ok()?;
    let unit = s[i..].trim().to_string();
    if unit.is_empty() {
        return None;
    }
    Some((v, unit))
}

fn normalize_currency(s: &str) -> Option<&'static str> {
    match s.trim() {
        "usd" | "dollar" | "dollars" | "$" | "us$" => Some("USD"),
        "eur" | "euro" | "euros" | "€" => Some("EUR"),
        "gbp" | "pound" | "pounds" | "£" => Some("GBP"),
        "jpy" | "yen" | "¥" => Some("JPY"),
        "cad" | "ca$" => Some("CAD"),
        "aud" | "au$" => Some("AUD"),
        "chf" | "franc" | "francs" => Some("CHF"),
        "cny" | "rmb" | "yuan" => Some("CNY"),
        "inr" | "rupee" | "rupees" | "₹" => Some("INR"),
        "krw" | "won" => Some("KRW"),
        "brl" | "real" | "reais" => Some("BRL"),
        "mxn" | "peso" | "pesos" => Some("MXN"),
        "sek" => Some("SEK"),
        "nok" => Some("NOK"),
        "dkk" => Some("DKK"),
        "pln" => Some("PLN"),
        "czk" => Some("CZK"),
        "hkd" => Some("HKD"),
        "sgd" => Some("SGD"),
        "nzd" => Some("NZD"),
        "try" => Some("TRY"),
        "zar" => Some("ZAR"),
        "aed" => Some("AED"),
        "sar" => Some("SAR"),
        "twd" => Some("TWD"),
        "thb" => Some("THB"),
        "php" => Some("PHP"),
        "idr" => Some("IDR"),
        "vnd" => Some("VND"),
        "ils" => Some("ILS"),
        "uah" => Some("UAH"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Temp {
    C,
    F,
    K,
}

impl Temp {
    fn symbol(self) -> &'static str {
        match self {
            Temp::C => "°C",
            Temp::F => "°F",
            Temp::K => "K",
        }
    }
}

fn parse_temp_unit(s: &str) -> Option<Temp> {
    match s.trim().trim_start_matches('°') {
        "c" | "celsius" | "centigrade" => Some(Temp::C),
        "f" | "fahrenheit" => Some(Temp::F),
        "k" | "kelvin" => Some(Temp::K),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dim {
    Length,
    Mass,
    Volume,
    Area,
    Speed,
    Data,
    Time,
}

impl Dim {
    fn label(self) -> &'static str {
        match self {
            Dim::Length => "Length",
            Dim::Mass => "Mass",
            Dim::Volume => "Volume",
            Dim::Area => "Area",
            Dim::Speed => "Speed",
            Dim::Data => "Data Size",
            Dim::Time => "Duration",
        }
    }
}

struct UnitDef {
    dim: Dim,
    symbol: &'static str,
    to_base: f64,
}

fn parse_unit(s: &str) -> Option<UnitDef> {
    let u = |dim, symbol, to_base| Some(UnitDef { dim, symbol, to_base });
    match s.trim() {
        // Length (base: meter)
        "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => u(Dim::Length, "mm", 0.001),
        "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" => u(Dim::Length, "cm", 0.01),
        "m" | "meter" | "meters" | "metre" | "metres" => u(Dim::Length, "m", 1.0),
        "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" => u(Dim::Length, "km", 1000.0),
        "in" | "inch" | "inches" => u(Dim::Length, "in", 0.0254),
        "ft" | "foot" | "feet" => u(Dim::Length, "ft", 0.3048),
        "yd" | "yard" | "yards" => u(Dim::Length, "yd", 0.9144),
        "mi" | "mile" | "miles" => u(Dim::Length, "mi", 1609.344),
        "nmi" => u(Dim::Length, "nmi", 1852.0),

        // Mass (base: kilogram)
        "mg" | "milligram" | "milligrams" => u(Dim::Mass, "mg", 1e-6),
        "g" | "gram" | "grams" => u(Dim::Mass, "g", 0.001),
        "kg" | "kilogram" | "kilograms" | "kilo" | "kilos" => u(Dim::Mass, "kg", 1.0),
        "oz" | "ounce" | "ounces" => u(Dim::Mass, "oz", 0.028349523125),
        "lb" | "lbs" | "pound" | "pounds" => u(Dim::Mass, "lb", 0.45359237),
        "st" | "stone" => u(Dim::Mass, "st", 6.35029318),
        "t" | "tonne" | "tonnes" => u(Dim::Mass, "t", 1000.0),

        // Volume (base: liter)
        "ml" | "milliliter" | "milliliters" => u(Dim::Volume, "mL", 0.001),
        "l" | "liter" | "liters" | "litre" | "litres" => u(Dim::Volume, "L", 1.0),
        "tsp" | "teaspoon" | "teaspoons" => u(Dim::Volume, "tsp", 0.00492892159),
        "tbsp" | "tablespoon" | "tablespoons" => u(Dim::Volume, "tbsp", 0.0147867648),
        "floz" | "fl oz" => u(Dim::Volume, "fl oz", 0.0295735296),
        "cup" | "cups" => u(Dim::Volume, "cup", 0.2365882365),
        "pt" | "pint" | "pints" => u(Dim::Volume, "pt", 0.473176473),
        "qt" | "quart" | "quarts" => u(Dim::Volume, "qt", 0.946352946),
        "gal" | "gallon" | "gallons" => u(Dim::Volume, "gal", 3.785411784),

        // Area (base: m^2)
        "sqm" | "m2" | "m²" => u(Dim::Area, "m²", 1.0),
        "sqft" | "ft2" | "ft²" => u(Dim::Area, "ft²", 0.09290304),
        "acre" | "acres" => u(Dim::Area, "acre", 4046.8564224),
        "ha" | "hectare" | "hectares" => u(Dim::Area, "ha", 10000.0),

        // Speed (base: m/s)
        "m/s" | "mps" => u(Dim::Speed, "m/s", 1.0),
        "km/h" | "kmh" | "kph" => u(Dim::Speed, "km/h", 1.0 / 3.6),
        "mph" => u(Dim::Speed, "mph", 0.44704),
        "kn" | "kt" | "knot" | "knots" => u(Dim::Speed, "kn", 0.514444444),

        // Data (base: byte)
        "b" | "byte" | "bytes" => u(Dim::Data, "B", 1.0),
        "kb" => u(Dim::Data, "KB", 1e3),
        "mb" => u(Dim::Data, "MB", 1e6),
        "gb" => u(Dim::Data, "GB", 1e9),
        "tb" => u(Dim::Data, "TB", 1e12),
        "kib" => u(Dim::Data, "KiB", 1024.0),
        "mib" => u(Dim::Data, "MiB", 1048576.0),
        "gib" => u(Dim::Data, "GiB", 1073741824.0),
        "tib" => u(Dim::Data, "TiB", 1099511627776.0),

        // Time (base: second)
        "ms" | "millisecond" | "milliseconds" => u(Dim::Time, "ms", 0.001),
        "s" | "sec" | "secs" | "second" | "seconds" => u(Dim::Time, "s", 1.0),
        "min" | "mins" | "minute" | "minutes" => u(Dim::Time, "min", 60.0),
        "h" | "hr" | "hrs" | "hour" | "hours" => u(Dim::Time, "hr", 3600.0),
        "d" | "day" | "days" => u(Dim::Time, "days", 86400.0),
        "wk" | "week" | "weeks" => u(Dim::Time, "wk", 604800.0),
        "yr" | "year" | "years" => u(Dim::Time, "yr", 31557600.0),

        _ => None,
    }
}
