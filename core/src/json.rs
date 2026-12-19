//! Pomoćne funkcije za JSON (isto ponašanje kao Json.kt na Androidu / jsonutil.py).

use serde_json::{Map, Value};

pub type Obj = Map<String, Value>;

/// Vrednost polja kao string ili None (prazni stringovi i null vrednosti => None).
pub fn jstr(o: &Value, name: &str) -> Option<String> {
    match o.get(name)? {
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        Value::String(s) => (!s.trim().is_empty()).then(|| s.clone()),
        Value::Number(n) => Some(num_str(n)),
        _ => None,
    }
}

fn num_str(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    let f = n.as_f64().unwrap_or(0.0);
    if f.fract() == 0.0 && f.abs() < 1e16 {
        format!("{f:.1}")
    } else {
        f.to_string()
    }
}

pub fn jint(o: &Value, name: &str) -> Option<i64> {
    match o.get(name)? {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(i)
            } else {
                let f = n.as_f64()?;
                f.is_finite().then(|| f.trunc() as i64)
            }
        }
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

pub fn jnum(o: &Value, name: &str) -> Option<f64> {
    match o.get(name)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

pub fn jbool(o: &Value, name: &str, default: bool) -> bool {
    match o.get(name) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
        _ => default,
    }
}

pub fn jobj<'a>(o: &'a Value, name: &str) -> Option<&'a Obj> {
    o.get(name)?.as_object()
}

/// Kao `jobj`, ali vraća samu vrednost (za dalje čitanje sa jstr/jint...).
pub fn jobjv<'a>(o: &'a Value, name: &str) -> Option<&'a Value> {
    o.get(name).filter(|v| v.is_object())
}

pub fn jarr<'a>(o: &'a Value, name: &str) -> Option<&'a Vec<Value>> {
    o.get(name)?.as_array()
}

/// Neprazni stringovi iz niza.
pub fn strings(arr: Option<&Vec<Value>>) -> Vec<String> {
    arr.map(|a| a.iter().filter_map(|v| v.as_str()).filter(|s| !s.trim().is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

/// Objekti iz niza preslikani funkcijom; neispravni se preskaču.
pub fn map_objects<T>(arr: Option<&Vec<Value>>, f: impl Fn(&Value) -> Option<T>) -> Vec<T> {
    arr.map(|a| a.iter().filter(|v| v.is_object()).filter_map(&f).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn basics() {
        let o = json!({"a": " ", "b": "x", "n": 5, "f": 2.7, "t": true, "s": " 12 ", "nul": null});
        assert_eq!(jstr(&o, "a"), None);
        assert_eq!(jstr(&o, "b").as_deref(), Some("x"));
        assert_eq!(jstr(&o, "n").as_deref(), Some("5"));
        assert_eq!(jstr(&o, "t").as_deref(), Some("true"));
        assert_eq!(jstr(&o, "nul"), None);
        assert_eq!(jint(&o, "f"), Some(2));
        assert_eq!(jint(&o, "s"), Some(12));
        assert_eq!(jint(&o, "t"), None);
        assert_eq!(jnum(&o, "s"), Some(12.0));
        assert!(jbool(&o, "t", false));
        assert!(jbool(&o, "missing", true));
    }
}
