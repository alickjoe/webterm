//! Request extractors that mirror the Express middleware chain
//! (`express.json`, `express.urlencoded`, `authMiddleware`, `req.query`).

use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    extract::{FromRequestParts, Request},
    http::{HeaderMap, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value};

use crate::app::AppState;
use crate::error::ApiError;

const JSON_LIMIT: usize = 2 * 1024 * 1024;
const URLENCODED_LIMIT: usize = 100 * 1024;

/// Parsed request body (`req.body`), `{}` when no parser matched.
#[derive(Clone, Debug)]
pub struct ParsedBody(pub Value);

fn media_type(headers: &HeaderMap) -> Option<String> {
    let ct = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    Some(ct.split(';').next()?.trim().to_ascii_lowercase())
}

fn urlencoded_to_value(bytes: &[u8]) -> Result<Value, ()> {
    let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(bytes).map_err(|_| ())?;
    let mut map = Map::new();
    for (k, v) in pairs {
        match map.get_mut(&k) {
            Some(Value::Array(a)) => a.push(Value::String(v)),
            Some(existing) => {
                let prev = existing.take();
                *existing = Value::Array(vec![prev, Value::String(v)]);
            }
            None => {
                map.insert(k, Value::String(v));
            }
        }
    }
    Ok(Value::Object(map))
}

/// Body-parsing middleware. Any parse or size error is answered by the
/// equivalent of the Express global error handler (500).
pub async fn parse_body(req: Request, next: Next) -> Response {
    let kind = match media_type(req.headers()).as_deref() {
        Some("application/json") => Some(true),
        Some("application/x-www-form-urlencoded") => Some(false),
        _ => None,
    };
    let Some(is_json) = kind else {
        let mut req = req;
        req.extensions_mut()
            .insert(ParsedBody(Value::Object(Map::new())));
        return next.run(req).await;
    };

    let (mut parts, body) = req.into_parts();
    let limit = if is_json {
        JSON_LIMIT
    } else {
        URLENCODED_LIMIT
    };
    let Ok(bytes) = to_bytes(body, limit).await else {
        tracing::error!(path = %parts.uri.path(), "Unhandled error: request body too large");
        return ApiError::unhandled().into_response();
    };

    let value = if bytes.iter().all(u8::is_ascii_whitespace) {
        Ok(Value::Object(Map::new()))
    } else if is_json {
        let first = bytes.iter().find(|b| !b.is_ascii_whitespace()).copied();
        if matches!(first, Some(b'{') | Some(b'[')) {
            serde_json::from_slice::<Value>(&bytes).map_err(|_| ())
        } else {
            Err(())
        }
    } else {
        urlencoded_to_value(&bytes)
    };

    match value {
        Ok(v) => {
            parts.extensions.insert(ParsedBody(v));
            next.run(Request::from_parts(parts, Body::empty())).await
        }
        Err(()) => {
            tracing::error!(path = %parts.uri.path(), "Unhandled error: invalid request body");
            ApiError::unhandled().into_response()
        }
    }
}

/// `req.body` as a JSON value.
pub struct JsonBody(pub Value);

impl<S: Send + Sync> FromRequestParts<S> for JsonBody {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(JsonBody(
            parts
                .extensions
                .get::<ParsedBody>()
                .map(|b| b.0.clone())
                .unwrap_or_else(|| Value::Object(Map::new())),
        ))
    }
}

/// First value of a query-string parameter.
pub fn query_param(parts_query: Option<&str>, name: &str) -> Option<String> {
    let q = parts_query?;
    let pairs: Vec<(String, String)> = serde_urlencoded::from_str(q).ok()?;
    pairs.into_iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

/// `req.query` access.
pub struct Query(pub Option<String>);

impl Query {
    pub fn get(&self, name: &str) -> Option<String> {
        query_param(self.0.as_deref(), name)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Query {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Query(parts.uri.query().map(str::to_string)))
    }
}

/// Authenticated user (`authMiddleware`): `Authorization: Bearer <jwt>` or `?token=`.
#[derive(Clone, Debug)]
pub struct AuthUser {
    pub user_id: String,
    pub username: String,
}

pub fn authenticate(parts: &Parts, state: &AppState) -> Result<AuthUser, ApiError> {
    let header_token = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .map(str::to_string);
    let token = match header_token {
        Some(t) => Some(t),
        None => query_param(parts.uri.query(), "token"),
    };
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return Err(ApiError::new(
            axum::http::StatusCode::UNAUTHORIZED,
            "Authentication required",
        ));
    };
    match state.auth.verify_token(&token) {
        Ok(c) => Ok(AuthUser {
            user_id: c.sub,
            username: c.username,
        }),
        Err(e) => {
            tracing::debug!(error = %e, "Invalid token");
            Err(ApiError::new(
                axum::http::StatusCode::UNAUTHORIZED,
                "Invalid or expired token",
            ))
        }
    }
}

impl FromRequestParts<Arc<AppState>> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        authenticate(parts, state)
    }
}
