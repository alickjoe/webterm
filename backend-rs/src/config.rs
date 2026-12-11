use std::env;

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub node_env: String,
    pub master_secret: String,
    pub jwt_secret: String,
    pub jwt_expires_in: String,
    pub db_path: String,
    pub max_sessions_per_user: usize,
    pub session_timeout_minutes: u64,
    pub cors_origin: String,
}

const DEFAULT_MASTER_SECRET: &str = "dev-master-secret-change-in-production-32chars!";
const DEFAULT_JWT_SECRET: &str = "dev-jwt-secret-change-in-production";

fn var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

/// Mirrors JS `parseInt(x, 10)`: leading whitespace, optional sign, leading digits.
fn parse_int(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let v: i64 = digits.parse().ok()?;
    Some(if neg { -v } else { v })
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let node_env = var("NODE_ENV").unwrap_or_else(|| "development".into());
        let master_secret = var("MASTER_SECRET").unwrap_or_else(|| DEFAULT_MASTER_SECRET.into());
        let jwt_secret = var("JWT_SECRET").unwrap_or_else(|| DEFAULT_JWT_SECRET.into());
        let port = var("PORT")
            .and_then(|p| parse_int(&p))
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(3000);
        let max_sessions = var("MAX_SESSIONS_PER_USER")
            .and_then(|p| parse_int(&p))
            .unwrap_or(5)
            .max(0) as usize;
        let timeout = var("SESSION_TIMEOUT_MINUTES")
            .and_then(|p| parse_int(&p))
            .unwrap_or(30)
            .max(0) as u64;

        Ok(Self {
            port,
            node_env,
            master_secret,
            jwt_secret,
            jwt_expires_in: var("JWT_EXPIRES_IN").unwrap_or_else(|| "24h".into()),
            db_path: var("ROCKSDB_PATH").unwrap_or_else(|| "./data/rocksdb".into()),
            max_sessions_per_user: max_sessions,
            session_timeout_minutes: timeout,
            cors_origin: var("CORS_ORIGIN").unwrap_or_else(|| "*".into()),
        })
    }

    pub fn is_production(&self) -> bool {
        self.node_env == "production"
    }

    pub fn warn_insecure_defaults(&self) {
        if self.master_secret == DEFAULT_MASTER_SECRET || self.jwt_secret == DEFAULT_JWT_SECRET {
            tracing::warn!(
                "Using built-in development secrets; set MASTER_SECRET and JWT_SECRET in production"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_int;

    #[test]
    fn parse_int_like_js() {
        assert_eq!(parse_int("42"), Some(42));
        assert_eq!(parse_int(" 7abc"), Some(7));
        assert_eq!(parse_int("-3"), Some(-3));
        assert_eq!(parse_int("abc"), None);
    }
}
