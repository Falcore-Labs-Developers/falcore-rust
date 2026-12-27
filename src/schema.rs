//! A small JSON Schema checker for tool arguments, so a bad plan from the agent becomes an error result instead of a half-applied edit.
//!
//! It understands the subset the editor protocol uses: `type`, `required`, `properties`, `additionalProperties: false`, `enum`, `minimum`,
//! `maximum`, `minLength`, `maxLength`, `items`, `minItems`, `maxItems`. Anything else in a schema is ignored (never a reason to refuse).

use serde_json::Value;

/// The problems found in `args` against `schema`; empty when it is valid. Each is a short sentence with the path (`items[2].start_seconds`).
pub fn validate_arguments(schema: &Value, args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    check(schema, args, "arguments", &mut out);
    out
}

fn type_ok(ty: &str, v: &Value) -> bool {
    match ty {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        "number" => v.is_number(),
        "null" => v.is_null(),
        _ => true,
    }
}

fn check(schema: &Value, v: &Value, path: &str, out: &mut Vec<String>) {
    let Some(s) = schema.as_object() else { return };
    if let Some(t) = s.get("type") {
        let types: Vec<&str> = match t {
            Value::String(x) => vec![x.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        if !types.is_empty() && !types.iter().any(|t| type_ok(t, v)) {
            out.push(format!("{path} must be {}", types.join(" or ")));
            return;
        }
    }
    if let Some(e) = s.get("enum").and_then(Value::as_array) {
        if !e.contains(v) {
            out.push(format!("{path} must be one of {}", Value::Array(e.clone())));
        }
    }
    if let Some(n) = v.as_f64() {
        if let Some(min) = s.get("minimum").and_then(Value::as_f64) {
            if n < min {
                out.push(format!("{path} must be at least {min}"));
            }
        }
        if let Some(max) = s.get("maximum").and_then(Value::as_f64) {
            if n > max {
                out.push(format!("{path} must be at most {max}"));
            }
        }
    }
    if let Some(text) = v.as_str() {
        let len = text.chars().count() as u64;
        if s.get("minLength").and_then(Value::as_u64).is_some_and(|m| len < m) {
            out.push(format!("{path} is too short"));
        }
        if s.get("maxLength").and_then(Value::as_u64).is_some_and(|m| len > m) {
            out.push(format!("{path} is too long"));
        }
    }
    if let Some(obj) = v.as_object() {
        if let Some(req) = s.get("required").and_then(Value::as_array) {
            for k in req.iter().filter_map(Value::as_str) {
                if !obj.contains_key(k) {
                    out.push(format!("{path}.{k} is required"));
                }
            }
        }
        let props = s.get("properties").and_then(Value::as_object);
        for (k, val) in obj {
            match props.and_then(|p| p.get(k)) {
                Some(sub) => check(sub, val, &format!("{path}.{k}"), out),
                None if s.get("additionalProperties") == Some(&Value::Bool(false)) => out.push(format!("{path}.{k} is not an allowed argument")),
                None => {}
            }
        }
    }
    if let Some(arr) = v.as_array() {
        if s.get("minItems").and_then(Value::as_u64).is_some_and(|m| (arr.len() as u64) < m) {
            out.push(format!("{path} needs at least {} item(s)", s["minItems"]));
        }
        if s.get("maxItems").and_then(Value::as_u64).is_some_and(|m| arr.len() as u64 > m) {
            out.push(format!("{path} takes at most {} item(s)", s["maxItems"]));
        }
        if let Some(items) = s.get("items") {
            for (i, el) in arr.iter().enumerate() {
                check(items, el, &format!("{path}[{i}]"), out);
            }
        }
    }
}
