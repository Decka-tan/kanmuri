// Calculator (as typing a sum in Chrome's address bar): the answer while you
// type. Pure: no I/O. Numbers read the Indonesian way too ("15.000" is fifteen
// thousand, "2,5" two and a half, "15rb", "2jt"), and an amount with a currency
// ("15.000 jpy", "1jt idr to jpy") converts with the rates the app hands in.

use std::collections::HashMap;

/// What the page shows under the input: the answer, and a line about it
/// ("¥15.000 · 1 JPY = Rp104,2 · 21 Nov"). None: nothing to show (empty, a
/// lone number, or not a sum).
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub value: String,
    pub detail: String,
    /// What Enter copies: the answer as a plain number ("1234567,5").
    pub copy: String,
}

/// Rates as units per 1 EUR (ECB, via Frankfurter), EUR itself 1, and the day they are of.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rates {
    pub per_eur: HashMap<String, f64>,
    pub date: String,
}

/// A word for a currency → its code.
pub fn currency(word: &str) -> Option<&'static str> {
    Some(match word.to_ascii_lowercase().as_str() {
        "idr" | "rp" | "rupiah" => "IDR",
        "jpy" | "yen" | "¥" | "円" => "JPY",
        "cny" | "rmb" | "yuan" | "元" => "CNY",
        "usd" | "$" | "dollar" | "dolar" => "USD",
        "hkd" => "HKD",
        "krw" | "won" => "KRW",
        "sgd" => "SGD",
        "myr" | "ringgit" => "MYR",
        "eur" | "€" | "euro" => "EUR",
        "gbp" | "£" => "GBP",
        "thb" | "baht" => "THB",
        "aud" => "AUD",
        _ => return None,
    })
}

fn symbol(code: &str) -> &'static str {
    match code {
        "IDR" => "Rp",
        "JPY" => "¥",
        "CNY" => "CN¥",
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "KRW" => "₩",
        "HKD" => "HK$",
        "SGD" => "S$",
        "MYR" => "RM",
        "THB" => "฿",
        "AUD" => "A$",
        _ => "",
    }
}

/// The currency asked about in `input`, if any (so the app fetches rates only then).
pub fn wants_rates(input: &str) -> bool {
    split_currency(input).is_some_and(|(_, from, _)| from.is_some())
}

/// "15.000 jpy to idr" → ("15.000", Some("JPY"), Some("IDR")). A currency word
/// may sit before or after the amount ("¥15000", "rp 2jt", "15000 yen").
fn split_currency(input: &str) -> Option<(String, Option<&'static str>, Option<&'static str>)> {
    let lower = input.trim().to_lowercase();
    let (left, to) = match [" to ", " in ", " ke ", " -> ", " = ", "->", "="].iter().find_map(|sep| lower.split_once(sep)) {
        Some((l, r)) => (l.trim().to_string(), Some(currency(r.trim())?)),
        None => (lower.clone(), None),
    };
    let mut words: Vec<String> = left.split_whitespace().map(str::to_string).collect();
    let mut from = None;
    // A symbol glued to the number: "¥15000", "$12", "rp15.000".
    for (sym, code) in [("¥", "JPY"), ("$", "USD"), ("€", "EUR"), ("£", "GBP"), ("rp", "IDR")] {
        if let Some(first) = words.first_mut() {
            if first.len() > sym.len() && first.starts_with(sym) && first[sym.len()..].starts_with(|c: char| c.is_ascii_digit()) {
                *first = first[sym.len()..].to_string();
                from = Some(code);
            }
        }
    }
    if from.is_none() {
        if let Some(c) = words.last().and_then(|w| currency(w)) {
            words.pop();
            from = Some(c);
        } else if let Some(c) = words.first().and_then(|w| currency(w)) {
            words.remove(0);
            from = Some(c);
        }
    }
    if to.is_some() && from.is_none() {
        return None;
    }
    Some((words.join(" "), from, to))
}

/// The answer to `input`, or None.
pub fn answer(input: &str, rates: Option<&Rates>) -> Option<Answer> {
    let (expr, from, to) = split_currency(input)?;
    let tokens = lex(&expr)?;
    let mut p = Parser { t: &tokens, i: 0 };
    let v = p.expr()?;
    if p.i != tokens.len() || !v.is_finite() {
        return None;
    }
    let Some(from) = from else {
        // A lone number is no sum (Chrome shows nothing for it either).
        if !tokens.iter().any(|t| matches!(t, Tok::Op(_) | Tok::Pct)) {
            return None;
        }
        let s = number(v, 10);
        return Some(Answer { value: s.clone(), detail: String::new(), copy: s });
    };
    let to = to.unwrap_or(if from == "IDR" { "JPY" } else { "IDR" });
    let r = rates?;
    let (a, b) = (r.per_eur.get(from).copied().or((from == "EUR").then_some(1.0))?, r.per_eur.get(to).copied().or((to == "EUR").then_some(1.0))?);
    let out = v / a * b;
    let unit = 1.0 / a * b;
    let digits = |code: &str| if matches!(code, "IDR" | "JPY" | "KRW") { 0 } else { 2 };
    let copy = number(round(out, digits(to)), 10);
    let day = short_date(&r.date);
    Some(Answer {
        value: format!("{}{}", symbol(to), number(round(out, digits(to)), 10)),
        detail: format!("{}{} · 1 {from} = {}{} · {day}", symbol(from), number(v, 10), symbol(to), number(unit, if unit >= 1.0 { 2 } else { 4 })),
        copy,
    })
}

fn round(v: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    (v * m).round() / m
}

/// "2026-11-20" → "20 Nov".
fn short_date(d: &str) -> String {
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut p = d.split('-');
    let (_, m, day) = (p.next(), p.next().and_then(|m| m.parse::<usize>().ok()), p.next().and_then(|d| d.parse::<u32>().ok()));
    match (m, day) {
        (Some(m), Some(day)) if (1..=12).contains(&m) => format!("{day} {}", M[m - 1]),
        _ => d.to_string(),
    }
}

/// Indonesian style: "1.234.567,89", at most `max_dec` decimals, no trailing zeros.
pub fn number(v: f64, max_dec: usize) -> String {
    let neg = v < 0.0;
    let s = format!("{:.*}", max_dec, v.abs());
    let (int, dec) = s.split_once('.').unwrap_or((&s, ""));
    let dec = dec.trim_end_matches('0');
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push('.');
        }
        grouped.push(c);
    }
    let mut out = if neg && (grouped != "0" || !dec.is_empty()) { format!("-{grouped}") } else { grouped };
    if !dec.is_empty() {
        out.push(',');
        out.push_str(dec);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tok {
    Num(f64),
    Op(char),
    Pct,
    Open,
    Close,
}

/// A number the way people type it: "15.000" / "15,000" (a separator before
/// exactly three digits groups thousands, unless the whole part is 0), "2,5" /
/// "2.5" decimals, then "rb"/"k"/"ribu", "jt"/"juta", "m"/"miliar".
fn read_number(s: &[char], i: &mut usize) -> Option<f64> {
    let start = *i;
    let mut int = String::new();
    let mut dec = String::new();
    let mut in_dec = false;
    while *i < s.len() {
        let c = s[*i];
        if c.is_ascii_digit() {
            if in_dec { dec.push(c) } else { int.push(c) }
            *i += 1;
        } else if (c == '.' || c == ',') && !in_dec && *i + 1 < s.len() && s[*i + 1].is_ascii_digit() {
            let run = s[*i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
            let grouping = run == 3 && int != "0" && !int.is_empty();
            if !grouping {
                in_dec = true;
            }
            *i += 1;
        } else {
            break;
        }
    }
    if *i == start || int.is_empty() && dec.is_empty() {
        return None;
    }
    let mut v: f64 = format!("{}.{}", if int.is_empty() { "0" } else { &int }, if dec.is_empty() { "0" } else { &dec }).parse().ok()?;
    let rest: String = s[*i..].iter().take_while(|c| c.is_alphabetic()).collect::<String>().to_lowercase();
    let mult = [("miliar", 1e9), ("juta", 1e6), ("ribu", 1e3), ("rb", 1e3), ("jt", 1e6), ("k", 1e3), ("m", 1e9)].iter().find(|(w, _)| rest == *w).map(|(w, m)| (w.len(), *m));
    if let Some((len, m)) = mult {
        v *= m;
        *i += len;
    }
    Some(v)
}

fn lex(expr: &str) -> Option<Vec<Tok>> {
    let s: Vec<char> = expr.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        match c {
            ' ' => i += 1,
            '0'..='9' | '.' | ',' => out.push(Tok::Num(read_number(&s, &mut i)?)),
            '+' | '-' | '*' | '/' | '^' => {
                out.push(Tok::Op(c));
                i += 1;
            }
            'x' | 'X' | '×' | '·' => {
                out.push(Tok::Op('*'));
                i += 1;
            }
            ':' | '÷' => {
                out.push(Tok::Op('/'));
                i += 1;
            }
            '%' => {
                out.push(Tok::Pct);
                i += 1;
            }
            '(' => {
                out.push(Tok::Open);
                i += 1;
            }
            ')' => {
                out.push(Tok::Close);
                i += 1;
            }
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

struct Parser<'a> {
    t: &'a [Tok],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<Tok> {
        self.t.get(self.i).copied()
    }

    /// a + b, a - b; "a + 10%" / "a - 10%" take that share of a (as Google does).
    fn expr(&mut self) -> Option<f64> {
        let mut v = self.term()?;
        while let Some(Tok::Op(op @ ('+' | '-'))) = self.peek() {
            self.i += 1;
            let at = self.i;
            let r = self.term()?;
            let pct = self.i == at + 2 && matches!(self.t.get(at + 1), Some(Tok::Pct)) && matches!(self.t.get(at), Some(Tok::Num(_)));
            let r = if pct { v * r } else { r };
            v = if op == '+' { v + r } else { v - r };
        }
        Some(v)
    }

    fn term(&mut self) -> Option<f64> {
        let mut v = self.power()?;
        loop {
            match self.peek() {
                Some(Tok::Op('*')) => {
                    self.i += 1;
                    v *= self.power()?;
                }
                Some(Tok::Op('/')) => {
                    self.i += 1;
                    let d = self.power()?;
                    if d == 0.0 {
                        return None;
                    }
                    v /= d;
                }
                // "2(3+4)", "(1+2)(3+4)": side by side multiplies.
                Some(Tok::Open) => v *= self.power()?,
                _ => return Some(v),
            }
        }
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.unary()?;
        if self.peek() == Some(Tok::Op('^')) {
            self.i += 1;
            return Some(base.powf(self.power()?));
        }
        Some(base)
    }

    fn unary(&mut self) -> Option<f64> {
        match self.peek() {
            Some(Tok::Op('-')) => {
                self.i += 1;
                Some(-self.unary()?)
            }
            Some(Tok::Op('+')) => {
                self.i += 1;
                self.unary()
            }
            _ => self.postfix(),
        }
    }

    fn postfix(&mut self) -> Option<f64> {
        let mut v = self.primary()?;
        while self.peek() == Some(Tok::Pct) {
            self.i += 1;
            v /= 100.0;
        }
        Some(v)
    }

    fn primary(&mut self) -> Option<f64> {
        match self.peek()? {
            Tok::Num(n) => {
                self.i += 1;
                Some(n)
            }
            Tok::Open => {
                self.i += 1;
                let v = self.expr()?;
                // A bracket left open while typing counts as closed.
                if self.peek() == Some(Tok::Close) {
                    self.i += 1;
                }
                Some(v)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Option<String> {
        answer(s, None).map(|a| a.value)
    }

    fn rates() -> Rates {
        let per_eur = [("IDR", 18_000.0), ("JPY", 160.0), ("CNY", 7.5), ("USD", 1.1)].iter().map(|(k, v)| (k.to_string(), *v)).collect();
        Rates { per_eur, date: "2026-11-20".into() }
    }

    #[test]
    fn sums_like_chrome() {
        assert_eq!(v("1+2*3").as_deref(), Some("7"));
        assert_eq!(v("(1+2)*3").as_deref(), Some("9"));
        assert_eq!(v("2^10").as_deref(), Some("1.024"));
        assert_eq!(v("10/4").as_deref(), Some("2,5"));
        assert_eq!(v("-3+5").as_deref(), Some("2"));
        assert_eq!(v("2(3+4)").as_deref(), Some("14"));
        assert_eq!(v("(1+2").as_deref(), Some("3"), "an open bracket while typing");
        assert_eq!(v("42"), None, "a lone number is no sum");
        assert_eq!(v(""), None);
        assert_eq!(v("1+"), None, "half typed");
        assert_eq!(v("1/0"), None);
        assert_eq!(v("hello"), None);
    }

    #[test]
    fn numbers_read_the_indonesian_way() {
        assert_eq!(v("15.000*2").as_deref(), Some("30.000"));
        assert_eq!(v("15,000*2").as_deref(), Some("30.000"));
        assert_eq!(v("2,5*2").as_deref(), Some("5"));
        assert_eq!(v("2.5*2").as_deref(), Some("5"));
        assert_eq!(v("0.125*8").as_deref(), Some("1"), "0.125 is a decimal, not 125");
        assert_eq!(v("15rb*3").as_deref(), Some("45.000"));
        assert_eq!(v("2jt+500k").as_deref(), Some("2.500.000"));
        assert_eq!(v("1.250.000x2").as_deref(), Some("2.500.000"));
        assert_eq!(v("100:4").as_deref(), Some("25"));
    }

    #[test]
    fn percent() {
        assert_eq!(v("200000*10%").as_deref(), Some("20.000"));
        assert_eq!(v("100-10%").as_deref(), Some("90"));
        assert_eq!(v("100+10%").as_deref(), Some("110"));
        assert_eq!(v("50%").as_deref(), Some("0,5"));
    }

    #[test]
    fn currencies_convert() {
        let r = rates();
        // 15.000 JPY / 160 * 18.000 = 1.687.500 IDR.
        let a = answer("15.000 jpy", Some(&r)).unwrap();
        assert_eq!(a.value, "Rp1.687.500");
        assert_eq!(a.copy, "1.687.500");
        assert_eq!(a.detail, "¥15.000 · 1 JPY = Rp112,5 · 20 Nov");
        assert_eq!(answer("¥15000", Some(&r)).unwrap().value, "Rp1.687.500");
        assert_eq!(answer("100 yuan", Some(&r)).unwrap().value, "Rp240.000");
        assert_eq!(answer("2jt idr to jpy", Some(&r)).unwrap().value, "¥17.778");
        assert_eq!(answer("rp 1jt", Some(&r)).unwrap().value, "¥8.889", "rupiah goes to yen by default");
        assert_eq!(answer("10 usd ke cny", Some(&r)).unwrap().value, "CN¥68,18");
        assert_eq!(answer("1500*3 jpy", Some(&r)).unwrap().value, "Rp506.250", "a sum, then the currency");
        assert!(answer("15000 jpy", None).is_none(), "no rates yet");
        assert!(wants_rates("15000 jpy") && !wants_rates("1+2"));
    }
}
