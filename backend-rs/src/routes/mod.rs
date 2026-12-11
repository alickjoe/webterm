use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{delete, get, post},
};
use serde_json::json;

use crate::app::SharedState;
use crate::error::ok;
use crate::util::now_iso;

pub mod auth;
pub mod connections;
pub mod history;
pub mod sftp;
pub mod terminal;

async fn health() -> axum::response::Response {
    ok(&json!({ "status": "ok", "timestamp": now_iso() }))
}

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/register", post(auth::register))
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/me", get(auth::me))
        .route(
            "/api/connections",
            get(connections::list).post(connections::create),
        )
        .route(
            "/api/connections/{id}",
            get(connections::get_one)
                .put(connections::update)
                .delete(connections::remove),
        )
        .route("/api/connections/{id}/test", post(connections::test))
        .route(
            "/api/history",
            get(history::list).post(history::add).delete(history::clear),
        )
        .route(
            "/api/terminal/sessions",
            get(terminal::list).post(terminal::create),
        )
        .route("/api/terminal/sessions/{id}", delete(terminal::close))
        .route("/api/terminal/sessions/{id}/stream", get(terminal::stream))
        .route("/api/terminal/sessions/{id}/input", post(terminal::input))
        .route("/api/terminal/sessions/{id}/resize", post(terminal::resize))
        .route("/api/sftp/sessions", post(sftp::create))
        .route("/api/sftp/sessions/{id}", delete(sftp::close))
        .route("/api/sftp/sessions/{id}/list", get(sftp::list))
        .route("/api/sftp/sessions/{id}/download", get(sftp::download))
        .route(
            "/api/sftp/sessions/{id}/upload",
            post(sftp::upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/sftp/sessions/{id}/file", delete(sftp::remove))
        .route("/api/sftp/sessions/{id}/mkdir", post(sftp::mkdir))
        .route("/api/sftp/sessions/{id}/rename", post(sftp::rename))
        .route("/api/sftp/sessions/{id}/stat", get(sftp::stat))
        .route(
            "/api/sftp/sessions/{id}/file/content",
            get(sftp::read_content).put(sftp::write_content),
        )
}
