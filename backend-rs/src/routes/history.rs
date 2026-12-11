use axum::extract::State;
use serde_json::json;

use crate::app::SharedState;
use crate::error::{ApiError, ApiResult, ok};
use crate::extract::{AuthUser, JsonBody};
use crate::validate::{Check, Validator};

pub const MAX_HISTORY: usize = 15;

fn key(user_id: &str) -> String {
    format!("history:{user_id}")
}

async fn load(state: &SharedState, user_id: &str) -> anyhow::Result<Vec<String>> {
    match state.db.get(&key(user_id)).await? {
        Some(d) if !d.is_empty() => Ok(serde_json::from_str(&d)?),
        _ => Ok(Vec::new()),
    }
}

/// Moves `command` to the front, removing duplicates and trimming to `MAX_HISTORY`.
pub fn push_command(mut commands: Vec<String>, command: String) -> Vec<String> {
    commands.retain(|c| *c != command);
    commands.insert(0, command);
    commands.truncate(MAX_HISTORY);
    commands
}

pub async fn list(State(state): State<SharedState>, user: AuthUser) -> ApiResult {
    match load(&state, &user.user_id).await {
        Ok(commands) => Ok(ok(&json!({ "commands": commands }))),
        Err(e) => {
            tracing::error!(error = %e, "Get command history error");
            Err(ApiError::internal("Failed to get command history"))
        }
    }
}

pub async fn add(
    State(state): State<SharedState>,
    user: AuthUser,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let mut v = Validator::new(&body);
    let command = v.string("command", &[Check::Min(1), Check::Max(4096)]);
    v.finish()?;

    let result: anyhow::Result<()> = async {
        let commands = push_command(load(&state, &user.user_id).await?, command.unwrap());
        state
            .db
            .put(&key(&user.user_id), &serde_json::to_string(&commands)?)
            .await
    }
    .await;
    match result {
        Ok(()) => Ok(ok(&json!({ "success": true }))),
        Err(e) => {
            tracing::error!(error = %e, "Add command history error");
            Err(ApiError::internal("Failed to add command"))
        }
    }
}

pub async fn clear(State(state): State<SharedState>, user: AuthUser) -> ApiResult {
    match state.db.del(&key(&user.user_id)).await {
        Ok(()) => Ok(ok(&json!({ "success": true }))),
        Err(e) => {
            tracing::error!(error = %e, "Clear command history error");
            Err(ApiError::internal("Failed to clear history"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_and_trim() {
        let mut h: Vec<String> = (0..15).map(|i| i.to_string()).collect();
        h = push_command(h, "5".into());
        assert_eq!(h[0], "5");
        assert_eq!(h.len(), 15);
        h = push_command(h, "new".into());
        assert_eq!(h.len(), 15);
        assert_eq!(h[0], "new");
        assert_eq!(h[1], "5");
        assert!(!h.contains(&"14".to_string()));
    }
}
