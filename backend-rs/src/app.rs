//! Application state, middleware stack and router assembly.

use std::sync::{Arc, LazyLock};

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use regex::Regex;

use crate::config::Config;
use crate::extract::{authenticate, parse_body};
use crate::routes;
use crate::services::{
    auth::AuthService, crypto::Crypto, db::Db, sftp::SftpSessions, terminal::Terminals,
};

pub struct AppState {
    pub config: Config,
    pub db: Db,
    pub crypto: Crypto,
    pub auth: AuthService,
    pub terminals: Arc<Terminals>,
    pub sftp: Arc<SftpSessions>,
}

pub type SharedState = Arc<AppState>;

impl AppState {
    pub fn new(config: Config, db: Db) -> SharedState {
        Arc::new(Self {
            crypto: Crypto::new(config.master_secret.clone()),
            auth: AuthService::new(
                db.clone(),
                config.jwt_secret.clone(),
                config.jwt_expires_in.clone(),
            ),
            terminals: Terminals::new(config.max_sessions_per_user, config.session_timeout_minutes),
            sftp: SftpSessions::new(),
            config,
            db,
        })
    }
}

/// Headers set by `helmet()` v8 with default options.
const HELMET_HEADERS: &[(&str, &str)] = &[
    (
        "content-security-policy",
        "default-src 'self';base-uri 'self';font-src 'self' https: data:;form-action 'self';frame-ancestors 'self';img-src 'self' data:;object-src 'none';script-src 'self';script-src-attr 'none';style-src 'self' https: 'unsafe-inline';upgrade-insecure-requests",
    ),
    ("cross-origin-opener-policy", "same-origin"),
    ("cross-origin-resource-policy", "same-origin"),
    ("origin-agent-cluster", "?1"),
    ("referrer-policy", "no-referrer"),
    (
        "strict-transport-security",
        "max-age=31536000; includeSubDomains",
    ),
    ("x-content-type-options", "nosniff"),
    ("x-dns-prefetch-control", "off"),
    ("x-download-options", "noopen"),
    ("x-frame-options", "SAMEORIGIN"),
    ("x-permitted-cross-domain-policies", "none"),
    ("x-xss-protection", "0"),
];

static SSE_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/api/terminal/sessions/.+/stream").unwrap());

async fn helmet(req: Request, next: Next) -> Response {
    let skip = SSE_PATH.is_match(req.uri().path());
    let mut res = next.run(req).await;
    if !skip {
        let h = res.headers_mut();
        for (k, v) in HELMET_HEADERS {
            let name = HeaderName::from_static(k);
            if !h.contains_key(&name) {
                h.insert(name, HeaderValue::from_static(v));
            }
        }
    }
    res
}

/// `cors({ origin: CORS_ORIGIN, credentials: true })`.
async fn cors(State(state): State<SharedState>, req: Request, next: Next) -> Response {
    let origin = state.config.cors_origin.clone();
    let apply_origin = |h: &mut HeaderMap| {
        if let Ok(v) = HeaderValue::from_str(&origin) {
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
        if origin != "*" {
            h.append(header::VARY, HeaderValue::from_static("Origin"));
        }
        h.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
    };

    if req.method() == Method::OPTIONS {
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::NO_CONTENT;
        let h = res.headers_mut();
        apply_origin(h);
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET,HEAD,PUT,PATCH,POST,DELETE"),
        );
        if let Some(req_headers) = req.headers().get(header::ACCESS_CONTROL_REQUEST_HEADERS) {
            h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, req_headers.clone());
        }
        h.append(
            header::VARY,
            HeaderValue::from_static("Access-Control-Request-Headers"),
        );
        h.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        return res;
    }

    let mut res = next.run(req).await;
    apply_origin(res.headers_mut());
    res
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Express `finalhandler` 404 page.
pub fn express_404(method: &Method, path: &str) -> Response {
    let body = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Error</title>\n</head>\n<body>\n<pre>Cannot {} {}</pre>\n</body>\n</html>\n",
        method,
        escape_html(path)
    );
    let mut res = (StatusCode::NOT_FOUND, body).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

const AUTH_MOUNTS: &[&str] = &[
    "/api/connections",
    "/api/history",
    "/api/terminal",
    "/api/sftp",
];

/// Unmatched routes: routers mounted behind `authMiddleware` answer 401 first.
async fn fallback(State(state): State<SharedState>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let behind_auth = AUTH_MOUNTS
        .iter()
        .any(|m| path == *m || path.starts_with(&format!("{m}/")));
    if behind_auth {
        let (parts, _) = req.into_parts();
        if let Err(e) = authenticate(&parts, &state) {
            return e.into_response();
        }
        return express_404(&parts.method, &path);
    }
    express_404(req.method(), &path)
}

pub fn router(state: SharedState) -> Router {
    Router::new()
        .merge(routes::router())
        .fallback(fallback)
        .method_not_allowed_fallback(fallback)
        .layer(middleware::from_fn(parse_body))
        .layer(middleware::from_fn_with_state(state.clone(), cors))
        .layer(middleware::from_fn(helmet))
        .with_state(state)
}
