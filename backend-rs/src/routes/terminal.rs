use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use bytes::Bytes;
use serde_json::json;
use tokio::time::{Instant, interval_at};

use crate::app::SharedState;
use crate::error::{ApiError, ApiResult, json_response, ok};
use crate::extract::{AuthUser, JsonBody};
use crate::services::ssh;
use crate::services::terminal::{TerminalSession, Terminals};
use crate::util::b64_decode_lenient;
use crate::validate::{Check, Validator};

const PING_INTERVAL: Duration = Duration::from_secs(15);

fn owned_session(
    state: &SharedState,
    user: &AuthUser,
    id: &str,
) -> Result<Arc<TerminalSession>, ApiError> {
    let session = state
        .terminals
        .get(id)
        .ok_or_else(|| ApiError::not_found("Session not found"))?;
    if session.user_id != user.user_id {
        return Err(ApiError::forbidden());
    }
    Ok(session)
}

pub async fn list(State(state): State<SharedState>, user: AuthUser) -> ApiResult {
    Ok(ok(&state.terminals.list_for_user(&user.user_id)))
}

pub async fn create(
    State(state): State<SharedState>,
    user: AuthUser,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let mut v = Validator::new(&body);
    let connection_id = v.string("connectionId", &[Check::Uuid]);
    v.finish()?;
    let connection_id = connection_id.unwrap();

    let fail = |e: String| {
        tracing::error!(error = %e, "Create terminal session error");
        let msg = if e.is_empty() {
            "Failed to create session".to_string()
        } else {
            e
        };
        ApiError::internal(msg)
    };

    let data = state
        .db
        .get(&format!("connection:{}:{connection_id}", user.user_id))
        .await
        .map_err(|e| fail(e.to_string()))?;
    let Some(data) = data.filter(|d| !d.is_empty()) else {
        return Err(ApiError::not_found("Connection not found"));
    };
    let conn = serde_json::from_str(&data).map_err(|e| fail(e.to_string()))?;

    state.terminals.check_limit(&user.user_id).map_err(fail)?;
    let creds = ssh::credentials(&state.crypto, &conn).map_err(|e| fail(e.to_string()))?;
    let session_id = state
        .terminals
        .create(&user.user_id, &conn, creds)
        .await
        .map_err(fail)?;
    Ok(json_response(
        StatusCode::CREATED,
        &json!({ "sessionId": session_id }),
    ))
}

/// Unregisters the SSE client when the response body is dropped.
struct ClientGuard {
    terminals: Arc<Terminals>,
    session_id: String,
    client_id: u64,
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.terminals
            .remove_client(&self.session_id, self.client_id);
    }
}

pub async fn stream(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> ApiResult {
    let session = match state.terminals.get(&id) {
        Some(s) => s,
        None => {
            tracing::error!(session_id = %id, "SSE stream: session not found");
            return Err(ApiError::not_found("Session not found"));
        }
    };
    if session.user_id != user.user_id {
        return Err(ApiError::forbidden());
    }

    let (client_id, mut rx) = state.terminals.add_client(&session);
    tracing::info!(session_id = %id, "SSE client connected");
    let guard = ClientGuard {
        terminals: state.terminals.clone(),
        session_id: id.clone(),
        client_id,
    };
    let padding = format!(":{}\n\n", " ".repeat(2048));
    let connected = format!("event: connected\ndata: {}\n\n", json!({ "sessionId": id }));

    let body = async_stream::stream! {
        let _guard = guard;
        yield Ok::<Bytes, Infallible>(Bytes::from(padding));
        yield Ok(Bytes::from(connected));
        let mut ping = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        loop {
            tokio::select! {
                ev = rx.recv() => match ev {
                    Some(ev) => {
                        yield Ok(Bytes::from(ev.render()));
                        if ev.is_terminal() {
                            break;
                        }
                    }
                    None => break,
                },
                _ = ping.tick() => yield Ok(Bytes::from_static(b"event: ping\ndata: {}\n\n")),
            }
        }
    };

    let mut res = Response::new(Body::from_stream(body));
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    h.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("none"));
    Ok(res)
}

pub async fn input(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let mut v = Validator::new(&body);
    let data = v.string("data", &[]);
    v.finish()?;
    let session = owned_session(&state, &user, &id)?;

    // Like a Node stream write, a write to a closing channel is not reported.
    if let Err(e) = state
        .terminals
        .send_input(&session, b64_decode_lenient(&data.unwrap()))
        .await
    {
        tracing::debug!(session_id = %id, error = %e, "Send input ignored");
    }
    Ok(ok(&json!({ "success": true })))
}

pub async fn resize(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let mut v = Validator::new(&body);
    let cols = v.int("cols", 1, 500, None);
    let rows = v.int("rows", 1, 200, None);
    v.finish()?;
    let session = owned_session(&state, &user, &id)?;

    if let Err(e) = state
        .terminals
        .resize(&session, cols.unwrap() as u32, rows.unwrap() as u32)
        .await
    {
        tracing::debug!(session_id = %id, error = %e, "Resize ignored");
    }
    Ok(ok(&json!({ "success": true })))
}

pub async fn close(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> ApiResult {
    owned_session(&state, &user, &id)?;
    state.terminals.close(&id).await;
    Ok(ok(&json!({ "success": true })))
}
