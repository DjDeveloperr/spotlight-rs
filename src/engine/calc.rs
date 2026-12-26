use std::f64::consts::{E, PI, TAU};

#[derive(Debug, Clone)]
pub struct CalcAnswer {
    pub display: String,
    pub raw: String,
    pub expression: String,
    pub subtitle: String,
}

pub fn evaluate(query: &str) -> Option<CalcAnswer> {
    let q = query.trim();
    if q.is_empty() || q.len() > 160 {
        return None;
    }

    // 1. Base conversion: "0xff to dec", "255 to hex", "42 in bin", "0b101010"
    if let Some(ans) = eval_base_conversion(q) {
        return Some(ans);
    }

    // 2. Natural percentage phrasing: "20% of 450", "15% off 200", "450 + 15%", "120 - 20%"
    if let Some(ans) = eval_percentage(q) {
        return Some(ans);
    }

    // 3. Standard math expression (require at least one operator or function call so plain numbers don't trigger)
    let tokens = tokenize(q)?;
    let has_op_or_fn = tokens.iter().any(|t| {
        matches!(
            t,
            Tok::Plus
                | Tok::Minus
                | Tok::Star
                | Tok::Slash
                | Tok::Percent
                | Tok::Caret
                | Tok::Bang
                | Tok::Ident(_)
        )
    });
    if !has_op_or_fn {
        return None;
    }
    // Single bare identifier like "pi" or "e" shouldn't hijack app search like "e"
    if tokens.len() == 1 && matches!(tokens[0], Tok::Ident(_)) {
        return None;
    }

    let mut parser = Parser {
        toks: &tokens,
        pos: 0,
    };
    let val = parser.parse_expr()?;
    if parser.pos != tokens.len() || !val.is_finite() {
        return None;
    }

    let (display, raw) = format_number(val, 10);
    let pretty = prettify_expr(q);
    Some(CalcAnswer {
        display,
        raw,
        expression: pretty,
        subtitle: "Calculator · Enter to copy".into(),
    })
}

fn eval_base_conversion(q: &str) -> Option<CalcAnswer> {
    let low = q.to_ascii_lowercase();

    // Bare hex/bin/oct literal: "0xff", "0b10110"
    if low.starts_with("0x") && low.len() > 2 && low[2..].chars().all(|c| c.is_ascii_hexdigit() || c == '_') {
        let cleaned = low[2..].replace('_', "");
        let n = u128::from_str_radix(&cleaned, 16).ok()?;
        let disp = format_u128_commas(n);
        return Some(CalcAnswer {
            display: disp,
            raw: n.to_string(),
            expression: format!("{q} → Decimal"),
            subtitle: format!("Bin: 0b{:b} · Oct: 0o{:o}", n, n),
        });
    }
    if low.starts_with("0b") && low.len() > 2 && low[2..].chars().all(|c| matches!(c, '0' | '1' | '_')) {
        let cleaned = low[2..].replace('_', "");
        let n = u128::from_str_radix(&cleaned, 2).ok()?;
        let disp = format_u128_commas(n);
        return Some(CalcAnswer {
            display: disp,
            raw: n.to_string(),
            expression: format!("{q} → Decimal"),
            subtitle: format!("Hex: 0x{:X} · Oct: 0o{:o}", n, n),
        });
    }

    // "<expr> to/in hex|bin|oct|dec"
    let (lhs, rhs) = low
        .rsplit_once(" to ")
        .or_else(|| low.rsplit_once(" in "))?;
    let target = rhs.trim();
    if !matches!(target, "hex" | "bin" | "binary" | "oct" | "octal" | "dec" | "decimal") {
        return None;
    }
    let lhs = lhs.trim();
    let n: i128 = if let Some(h) = lhs.strip_prefix("0x") {
        i128::from_str_radix(&h.replace('_', ""), 16).ok()?
    } else if let Some(b) = lhs.strip_prefix("0b") {
        i128::from_str_radix(&b.replace('_', ""), 2).ok()?
    } else if let Some(o) = lhs.strip_prefix("0o") {
        i128::from_str_radix(&o.replace('_', ""), 8).ok()?
    } else {
        lhs.replace([',', '_'], "").parse::<i128>().ok()?
    };

    let (disp, label) = match target {
        "hex" => (format!("0x{:X}", n), "Hexadecimal"),
        "bin" | "binary" => (format!("0b{:b}", n), "Binary"),
        "oct" | "octal" => (format!("0o{:o}", n), "Octal"),
        "dec" | "decimal" => (format_i128_commas(n), "Decimal"),
        _ => return None,
    };
    Some(CalcAnswer {
        raw: disp.clone(),
        display: disp,
        expression: format!("{} → {}", lhs, label),
        subtitle: "Base Conversion · Enter to copy".into(),
    })
}

fn eval_percentage(q: &str) -> Option<CalcAnswer> {
    let low = q.to_ascii_lowercase();
    if let Some((left, right)) = low.split_once("% of ") {
        let pct: f64 = left.trim().replace(',', "").parse().ok()?;
        let base: f64 = right.trim().replace(',', "").parse().ok()?;
        let val = base * (pct / 100.0);
        let (display, raw) = format_number(val, 6);
        return Some(CalcAnswer {
            display,
            raw,
            expression: format!("{}% of {}", left.trim(), right.trim()),
            subtitle: "Percentage · Enter to copy".into(),
        });
    }
    if let Some((left, right)) = low.split_once("% off ") {
        let pct: f64 = left.trim().replace(',', "").parse().ok()?;
        let base: f64 = right.trim().replace(',', "").parse().ok()?;
        let val = base * (1.0 - pct / 100.0);
        let (display, raw) = format_number(val, 6);
        return Some(CalcAnswer {
            display,
            raw,
            expression: format!("{}% off {}", left.trim(), right.trim()),
            subtitle: format!("Saves {} · Enter to copy", format_number(base - val, 4).0),
        });
    }
    // "450 + 15%" or "120 - 20%"
    if low.ends_with('%') {
        let body = low.trim_end_matches('%').trim();
        if let Some((l, r)) = body.rsplit_once('+') {
            let base: f64 = l.trim().replace(',', "").parse().ok()?;
            let pct: f64 = r.trim().replace(',', "").parse().ok()?;
            let val = base * (1.0 + pct / 100.0);
            let (display, raw) = format_number(val, 6);
            return Some(CalcAnswer {
                display,
                raw,
                expression: format!("{} + {}%", l.trim(), r.trim()),
                subtitle: "Percentage · Enter to copy".into(),
            });
        }
        if let Some((l, r)) = body.rsplit_once('-') {
            let base: f64 = l.trim().replace(',', "").parse().ok()?;
            let pct: f64 = r.trim().replace(',', "").parse().ok()?;
            let val = base * (1.0 - pct / 100.0);
            let (display, raw) = format_number(val, 6);
            return Some(CalcAnswer {
                display,
                raw,
                expression: format!("{} − {}%", l.trim(), r.trim()),
                subtitle: "Percentage · Enter to copy".into(),
            });
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Bang,
    LParen,
    RParen,
    Comma,
}

fn tokenize(s: &str) -> Option<Vec<Tok>> {
    let mut out = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()) {
            let start = i;
            let mut has_dot = c == '.';
            i += 1;
            while i < chars.len() {
                let ch = chars[i];
                if ch.is_ascii_digit() || ch == '_' || ch == ',' {
                    i += 1;
                } else if ch == '.' && !has_dot {
                    has_dot = true;
                    i += 1;
                } else if (ch == 'e' || ch == 'E') && i + 1 < chars.len()
                    && (chars[i + 1].is_ascii_digit() || chars[i + 1] == '+' || chars[i + 1] == '-')
                {
                    i += 1;
                    if chars[i] == '+' || chars[i] == '-' {
                        i += 1;
                    }
                } else {
                    break;
                }
            }
            let raw: String = chars[start..i].iter().filter(|&&ch| ch != '_' && ch != ',').collect();
            let val: f64 = raw.parse().ok()?;
            // Support implicit multiplication: "2pi", "2(3+4)"
            out.push(Tok::Num(val));
            continue;
        }
        if c.is_ascii_alphabetic() || c == 'π' {
            if c == 'π' {
                out.push(Tok::Ident("pi".into()));
                i += 1;
                continue;
            }
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            let low = ident.to_ascii_lowercase();
            // Reject unknown identifiers immediately so words like "firefox" never parse as math
            if !is_known_math_ident(&low) {
                return None;
            }
            out.push(Tok::Ident(low));
            continue;
        }
        match c {
            '+' => out.push(Tok::Plus),
            '-' | '−' => out.push(Tok::Minus),
            '*' | '×' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    out.push(Tok::Caret);
                    i += 1;
                } else {
                    out.push(Tok::Star);
                }
            }
            '/' | '÷' => out.push(Tok::Slash),
            '%' => out.push(Tok::Percent),
            '^' => out.push(Tok::Caret),
            '!' => out.push(Tok::Bang),
            '(' => out.push(Tok::LParen),
            ')' => out.push(Tok::RParen),
            ',' => out.push(Tok::Comma),
            _ => return None,
        }
        i += 1;
    }
    if out.is_empty() {
        return None;
    }
    // Insert implicit multiplication tokens where natural: Num/RParen followed by LParen/Ident
    let mut expanded = Vec::with_capacity(out.len());
    for tok in out {
        if let Some(prev) = expanded.last() {
            let need_mul = matches!(prev, Tok::Num(_) | Tok::RParen | Tok::Bang)
                && matches!(tok, Tok::LParen | Tok::Ident(_));
            if need_mul {
                expanded.push(Tok::Star);
            }
        }
        expanded.push(tok);
    }
    Some(expanded)
}

fn is_known_math_ident(s: &str) -> bool {
    matches!(
        s,
        "pi" | "e"
            | "tau"
            | "phi"
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "sinh"
            | "cosh"
            | "tanh"
            | "sqrt"
            | "cbrt"
            | "abs"
            | "ln"
            | "log"
            | "log2"
            | "log10"
            | "exp"
            | "floor"
            | "ceil"
            | "round"
            | "min"
            | "max"
            | "pow"
            | "deg"
            | "rad"
    )
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<&Tok> {
        let t = self.toks.get(self.pos)?;
        self.pos += 1;
        Some(t)
    }

    fn parse_expr(&mut self) -> Option<f64> {
        let mut lhs = self.parse_term()?;
        while let Some(tok) = self.peek() {
            match tok {
                Tok::Plus => {
                    self.next();
                    lhs += self.parse_term()?;
                }
                Tok::Minus => {
                    self.next();
                    lhs -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<f64> {
        let mut lhs = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            match tok {
                Tok::Star => {
                    self.next();
                    lhs *= self.parse_unary()?;
                }
                Tok::Slash => {
                    self.next();
                    let rhs = self.parse_unary()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs /= rhs;
                }
                Tok::Percent => {
                    self.next();
                    let rhs = self.parse_unary()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs %= rhs;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<f64> {
        match self.peek() {
            Some(Tok::Plus) => {
                self.next();
                self.parse_unary()
            }
            Some(Tok::Minus) => {
                self.next();
                Some(-self.parse_unary()?)
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Option<f64> {
        let base = self.parse_postfix()?;
        if matches!(self.peek(), Some(Tok::Caret)) {
            self.next();
            let exp = self.parse_unary()?;
            return Some(base.powf(exp));
        }
        Some(base)
    }

    fn parse_postfix(&mut self) -> Option<f64> {
        let mut val = self.parse_primary()?;
        while matches!(self.peek(), Some(Tok::Bang)) {
            self.next();
            if val < 0.0 || val > 170.0 || val.fract() != 0.0 {
                return None;
            }
            let mut acc = 1.0_f64;
            for k in 2..=(val as u64) {
                acc *= k as f64;
            }
            val = acc;
        }
        Some(val)
    }

    fn parse_primary(&mut self) -> Option<f64> {
        match self.next()?.clone() {
            Tok::Num(v) => Some(v),
            Tok::LParen => {
                let v = self.parse_expr()?;
                if !matches!(self.next(), Some(Tok::RParen)) {
                    return None;
                }
                Some(v)
            }
            Tok::Ident(name) => match name.as_str() {
                "pi" => Some(PI),
                "e" => Some(E),
                "tau" => Some(TAU),
                "phi" => Some(1.618033988749895),
                func => {
                    if !matches!(self.next(), Some(Tok::LParen)) {
                        return None;
                    }
                    let mut args = vec![self.parse_expr()?];
                    while matches!(self.peek(), Some(Tok::Comma)) {
                        self.next();
                        args.push(self.parse_expr()?);
                    }
                    if !matches!(self.next(), Some(Tok::RParen)) {
                        return None;
                    }
                    apply_fn(func, &args)
                }
            },
            _ => None,
        }
    }
}

fn apply_fn(name: &str, args: &[f64]) -> Option<f64> {
    let a = *args.first()?;
    match (name, args.len()) {
        ("sin", 1) => Some(a.sin()),
        ("cos", 1) => Some(a.cos()),
        ("tan", 1) => Some(a.tan()),
        ("asin", 1) => Some(a.asin()),
        ("acos", 1) => Some(a.acos()),
        ("atan", 1) => Some(a.atan()),
        ("sinh", 1) => Some(a.sinh()),
        ("cosh", 1) => Some(a.cosh()),
        ("tanh", 1) => Some(a.tanh()),
        ("sqrt", 1) => Some(a.sqrt()),
        ("cbrt", 1) => Some(a.cbrt()),
        ("abs", 1) => Some(a.abs()),
        ("ln", 1) => Some(a.ln()),
        ("log" | "log10", 1) => Some(a.log10()),
        ("log2", 1) => Some(a.log2()),
        ("exp", 1) => Some(a.exp()),
        ("floor", 1) => Some(a.floor()),
        ("ceil", 1) => Some(a.ceil()),
        ("round", 1) => Some(a.round()),
        ("deg", 1) => Some(a.to_degrees()),
        ("rad", 1) => Some(a.to_radians()),
        ("pow", 2) => Some(a.powf(args[1])),
        ("min", _) => args.iter().copied().reduce(f64::min),
        ("max", _) => args.iter().copied().reduce(f64::max),
        _ => None,
    }
}

fn prettify_expr(q: &str) -> String {
    q.replace('*', " × ").replace('/', " ÷ ").replace("  ", " ").trim().to_string()
}

pub fn format_number(v: f64, max_decimals: usize) -> (String, String) {
    if v.abs() < 1e-12 {
        return ("0".into(), "0".into());
    }
    if v.abs() >= 1e15 || (v.abs() < 1e-6 && v != 0.0) {
        let s = format!("{:.6e}", v);
        return (s.clone(), s);
    }
    let rounded = if (v - v.round()).abs() < 1e-9 {
        v.round()
    } else {
        v
    };
    if rounded.fract() == 0.0 && rounded.abs() < 1e15 {
        let n = rounded as i128;
        return (format_i128_commas(n), n.to_string());
    }
    let s = format!("{:.prec$}", rounded, prec = max_decimals);
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    let raw = trimmed.to_string();
    let display = if let Some((int_part, frac_part)) = trimmed.split_once('.') {
        let neg = int_part.starts_with('-');
        let digits = int_part.trim_start_matches('-');
        let formatted_int = add_commas(digits);
        if neg {
            format!("-{}.{}", formatted_int, frac_part)
        } else {
            format!("{}.{}", formatted_int, frac_part)
        }
    } else {
        raw.clone()
    };
    (display, raw)
}

fn format_u128_commas(n: u128) -> String {
    add_commas(&n.to_string())
}

fn format_i128_commas(n: i128) -> String {
    if n < 0 {
        format!("-{}", add_commas(&n.unsigned_abs().to_string()))
    } else {
        add_commas(&n.to_string())
    }
}

fn add_commas(digits: &str) -> String {
    let bytes = digits.as_bytes();
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn basic_math() {
        assert_eq!(evaluate("24 * 365").unwrap().display, "8,760");
        assert_eq!(evaluate("20% of 450").unwrap().display, "90");
        assert_eq!(evaluate("0xff").unwrap().display, "255");
        assert_eq!(evaluate("255 to hex").unwrap().display, "0xFF");
        assert_eq!(evaluate("sqrt(144) + 2^3").unwrap().display, "20");
        assert!(evaluate("firefox").is_none());
    }
}
