//! A tiny validator that reproduces the subset of zod 3 behaviour (and its
//! issue format) used by the original TypeScript backend, so that
//! `400 {"error":"Validation error","details":[...]}` bodies stay identical.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::error::ApiError;

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")
        .unwrap()
});
static EMAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^([A-Z0-9_'+\-\.]*)[A-Z0-9_+-]@([A-Z0-9][A-Z0-9\-]*\.)+[A-Z]{2,}$").unwrap()
});

pub enum Check<'a> {
    Min(usize),
    Max(usize),
    Regex(&'a Regex),
    Email,
    Uuid,
}

/// zod's `getParsedType` names.
pub fn type_name(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// JavaScript `string.length` (UTF-16 code units).
pub fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn is_email(s: &str) -> bool {
    !s.starts_with('.') && !s.contains("..") && EMAIL_RE.is_match(s)
}

pub struct Validator<'a> {
    obj: Option<&'a Map<String, Value>>,
    issues: Vec<Value>,
}

impl<'a> Validator<'a> {
    /// Starts validating `body` as a `z.object(...)`.
    pub fn new(body: &'a Value) -> Self {
        match body {
            Value::Object(m) => Self {
                obj: Some(m),
                issues: vec![],
            },
            other => {
                let received = type_name(Some(other));
                Self {
                    obj: None,
                    issues: vec![json!({
                        "code": "invalid_type",
                        "expected": "object",
                        "received": received,
                        "path": [],
                        "message": format!("Expected object, received {received}"),
                    })],
                }
            }
        }
    }

    fn get(&self, key: &str) -> Option<&'a Value> {
        self.obj.and_then(|m| m.get(key))
    }

    fn invalid_type(&mut self, key: &str, expected: &str, v: Option<&Value>) {
        let received = type_name(v);
        let message = if v.is_none() {
            "Required".to_string()
        } else {
            format!("Expected {expected}, received {received}")
        };
        self.issues.push(json!({
            "code": "invalid_type",
            "expected": expected,
            "received": received,
            "path": [key],
            "message": message,
        }));
    }

    fn string_checks(&mut self, key: &str, s: &str, checks: &[Check]) {
        for c in checks {
            match c {
                Check::Min(n) if js_len(s) < *n => self.issues.push(json!({
                    "code": "too_small",
                    "minimum": n,
                    "type": "string",
                    "inclusive": true,
                    "exact": false,
                    "message": format!("String must contain at least {n} character(s)"),
                    "path": [key],
                })),
                Check::Max(n) if js_len(s) > *n => self.issues.push(json!({
                    "code": "too_big",
                    "maximum": n,
                    "type": "string",
                    "inclusive": true,
                    "exact": false,
                    "message": format!("String must contain at most {n} character(s)"),
                    "path": [key],
                })),
                Check::Regex(re) if !re.is_match(s) => self.invalid_string(key, "regex", "Invalid"),
                Check::Email if !is_email(s) => self.invalid_string(key, "email", "Invalid email"),
                Check::Uuid if !UUID_RE.is_match(s) => {
                    self.invalid_string(key, "uuid", "Invalid uuid")
                }
                _ => {}
            }
        }
    }

    fn invalid_string(&mut self, key: &str, validation: &str, message: &str) {
        self.issues.push(json!({
            "validation": validation,
            "code": "invalid_string",
            "message": message,
            "path": [key],
        }));
    }

    /// `z.string()` with checks.
    pub fn string(&mut self, key: &str, checks: &[Check]) -> Option<String> {
        self.obj?;
        match self.get(key) {
            Some(Value::String(s)) => {
                self.string_checks(key, s, checks);
                Some(s.clone())
            }
            other => {
                self.invalid_type(key, "string", other);
                None
            }
        }
    }

    /// `z.string().optional()`.
    pub fn opt_string(&mut self, key: &str) -> Option<String> {
        match self.get(key) {
            None => None,
            Some(Value::String(s)) => Some(s.clone()),
            other => {
                if self.obj.is_some() {
                    self.invalid_type(key, "string", other);
                }
                None
            }
        }
    }

    /// `z.number().int().min(min).max(max)` with an optional `.default()`.
    pub fn int(&mut self, key: &str, min: i64, max: i64, default: Option<i64>) -> Option<i64> {
        self.obj?;
        let v = self.get(key);
        let n = match (v, default) {
            (None, Some(d)) => return Some(d),
            (Some(Value::Number(n)), _) => n.as_f64().unwrap_or(f64::NAN),
            (other, _) => {
                self.invalid_type(key, "number", other);
                return None;
            }
        };
        let before = self.issues.len();
        if n.fract() != 0.0 || !n.is_finite() {
            self.issues.push(json!({
                "code": "invalid_type",
                "expected": "integer",
                "received": "float",
                "message": "Expected integer, received float",
                "path": [key],
            }));
        }
        if n < min as f64 {
            self.issues.push(json!({
                "code": "too_small",
                "minimum": min,
                "type": "number",
                "inclusive": true,
                "exact": false,
                "message": format!("Number must be greater than or equal to {min}"),
                "path": [key],
            }));
        }
        if n > max as f64 {
            self.issues.push(json!({
                "code": "too_big",
                "maximum": max,
                "type": "number",
                "inclusive": true,
                "exact": false,
                "message": format!("Number must be less than or equal to {max}"),
                "path": [key],
            }));
        }
        (self.issues.len() == before).then_some(n as i64)
    }

    /// `z.enum([...])`.
    pub fn one_of(&mut self, key: &str, options: &[&str]) -> Option<String> {
        self.obj?;
        let expected = options
            .iter()
            .map(|o| format!("'{o}'"))
            .collect::<Vec<_>>()
            .join(" | ");
        match self.get(key) {
            Some(Value::String(s)) if options.contains(&s.as_str()) => Some(s.clone()),
            Some(Value::String(s)) => {
                self.issues.push(json!({
                    "received": s,
                    "code": "invalid_enum_value",
                    "options": options,
                    "path": [key],
                    "message": format!("Invalid enum value. Expected {expected}, received '{s}'"),
                }));
                None
            }
            other => {
                // ZodEnum builds this issue with a different key order.
                let received = type_name(other);
                let message = if other.is_none() {
                    "Required".to_string()
                } else {
                    format!("Expected {expected}, received {received}")
                };
                self.issues.push(json!({
                    "expected": expected,
                    "received": received,
                    "code": "invalid_type",
                    "path": [key],
                    "message": message,
                }));
                None
            }
        }
    }

    pub fn finish(self) -> Result<(), ApiError> {
        if self.issues.is_empty() {
            Ok(())
        } else {
            Err(ApiError::validation(self.issues))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_field_is_required() {
        let body = json!({});
        let mut v = Validator::new(&body);
        assert!(v.string("username", &[]).is_none());
        let err = v.finish().unwrap_err();
        assert_eq!(err.body["details"][0]["message"], "Required");
        assert_eq!(err.body["details"][0]["received"], "undefined");
    }

    #[test]
    fn non_object_body() {
        let body = json!([1]);
        let mut v = Validator::new(&body);
        v.string("x", &[]);
        let err = v.finish().unwrap_err();
        assert_eq!(err.body["details"].as_array().unwrap().len(), 1);
        assert_eq!(err.body["details"][0]["expected"], "object");
    }

    #[test]
    fn string_checks_accumulate() {
        let re = Regex::new("^[a-z]+$").unwrap();
        let body = json!({"u": "A"});
        let mut v = Validator::new(&body);
        v.string("u", &[Check::Min(3), Check::Regex(&re)]);
        let err = v.finish().unwrap_err();
        let d = err.body["details"].as_array().unwrap();
        assert_eq!(d.len(), 2);
        assert_eq!(
            d[0]["message"],
            "String must contain at least 3 character(s)"
        );
        assert_eq!(d[1]["message"], "Invalid");
    }

    #[test]
    fn email_and_uuid() {
        assert!(is_email("a.b@example.com"));
        assert!(!is_email(".a@example.com"));
        assert!(!is_email("a..b@example.com"));
        assert!(!is_email("a@b"));
        assert!(UUID_RE.is_match("123e4567-e89b-12d3-a456-426614174000"));
    }

    #[test]
    fn int_rules_and_default() {
        let body = json!({"p": 1.5, "q": 0});
        let mut v = Validator::new(&body);
        assert_eq!(v.int("missing", 1, 10, Some(22)), Some(22));
        assert!(v.int("p", 1, 10, None).is_none());
        assert!(v.int("q", 1, 10, None).is_none());
        let err = v.finish().unwrap_err();
        let d = err.body["details"].as_array().unwrap();
        assert_eq!(d[0]["message"], "Expected integer, received float");
        assert_eq!(d[1]["message"], "Number must be greater than or equal to 1");
    }

    #[test]
    fn enum_values() {
        let body = json!({"a": "x", "b": 1});
        let mut v = Validator::new(&body);
        v.one_of("a", &["password", "privateKey"]);
        v.one_of("b", &["password", "privateKey"]);
        let err = v.finish().unwrap_err();
        let d = err.body["details"].as_array().unwrap();
        assert_eq!(
            d[0]["message"],
            "Invalid enum value. Expected 'password' | 'privateKey', received 'x'"
        );
        assert_eq!(
            d[1]["message"],
            "Expected 'password' | 'privateKey', received number"
        );
    }

    #[test]
    fn js_length_counts_utf16() {
        assert_eq!(js_len("😀"), 2);
        assert_eq!(js_len("中"), 1);
    }
}
