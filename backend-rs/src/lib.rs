//! WebTerm backend: a Rust port of the original Express/TypeScript server.

pub mod app;
pub mod config;
pub mod error;
pub mod extract;
pub mod models;
pub mod routes;
pub mod services;
pub mod util;
pub mod validate;

use tower::Layer;
use tower_http::normalize_path::{NormalizePath, NormalizePathLayer};

/// Builds the complete HTTP service. The router is wrapped so that a trailing
/// slash is tolerated, like Express' non-strict routing.
pub fn service(state: app::SharedState) -> NormalizePath<axum::Router> {
    NormalizePathLayer::trim_trailing_slash().layer(app::router(state))
}
