use std::sync::LazyLock;

use axum::{extract::State, http::StatusCode};
use regex::Regex;
use serde_json::json;

use crate::app::SharedState;
use crate::error::{ApiError, ApiResult, json_response, ok};
use crate::extract::{AuthUser, JsonBody};
use crate::services::auth::AuthError;
use crate::validate::{Check, Validator};

static USERNAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_-]+$").unwrap());

pub async fn register(State(state): State<SharedState>, JsonBody(body): JsonBody) -> ApiResult {
    let mut v = Validator::new(&body);
    let username = v.string(
        "username",
        &[Check::Min(3), Check::Max(32), Check::Regex(&USERNAME_RE)],
    );
    let email = v.string("email", &[Check::Email]);
    let password = v.string("password", &[Check::Min(6), Check::Max(128)]);
    v.finish()?;
    let (username, email, password) = (username.unwrap(), email.unwrap(), password.unwrap());

    match state.auth.create_user(&username, &email, &password).await {
        Ok(user) => Ok(json_response(
            StatusCode::CREATED,
            &json!({ "user": user.public() }),
        )),
        Err(e @ (AuthError::UsernameExists | AuthError::EmailExists)) => {
            Err(ApiError::new(StatusCode::CONFLICT, e.to_string()))
        }
        Err(e) => {
            tracing::error!(error = %e, "Registration error");
            Err(ApiError::internal("Registration failed"))
        }
    }
}

pub async fn login(State(state): State<SharedState>, JsonBody(body): JsonBody) -> ApiResult {
    let mut v = Validator::new(&body);
    let username = v.string("username", &[]);
    let password = v.string("password", &[]);
    v.finish()?;

    match state
        .auth
        .authenticate(&username.unwrap(), &password.unwrap())
        .await
    {
        Ok((user, token)) => Ok(ok(&json!({ "user": user.public(), "token": token }))),
        Err(AuthError::InvalidCredentials) => Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Invalid username or password",
        )),
        Err(e) => {
            tracing::error!(error = %e, "Login error");
            Err(ApiError::internal("Login failed"))
        }
    }
}

pub async fn me(State(state): State<SharedState>, user: AuthUser) -> ApiResult {
    match state.auth.get_user(&user.user_id).await {
        Ok(Some(u)) => Ok(ok(&json!({ "user": u.public() }))),
        Ok(None) => Err(ApiError::not_found("User not found")),
        Err(e) => {
            tracing::error!(error = %e, "Get user error");
            Err(ApiError::internal("Failed to get user info"))
        }
    }
}
