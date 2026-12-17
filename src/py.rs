// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Python value semantics that Trail's public output and identifiers depend on.
//!
//! Trail 0.1 was written in Python, and its identifiers, database rows, and JSON
//! output are part of the public contract (Vapor, Buildlog, and existing local
//! databases read them). These helpers reproduce the exact Python behaviour that
//! leaks into that contract: `json.dumps`, float `repr`, `str()` of decoded JSON
//! values, truthiness, equality across int and float, `round`, and `sum`.

use serde_json::{Map, Number, Value};
use std::fmt::Write as _;

/// `repr(float)` digits, shared by `repr`, `str`, and `json.dumps`.
fn short_float(x: f64) -> String {
    let formatted = format!("{x:e}");
    let (mantissa, exponent) = formatted.split_once('e').expect("exponent form");
    let exponent: i32 = exponent.parse().expect("exponent");
    let (negative, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, mantissa),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let decpt = exponent + 1;
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if decpt <= -4 || decpt > 16 {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let e = decpt - 1;
        let _ = write!(out, "e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
    } else if decpt <= 0 {
        out.push_str("0.");
        for _ in 0..(-decpt) {
            out.push('0');
        }
        out.push_str(&digits);
    } else if decpt as usize >= digits.len() {
        out.push_str(&digits);
        for _ in 0..(decpt as usize - digits.len()) {
            out.push('0');
        }
        out.push_str(".0");
    } else {
        out.push_str(&digits[..decpt as usize]);
        out.push('.');
        out.push_str(&digits[decpt as usize..]);
    }
    out
}

/// Python `repr(x)` / `str(x)` for a float.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        "nan".into()
    } else if x.is_infinite() {
        if x > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        }
    } else {
        short_float(x)
    }
}

/// Python `json.dumps` spelling of a float.
pub fn float_json(x: f64) -> String {
    if x.is_nan() {
        "NaN".into()
    } else if x.is_infinite() {
        if x > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        }
    } else {
        short_float(x)
    }
}

/// Python `round(x, ndigits)` for a float: correctly rounded, ties to even.
pub fn round_to(x: f64, ndigits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.ndigits$}").parse().unwrap_or(x)
}

/// Python `round(x)` for a float, which returns an int.
pub fn round_int(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// A Python number as it reaches JSON output: int and float print differently.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    pub fn as_f64(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }

    pub fn to_value(self) -> Value {
        match self {
            Num::Int(i) => Value::from(i),
            Num::Float(f) => float_value(f),
        }
    }
}

/// Python 3.12+ `sum()` of floats: Neumaier compensated summation from int 0.
pub fn sum_floats<I: IntoIterator<Item = f64>>(items: I) -> Num {
    let mut iter = items.into_iter();
    let Some(first) = iter.next() else {
        return Num::Int(0);
    };
    let mut total = first;
    let mut compensation = 0.0f64;
    for x in iter {
        let t = total + x;
        if total.abs() >= x.abs() {
            compensation += (total - t) + x;
        } else {
            compensation += (x - t) + total;
        }
        total = t;
    }
    if compensation != 0.0 && compensation.is_finite() {
        total += compensation;
    }
    Num::Float(total)
}

/// Python `statistics.median` of floats (the caller guarantees a non-empty slice).
pub fn median(values: &[f64]) -> f64 {
    let mut ordered = values.to_vec();
    ordered.sort_by(f64::total_cmp);
    let n = ordered.len();
    if n % 2 == 1 {
        ordered[n / 2]
    } else {
        (ordered[n / 2 - 1] + ordered[n / 2]) / 2.0
    }
}

/// A finite float as a JSON value. Non-finite values cannot occur in Trail output.
pub fn float_value(x: f64) -> Value {
    Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
}

pub fn is_int(v: &Value) -> bool {
    matches!(v, Value::Number(n) if n.is_i64() || n.is_u64())
}

pub fn is_float(v: &Value) -> bool {
    matches!(v, Value::Number(n) if n.is_f64())
}

/// `type(v) in (int, float)`, which excludes bool.
pub fn is_number(v: &Value) -> bool {
    matches!(v, Value::Number(_))
}

pub fn number_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Python truthiness of a decoded JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i != 0
            } else if let Some(u) = n.as_u64() {
                u != 0
            } else {
                n.as_f64().is_some_and(|f| f != 0.0)
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub fn truthy_opt(v: Option<&Value>) -> bool {
    v.is_some_and(truthy)
}

fn numeric(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Python `==` between decoded JSON values (1 == 1.0 == True).
pub fn eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if let (Some(i), Some(j)) = (x.as_i64(), y.as_i64()) {
                return i == j;
            }
            if let (Some(i), Some(j)) = (x.as_u64(), y.as_u64()) {
                return i == j;
            }
            x.as_f64() == y.as_f64()
        }
        (Value::Bool(_), Value::Number(_)) | (Value::Number(_), Value::Bool(_)) => numeric(a) == numeric(b),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| eq(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| eq(v, w))),
        _ => a == b,
    }
}

/// Characters for which Python's `str.isspace()` is true.
pub fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0b' | '\x0c' | '\r' | '\x1c'..='\x1f' | ' ' | '\u{85}' | '\u{a0}'
        | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
        | '\u{205f}' | '\u{3000}')
}

/// Python `str.strip()` with no arguments.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `len(s.split())`.
pub fn word_count(s: &str) -> i64 {
    s.split(is_space).filter(|w| !w.is_empty()).count() as i64
}

/// `len(s)`: Unicode code points.
pub fn char_count(s: &str) -> i64 {
    s.chars().count() as i64
}

/// An approximation of Python's `str.isprintable()` for one character.
///
/// Rejects control, separator (other than space), format, private-use, and
/// noncharacter code points. Python also rejects unassigned code points, which
/// would need the Unicode database; subscription SKUs are ASCII in practice.
pub fn is_printable(c: char) -> bool {
    let u = c as u32;
    if c == ' ' {
        return true;
    }
    if c.is_control() || is_space(c) {
        return false;
    }
    let format = matches!(u, 0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891
        | 0x8E2 | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064
        | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD
        | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001
        | 0xE0020..=0xE007F);
    let private = matches!(u, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD);
    let nonchar = (0xFDD0..=0xFDEF).contains(&u) || (u & 0xFFFE) == 0xFFFE;
    !(format || private || nonchar)
}

/// Python `repr(str)`.
pub fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c if (c as u32) < 0x7f => out.push(c),
            c if is_printable(c) => out.push(c),
            c if (c as u32) <= 0xff => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c if (c as u32) <= 0xffff => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => {
                let _ = write!(out, "\\U{:08x}", c as u32);
            }
        }
    }
    out.push(quote);
    out
}

fn number_str(n: &Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        float_repr(n.as_f64().unwrap_or(f64::NAN))
    }
}

/// Python `repr()` of a decoded JSON value.
pub fn repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => number_str(n),
        Value::String(s) => repr_str(s),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(repr).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map.iter().map(|(k, v)| format!("{}: {}", repr_str(k), repr(v))).collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

/// Python `str()` of a decoded JSON value.
pub fn str_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

/// `str(value)` where a missing key reads as the given default.
pub fn str_or(v: Option<&Value>, default: &str) -> String {
    v.map(str_of).unwrap_or_else(|| default.to_owned())
}

/// Options for [`dumps`], mirroring `json.dumps` keyword arguments.
#[derive(Clone, Copy)]
pub struct Style {
    pub item_sep: &'static str,
    pub key_sep: &'static str,
    pub ensure_ascii: bool,
    pub sort_keys: bool,
    pub indent: Option<usize>,
}

/// `json.dumps(v)`.
pub const DEFAULT: Style = Style {
    item_sep: ", ",
    key_sep: ": ",
    ensure_ascii: true,
    sort_keys: false,
    indent: None,
};

/// `json.dumps(v, separators=(",", ":"))`.
pub const COMPACT: Style = Style {
    item_sep: ",",
    key_sep: ":",
    ensure_ascii: true,
    sort_keys: false,
    indent: None,
};

impl Style {
    pub const fn unicode(self) -> Style {
        Style {
            ensure_ascii: false,
            ..self
        }
    }

    pub const fn sorted(self) -> Style {
        Style { sort_keys: true, ..self }
    }
}

fn dump_str(out: &mut String, s: &str, ensure_ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if ensure_ascii && (c as u32) > 0x7e => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{:04x}", unit);
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[derive(Clone, Copy, PartialEq)]
enum Output {
    Saved,
    Report,
    #[cfg(unix)]
    Usage,
    #[cfg(unix)]
    Models,
    #[cfg(unix)]
    Model,
}

fn dump_into(out: &mut String, v: &Value, style: Style, depth: usize, mode: Output) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                let _ = write!(out, "{i}");
            } else if let Some(u) = n.as_u64() {
                let _ = write!(out, "{u}");
            } else if mode != Output::Saved && n.as_f64().is_some_and(|x| (1e-4..1e16).contains(&x.abs())) {
                // In Python's fixed notation, serde_json picks the even digit at a tie.
                let _ = write!(out, "{n}");
            } else {
                out.push_str(&float_json(n.as_f64().unwrap_or(f64::NAN)));
            }
        }
        Value::String(s) => dump_str(out, s, style.ensure_ascii),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(item_separator(style));
                }
                newline(out, style, depth + 1);
                let child = match mode {
                    Output::Saved => Output::Saved,
                    #[cfg(unix)]
                    Output::Models => Output::Model,
                    _ => Output::Report,
                };
                dump_into(out, item, style, depth + 1, child);
            }
            newline(out, style, depth);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            if style.sort_keys {
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            for (i, (k, item)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(item_separator(style));
                }
                newline(out, style, depth + 1);
                dump_str(out, k, style.ensure_ascii);
                out.push_str(style.key_sep);
                // A wide integer is valid only at models[*].<token class>.
                // Parse the digits here so text can never supply raw JSON.
                #[cfg(unix)]
                if mode == Output::Model && crate::tasks::TOKEN_CLASSES.contains(&k.as_str()) {
                    if let Some(count) = item.as_str().and_then(|s| s.parse::<i128>().ok()) {
                        let _ = write!(out, "{count}");
                        continue;
                    }
                }
                let child = match mode {
                    Output::Saved => Output::Saved,
                    #[cfg(unix)]
                    Output::Usage if k == "models" => Output::Models,
                    _ => Output::Report,
                };
                dump_into(out, item, style, depth + 1, child);
            }
            newline(out, style, depth);
            out.push('}');
        }
    }
}

fn item_separator(style: Style) -> &'static str {
    if style.indent.is_some() {
        ","
    } else {
        style.item_sep
    }
}

fn newline(out: &mut String, style: Style, depth: usize) {
    if let Some(width) = style.indent {
        out.push('\n');
        for _ in 0..width * depth {
            out.push(' ');
        }
    }
}

/// Python `json.dumps(v, ...)` with the given style.
pub fn dumps(v: &Value, style: Style) -> String {
    let mut out = String::new();
    dump_into(&mut out, v, style, 0, Output::Saved);
    out
}

/// Print reports separately because Antigravity call IDs hash the original JSON bytes.
#[cfg(any(unix, test))]
pub(crate) fn report_json(v: &Value) -> String {
    let mut out = String::new();
    dump_into(&mut out, v, DEFAULT, 0, Output::Report);
    out
}

/// The integer fields of fuel and status model rows can exceed u64.
/// Keep the default precision and input rules for all other JSON.
#[cfg(unix)]
pub(crate) fn usage_json(v: &Value) -> String {
    let mut out = String::new();
    dump_into(&mut out, v, DEFAULT, 0, Output::Usage);
    out
}

/// Build an ordered JSON object from `(key, value)` pairs.
pub fn object<const N: usize>(pairs: [(&str, Value); N]) -> Value {
    let mut map = Map::with_capacity(N);
    for (k, v) in pairs {
        map.insert(k.to_owned(), v);
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn float_repr_matches_python() {
        let cases = [
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1.5e-7, "1.5e-07"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (123.0, "123.0"),
            (-0.0, "-0.0"),
            (0.0, "0.0"),
            (1.0 / 3.0, "0.3333333333333333"),
            (1800000000.5, "1800000000.5"),
            (1e100, "1e+100"),
            (12.5, "12.5"),
        ];
        for (x, expected) in cases {
            assert_eq!(float_repr(x), expected, "{x}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn wide_counts_only_affect_the_four_fields_of_usage_model_rows() {
        let n = "18446744073709551617";
        let value = json!({"output":n,"models":[{"model":n,"input":n,"cache_read":"1, 2","output":n}],
                           "task":{"models":[{"input":n}]}});
        assert_eq!(report_json(&value), dumps(&value, DEFAULT));
        let encoded = usage_json(&value);
        let parsed: Value = serde_json::from_str(&encoded).unwrap();
        assert!(encoded.contains(r#""input": 18446744073709551617,"#));
        assert!(encoded.contains(r#""output": 18446744073709551617}"#));
        assert_eq!(parsed["models"][0]["cache_read"], "1, 2");
        assert_eq!(parsed["models"][0]["model"], n);
        assert_eq!(parsed["output"], n);
        assert_eq!(parsed["task"], value["task"]);
    }

    #[test]
    fn report_ties_round_to_even_without_changing_call_ids() {
        let value = json!([84_892_401_838_344.0 + 0.125, -34_068_956_519_615.0 - 0.0625, 1e-5, 1e16]);
        assert_eq!(report_json(&value), "[84892401838344.12, -34068956519615.062, 1e-05, 1e+16]");
        assert_eq!(
            dumps(&value, COMPACT.sorted()),
            "[84892401838344.13,-34068956519615.063,1e-05,1e+16]"
        );
    }

    #[test]
    fn dumps_matches_python_defaults() {
        let v = json!({"b": [1, 2.0, "é\u{1F600}"], "a": null, "c": {"x": true}});
        assert_eq!(
            dumps(&v, DEFAULT),
            r#"{"b": [1, 2.0, "\u00e9\ud83d\ude00"], "a": null, "c": {"x": true}}"#
        );
        assert_eq!(
            dumps(&v, COMPACT.unicode()),
            "{\"b\":[1,2.0,\"é\u{1F600}\"],\"a\":null,\"c\":{\"x\":true}}"
        );
        assert_eq!(
            dumps(&v, COMPACT.sorted()),
            r#"{"a":null,"b":[1,2.0,"\u00e9\ud83d\ude00"],"c":{"x":true}}"#
        );
        assert_eq!(dumps(&json!("\u{7f}\u{1}"), DEFAULT), r#""\u007f\u0001""#);
        assert_eq!(dumps(&json!({}), DEFAULT), "{}");
    }

    #[test]
    fn str_matches_python() {
        assert_eq!(str_of(&json!(null)), "None");
        assert_eq!(str_of(&json!(true)), "True");
        assert_eq!(str_of(&json!(5)), "5");
        assert_eq!(str_of(&json!(5.0)), "5.0");
        assert_eq!(str_of(&json!({"a": [1, "x'y"]})), r#"{'a': [1, "x'y"]}"#);
        assert_eq!(repr_str("a\nb'\"\u{1}"), r#"'a\nb\'"\x01'"#);
    }

    #[test]
    fn rounding_and_sums() {
        assert_eq!(round_to(0.125, 2), 0.12);
        assert_eq!(round_to(2.675, 2), 2.67);
        assert_eq!(round_int(2.5), 2);
        assert_eq!(round_int(3.5), 4);
        assert_eq!(sum_floats([0.1; 10]), Num::Float(1.0));
        assert_eq!(sum_floats(std::iter::empty()), Num::Int(0));
        assert!(eq(&json!(1), &json!(1.0)));
        assert!(eq(&json!([1, "a", null]), &json!([1.0, "a", null])));
    }
}
