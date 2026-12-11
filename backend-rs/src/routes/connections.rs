use std::time::Duration;

use axum::{
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};

use crate::app::SharedState;
use crate::error::{ApiError, ApiResult, json_response, ok};
use crate::extract::{AuthUser, JsonBody};
use crate::models::Connection;
use crate::services::ssh;
use crate::util::now_iso;
use crate::validate::{Check, Validator};

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

struct ConnectionInput {
    name: String,
    host: String,
    port: u16,
    username: String,
    auth_type: String,
    password: Option<String>,
    private_key: Option<String>,
}

fn parse_input(body: &Value) -> Result<ConnectionInput, ApiError> {
    let mut v = Validator::new(body);
    let name = v.string("name", &[Check::Min(1), Check::Max(128)]);
    let host = v.string("host", &[Check::Min(1), Check::Max(256)]);
    let port = v.int("port", 1, 65535, Some(22));
    let username = v.string("username", &[Check::Min(1), Check::Max(128)]);
    let auth_type = v.one_of("authType", &["password", "privateKey"]);
    let password = v.opt_string("password");
    let private_key = v.opt_string("privateKey");
    v.finish()?;
    Ok(ConnectionInput {
        name: name.unwrap(),
        host: host.unwrap(),
        port: port.unwrap() as u16,
        username: username.unwrap(),
        auth_type: auth_type.unwrap(),
        password: password.filter(|s| !s.is_empty()),
        private_key: private_key.filter(|s| !s.is_empty()),
    })
}

fn key(user_id: &str, id: &str) -> String {
    format!("connection:{user_id}:{id}")
}

pub async fn list(State(state): State<SharedState>, user: AuthUser) -> ApiResult {
    let result: anyhow::Result<Vec<Value>> = async {
        let entries = state
            .db
            .get_many(&format!("connection:{}:", user.user_id))
            .await?;
        entries
            .iter()
            .map(|(_, v)| Ok(serde_json::from_str::<Connection>(v)?.safe_with_flags()))
            .collect()
    }
    .await;
    match result {
        Ok(list) => Ok(ok(&list)),
        Err(e) => {
            tracing::error!(error = %e, "List connections error");
            Err(ApiError::internal("Failed to list connections"))
        }
    }
}

async fn load(state: &SharedState, user_id: &str, id: &str) -> anyhow::Result<Option<Connection>> {
    match state.db.get(&key(user_id, id)).await? {
        Some(d) if !d.is_empty() => Ok(Some(serde_json::from_str(&d)?)),
        _ => Ok(None),
    }
}

pub async fn get_one(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> ApiResult {
    match load(&state, &user.user_id, &id).await {
        Ok(Some(c)) => Ok(ok(&c.safe_with_flags())),
        Ok(None) => Err(ApiError::not_found("Connection not found")),
        Err(e) => {
            tracing::error!(error = %e, "Get connection error");
            Err(ApiError::internal("Failed to get connection"))
        }
    }
}

pub async fn create(
    State(state): State<SharedState>,
    user: AuthUser,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let input = parse_input(&body)?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_iso();
    let mut conn = Connection {
        id: id.clone(),
        user_id: user.user_id.clone(),
        name: input.name,
        host: input.host,
        port: input.port,
        username: input.username,
        auth_type: input.auth_type,
        created_at: now.clone(),
        updated_at: now,
        encrypted_password: None,
        encrypted_private_key: None,
    };
    if conn.auth_type == "password" {
        if let Some(p) = &input.password {
            conn.encrypted_password = Some(state.crypto.encrypt(p, &user.user_id));
        }
    } else if let Some(k) = &input.private_key {
        conn.encrypted_private_key = Some(state.crypto.encrypt(k, &user.user_id));
    }

    let saved: anyhow::Result<()> = async {
        let json = serde_json::to_string(&conn)?;
        state.db.put(&key(&user.user_id, &id), &json).await
    }
    .await;
    match saved {
        Ok(()) => {
            tracing::info!(connection_id = %id, "Connection created");
            Ok(json_response(StatusCode::CREATED, &conn.safe()))
        }
        Err(e) => {
            tracing::error!(error = %e, "Create connection error");
            Err(ApiError::internal("Failed to create connection"))
        }
    }
}

pub async fn update(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let input = parse_input(&body)?;
    let fail = |e: anyhow::Error| {
        tracing::error!(error = %e, "Update connection error");
        ApiError::internal("Failed to update connection")
    };
    let Some(mut conn) = load(&state, &user.user_id, &id).await.map_err(fail)? else {
        return Err(ApiError::not_found("Connection not found"));
    };

    conn.name = input.name;
    conn.host = input.host;
    conn.port = input.port;
    conn.username = input.username;
    conn.auth_type = input.auth_type;
    conn.updated_at = now_iso();
    if conn.auth_type == "password" {
        conn.encrypted_private_key = None;
        if let Some(p) = &input.password {
            conn.encrypted_password = Some(state.crypto.encrypt(p, &user.user_id));
        }
    } else {
        conn.encrypted_password = None;
        if let Some(k) = &input.private_key {
            conn.encrypted_private_key = Some(state.crypto.encrypt(k, &user.user_id));
        }
    }

    let json = serde_json::to_string(&conn).map_err(|e| fail(e.into()))?;
    state
        .db
        .put(&key(&user.user_id, &id), &json)
        .await
        .map_err(fail)?;
    tracing::info!(connection_id = %id, "Connection updated");
    Ok(ok(&conn.safe()))
}

pub async fn remove(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> ApiResult {
    let k = key(&user.user_id, &id);
    let result: anyhow::Result<bool> = async {
        match state.db.get(&k).await? {
            Some(d) if !d.is_empty() => {
                state.db.del(&k).await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
    .await;
    match result {
        Ok(true) => {
            tracing::info!(connection_id = %id, "Connection deleted");
            Ok(ok(&json!({ "success": true })))
        }
        Ok(false) => Err(ApiError::not_found("Connection not found")),
        Err(e) => {
            tracing::error!(error = %e, "Delete connection error");
            Err(ApiError::internal("Failed to delete connection"))
        }
    }
}

pub async fn test(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> ApiResult {
    let fail = |e: String| {
        tracing::error!(error = %e, "Test connection error");
        ApiError::internal("Failed to test connection")
    };
    let Some(conn) = load(&state, &user.user_id, &id)
        .await
        .map_err(|e| fail(e.to_string()))?
    else {
        return Err(ApiError::not_found("Connection not found"));
    };
    let creds = ssh::credentials(&state.crypto, &conn).map_err(|e| fail(e.to_string()))?;

    // The outer 10 s timer starts before ssh2's readyTimeout, so it wins the race.
    let (success, message) =
        match tokio::time::timeout(TEST_TIMEOUT, ssh::connect_untimed(&conn, &creds, None)).await {
            Ok(Ok(handle)) => {
                ssh::disconnect(&handle).await;
                (true, "Connection successful".to_string())
            }
            Ok(Err(e)) => (false, e),
            Err(_) => (false, "Connection timeout".to_string()),
        };
    Ok(ok(&json!({ "success": success, "message": message })))
}
