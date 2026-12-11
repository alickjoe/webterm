use std::sync::LazyLock;

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;

/// JavaScript `Date.prototype.toISOString()` format.
pub fn iso(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn now_iso() -> String {
    iso(Utc::now())
}

/// Lenient base64 decoding with the semantics of Node's
/// `Buffer.from(str, 'base64')`: accepts the standard and URL-safe alphabets,
/// ignores unknown characters, stops at the first `=`, drops trailing bits.
pub fn b64_decode_lenient(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

static MS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(-?(?:\d+)?\.?\d+) *(milliseconds?|msecs?|ms|seconds?|secs?|s|minutes?|mins?|m|hours?|hrs?|h|days?|d|weeks?|w|years?|yrs?|y)?$",
    )
    .unwrap()
});

/// Port of the `ms` package used by `jsonwebtoken` for `expiresIn`.
/// Returns milliseconds. A bare number means milliseconds, exactly like `ms`.
pub fn parse_ms(s: &str) -> Option<f64> {
    if s.is_empty() || s.len() > 100 {
        return None;
    }
    let caps = MS_RE.captures(s)?;
    let n: f64 = caps.get(1)?.as_str().parse().ok()?;
    let unit = caps
        .get(2)
        .map(|m| m.as_str().to_ascii_lowercase())
        .unwrap_or_else(|| "ms".into());
    const S: f64 = 1000.0;
    const M: f64 = S * 60.0;
    const H: f64 = M * 60.0;
    const D: f64 = H * 24.0;
    const W: f64 = D * 7.0;
    const Y: f64 = D * 365.25;
    let mult = match unit.as_str() {
        "years" | "year" | "yrs" | "yr" | "y" => Y,
        "weeks" | "week" | "w" => W,
        "days" | "day" | "d" => D,
        "hours" | "hour" | "hrs" | "hr" | "h" => H,
        "minutes" | "minute" | "mins" | "min" | "m" => M,
        "seconds" | "second" | "secs" | "sec" | "s" => S,
        _ => 1.0,
    };
    Some(n * mult)
}

/// Node `path.posix.basename(p)`.
pub fn basename(p: &str) -> &str {
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return "";
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_base64() {
        assert_eq!(b64_decode_lenient("aGVsbG8="), b"hello");
        assert_eq!(b64_decode_lenient("aGVs bG8"), b"hello");
        assert_eq!(b64_decode_lenient("_-8"), vec![0xff, 0xef]);
        assert_eq!(b64_decode_lenient(""), Vec::<u8>::new());
    }

    #[test]
    fn ms_parsing() {
        assert_eq!(parse_ms("24h"), Some(86_400_000.0));
        assert_eq!(parse_ms("7d"), Some(604_800_000.0));
        assert_eq!(parse_ms("1.5 hours"), Some(5_400_000.0));
        assert_eq!(parse_ms("3600"), Some(3600.0));
        assert_eq!(parse_ms("abc"), None);
    }

    #[test]
    fn posix_basename() {
        assert_eq!(basename("/a/b.txt"), "b.txt");
        assert_eq!(basename("/a/dir/"), "dir");
        assert_eq!(basename("file"), "file");
        assert_eq!(basename("/"), "");
    }

    #[test]
    fn iso_format() {
        let t = DateTime::parse_from_rfc3339("2024-01-02T03:04:05.006Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(iso(t), "2024-01-02T03:04:05.006Z");
    }
}
