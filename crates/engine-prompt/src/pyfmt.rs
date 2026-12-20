//! The exact byte sequences CPython produces for JSON values: `str.strip`
//! (including `\x1c`-`\x1f`, the bidi class B characters Python counts as
//! whitespace), `repr`, `str`, `float.__repr__` and `json.dumps(ensure_ascii=False)`.
//! Basalt's Qwen4 prompt is those bytes, so this module reproduces them.

use serde_json::Value;

/// Python's `str.isspace()` per character: Unicode whitespace plus the four
/// bidi class B characters U+001C..U+001F, which `str.strip()` removes.
pub fn is_py_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{1f}')
}

pub fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

pub fn py_lstrip(s: &str) -> &str {
    s.trim_start_matches(is_py_space)
}

pub fn py_rstrip(s: &str) -> &str {
    s.trim_end_matches(is_py_space)
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn write_hex2(out: &mut String, n: u32) {
    out.push(HEX[(n >> 4) as usize] as char);
    out.push(HEX[(n & 15) as usize] as char);
}

/// CPython's `repr(float)` for finite values (serde_json never yields NaN/inf):
/// shortest round-trip digits, positional when -3 < decimal point <= 16, else
/// scientific with a signed two-digit exponent ("1e+20", "1.5e-05"); values
/// that are integral render positionally with ".0".
pub fn py_float_repr(f: f64) -> String {
    let mut out = String::new();
    if f.is_sign_negative() {
        out.push('-');
    }
    let a = f.abs();
    if a == 0.0 {
        out.push_str("0.0");
        return out;
    }
    let e = format!("{:e}", a); // shortest round-trip, e.g. "1.2345e10", "1e20"
    let (mant, exp) = e.split_once('e').expect("float {:e} has an exponent");
    let exp: i32 = exp.parse().expect("float exponent parses");
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let decpt = exp + 1; // position of the decimal point within `digits`
    if (-3..=16).contains(&decpt) {
        if decpt <= 0 {
            out.push_str("0.");
            for _ in 0..(-decpt) {
                out.push('0');
            }
            out.push_str(&digits);
        } else if (decpt as usize) >= digits.len() {
            out.push_str(&digits);
            for _ in 0..(decpt as usize - digits.len()) {
                out.push('0');
            }
            out.push_str(".0");
        } else {
            let d = decpt as usize;
            out.push_str(&digits[..d]);
            out.push('.');
            out.push_str(&digits[d..]);
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        let ae = (decpt - 1).unsigned_abs();
        if decpt >= 1 {
            out.push('+');
        } else {
            out.push('-');
        }
        if ae < 10 {
            out.push('0');
        }
        out.push_str(&ae.to_string());
    }
    out
}

/// CPython's `json.dumps(v, ensure_ascii=False)`: `, ` and `: ` separators,
/// insertion order for objects, six string shortcuts plus `\u00XX` for the
/// remaining C0 controls; everything else (incl. U+007F and all non-ASCII)
/// passes through.
pub fn py_json_write(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else {
                out.push_str(&py_float_repr(n.as_f64().unwrap_or_default()));
            }
        }
        Value::String(s) => py_json_escape(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                py_json_write(x, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                py_json_escape(k, out);
                out.push_str(": ");
                py_json_write(x, out);
            }
            out.push('}');
        }
    }
}

pub fn py_json(v: &Value) -> String {
    let mut out = String::new();
    py_json_write(v, &mut out);
    out
}

fn py_json_escape(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str("\\u00");
                write_hex2(out, c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// CPython's `repr()` of a JSON value, for error messages.
pub fn py_repr(v: &Value) -> String {
    let mut out = String::new();
    py_repr_into(v, &mut out);
    out
}

fn py_repr_into(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("None"),
        Value::Bool(true) => out.push_str("True"),
        Value::Bool(false) => out.push_str("False"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else {
                out.push_str(&py_float_repr(n.as_f64().unwrap_or_default()));
            }
        }
        Value::String(s) => py_repr_str(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                py_repr_into(x, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                py_repr_str(k, out);
                out.push_str(": ");
                py_repr_into(x, out);
            }
            out.push('}');
        }
    }
}

/// CPython's `str.__repr__` for a str: single quotes, switching to double when
/// that avoids escaping a lone apostrophe; escapes the backslash and the quote
/// char, `\n \r \t`, and C0 controls + DEL as `\xXX` (lowercase hex).
/// Non-ASCII printable passes through (Python's full repr also escapes
/// non-printable Unicode; that corner is not reproduced here).
pub fn py_repr_str(s: &str, out: &mut String) {
    let has_sq = s.contains('\'');
    let has_dq = s.contains('"');
    let quote = if has_sq && !has_dq { '"' } else { '\'' };
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.push_str("\\x");
                write_hex2(out, c as u32);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
}

/// CPython's `str(value)` for a JSON value: strings as-is; True/False/None;
/// numbers like repr; containers like repr.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => py_repr(v),
        other => {
            let mut out = String::new();
            py_repr_into(other, &mut out);
            out
        }
    }
}

/// Python truthiness of a JSON value.
pub fn py_truthy(v: &Value) -> bool {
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
        Value::Object(m) => !m.is_empty(),
    }
}

/// Python type name of a JSON value, for Basalt's error texts.
pub fn py_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) => {
            if n.as_i64().is_some() || n.as_u64().is_some() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strip_removes_python_whitespace() {
        assert_eq!(py_strip("  a  "), "a");
        assert_eq!(py_strip("\u{1c}a\u{1f}"), "a");
        assert_eq!(py_strip("\t\n\r a \u{1d}"), "a");
        assert_eq!(py_lstrip("  x"), "x");
        assert_eq!(py_rstrip("x  "), "x");
    }

    #[test]
    fn float_reprs_match_cpython() {
        // Checked against CPython 3.12 repr() for each value.
        assert_eq!(py_float_repr(5.0), "5.0");
        assert_eq!(py_float_repr(-0.0), "-0.0");
        assert_eq!(py_float_repr(2.5), "2.5");
        assert_eq!(py_float_repr(1e20), "1e+20");
        assert_eq!(py_float_repr(1.5e-5), "1.5e-05");
        assert_eq!(py_float_repr(0.0001), "0.0001");
        assert_eq!(py_float_repr(1234567890123456768.0), "1.2345678901234568e+18");
        assert_eq!(py_float_repr(0.1), "0.1");
    }

    #[test]
    fn json_dumps_matches_cpython() {
        let v = json!({"b": [1, 2.5, "\u{f1}\u{1}"], "t": true, "n": null});
        assert_eq!(
            py_json(&v),
            "{\"b\": [1, 2.5, \"\u{f1}\\u0001\"], \"t\": true, \"n\": null}"
        );
        assert_eq!(py_json(&json!("plain \u{4f60}")), "\"plain \u{4f60}\"");
        assert_eq!(py_json(&json!(1e20)), "1e+20");
        assert_eq!(py_json(&json!(["a", "b"])), "[\"a\", \"b\"]");
    }

    #[test]
    fn repr_matches_cpython() {
        assert_eq!(py_repr(&json!("it's")), "\"it's\"");
        assert_eq!(py_repr(&json!("say \"hi\"")), "'say \"hi\"'");
        assert_eq!(py_repr(&json!(true)), "True");
        assert_eq!(py_repr(&json!(null)), "None");
        assert_eq!(py_repr(&json!([1, "a"])), "[1, 'a']");
        assert_eq!(py_repr(&json!("\u{1}")), "'\\x01'");
    }

    #[test]
    fn truthiness_and_type_names() {
        assert!(!py_truthy(&json!("")));
        assert!(py_truthy(&json!(" ")));
        assert!(!py_truthy(&json!(0)));
        assert!(!py_truthy(&json!(-0.0)));
        assert!(py_truthy(&json!(0.5)));
        assert!(!py_truthy(&json!([])));
        assert!(!py_truthy(&json!({})));
        assert!(py_truthy(&json!({"a": 1})));
        assert!(!py_truthy(&json!(null)));
        assert_eq!(py_type_name(&json!(1)), "int");
        assert_eq!(py_type_name(&json!(1.5)), "float");
        assert_eq!(py_type_name(&json!("")), "str");
        assert_eq!(py_type_name(&json!([])), "list");
        assert_eq!(py_type_name(&json!({})), "dict");
        assert_eq!(py_type_name(&json!(null)), "NoneType");
        assert_eq!(py_type_name(&json!(true)), "bool");
    }
}
