//! Router-level tests (no network, no SSH server required).

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use webterm_backend::{app::AppState, config::Config, services::db::Db};

struct TestApp {
    svc: tower_http::normalize_path::NormalizePath<axum::Router>,
    _dir: tempfile::TempDir,
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    text: String,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|_| panic!("not json: {}", self.text))
    }
}

fn config(db_path: &str) -> Config {
    Config {
        port: 0,
        node_env: "test".into(),
        master_secret: "test-master".into(),
        jwt_secret: "test-jwt".into(),
        jwt_expires_in: "24h".into(),
        db_path: db_path.into(),
        max_sessions_per_user: 5,
        session_timeout_minutes: 30,
        cors_origin: "*".into(),
    }
}

impl TestApp {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let path = path.to_str().unwrap();
        let state = AppState::new(config(path), Db::open(path).unwrap());
        Self {
            svc: webterm_backend::service(state),
            _dir: dir,
        }
    }

    async fn req(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Resp {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let body = match body {
            Some(v) => {
                b = b.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let res = self
            .svc
            .clone()
            .oneshot(b.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Resp {
            status,
            headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn register_login(&self, username: &str) -> String {
        let r = self
            .req(
                Method::POST,
                "/api/auth/register",
                None,
                Some(json!({"username": username, "email": format!("{username}@x.io"), "password": "secret1"})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        let r = self
            .req(
                Method::POST,
                "/api/auth/login",
                None,
                Some(json!({"username": username, "password": "secret1"})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK);
        r.json()["token"].as_str().unwrap().to_string()
    }
}

#[tokio::test]
async fn health_and_security_headers() {
    let app = TestApp::new();
    let r = app.req(Method::GET, "/api/health", None, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["status"], "ok");
    assert_eq!(r.headers["x-frame-options"], "SAMEORIGIN");
    assert_eq!(r.headers["access-control-allow-origin"], "*");
    assert_eq!(r.headers["access-control-allow-credentials"], "true");
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );

    // Trailing slash is tolerated like Express' non-strict routing.
    let r = app.req(Method::GET, "/api/health/", None, None).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn cors_preflight() {
    let app = TestApp::new();
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/api/auth/login")
        .header(
            "access-control-request-headers",
            "content-type,authorization",
        )
        .body(Body::empty())
        .unwrap();
    let res = app.svc.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let h = res.headers();
    assert_eq!(
        h["access-control-allow-methods"],
        "GET,HEAD,PUT,PATCH,POST,DELETE"
    );
    assert_eq!(
        h["access-control-allow-headers"],
        "content-type,authorization"
    );
}

#[tokio::test]
async fn unknown_routes() {
    let app = TestApp::new();
    let r = app.req(Method::GET, "/api/nope", None, None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.text.contains("<pre>Cannot GET /api/nope</pre>"));

    // Routers behind authMiddleware answer 401 before 404.
    let r = app
        .req(Method::GET, "/api/connections/x/y/z", None, None)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.json(), json!({"error": "Authentication required"}));
}

#[tokio::test]
async fn auth_flow() {
    let app = TestApp::new();

    let r = app
        .req(Method::POST, "/api/auth/register", None, Some(json!({})))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let body = r.json();
    assert_eq!(body["error"], "Validation error");
    assert_eq!(
        body["details"][0],
        json!({"code": "invalid_type", "expected": "string", "received": "undefined", "path": ["username"], "message": "Required"})
    );

    let token = app.register_login("alice").await;

    let r = app
        .req(
            Method::POST,
            "/api/auth/register",
            None,
            Some(json!({"username": "alice", "email": "other@x.io", "password": "secret1"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json(), json!({"error": "Username already exists"}));

    let r = app
        .req(
            Method::POST,
            "/api/auth/login",
            None,
            Some(json!({"username": "alice", "password": "bad"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.json(), json!({"error": "Invalid username or password"}));

    let r = app
        .req(Method::GET, "/api/auth/me", Some(&token), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let user = &r.json()["user"];
    assert_eq!(user["username"], "alice");
    assert_eq!(user["email"], "alice@x.io");
    assert!(user.get("passwordHash").is_none());

    let r = app
        .req(Method::GET, "/api/auth/me", Some("garbage"), None)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.json(), json!({"error": "Invalid or expired token"}));

    // Token via query string (EventSource).
    let r = app
        .req(
            Method::GET,
            &format!("/api/auth/me?token={token}"),
            None,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn connections_crud_and_isolation() {
    let app = TestApp::new();
    let alice = app.register_login("alice").await;
    let bob = app.register_login("bob").await;

    let r = app
        .req(
            Method::POST,
            "/api/connections",
            Some(&alice),
            Some(json!({"name": "srv"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let r = app
        .req(
            Method::POST,
            "/api/connections",
            Some(&alice),
            Some(json!({"name": "srv", "host": "10.0.0.1", "username": "root", "authType": "password", "password": "pw"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let conn = r.json();
    let id = conn["id"].as_str().unwrap().to_string();
    assert_eq!(conn["port"], 22);
    assert_eq!(conn["authType"], "password");
    assert!(conn.get("encryptedPassword").is_none());

    let r = app
        .req(Method::GET, "/api/connections", Some(&alice), None)
        .await;
    assert_eq!(r.json().as_array().unwrap().len(), 1);
    assert_eq!(r.json()[0]["hasPassword"], true);
    assert_eq!(r.json()[0]["hasPrivateKey"], false);

    let r = app
        .req(
            Method::GET,
            &format!("/api/connections/{id}"),
            Some(&bob),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    let r = app
        .req(
            Method::PUT,
            &format!("/api/connections/{id}"),
            Some(&alice),
            Some(json!({"name": "srv2", "host": "10.0.0.1", "port": 2222, "username": "root", "authType": "password"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["port"], 2222);
    // Omitted password keeps the stored secret.
    let r = app
        .req(
            Method::GET,
            &format!("/api/connections/{id}"),
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(r.json()["hasPassword"], true);

    let r = app
        .req(
            Method::DELETE,
            &format!("/api/connections/{id}"),
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = app
        .req(
            Method::GET,
            &format!("/api/connections/{id}"),
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn history_dedup_and_cap() {
    let app = TestApp::new();
    let t = app.register_login("alice").await;
    for i in 0..20 {
        let r = app
            .req(
                Method::POST,
                "/api/history",
                Some(&t),
                Some(json!({"command": format!("cmd{i}")})),
            )
            .await;
        assert_eq!(r.json(), json!({"success": true}));
    }
    app.req(
        Method::POST,
        "/api/history",
        Some(&t),
        Some(json!({"command": "cmd10"})),
    )
    .await;
    let r = app.req(Method::GET, "/api/history", Some(&t), None).await;
    let cmds = r.json()["commands"].as_array().unwrap().clone();
    assert_eq!(cmds.len(), 15);
    assert_eq!(cmds[0], "cmd10");
    assert_eq!(cmds[1], "cmd19");
    assert_eq!(cmds.iter().filter(|c| *c == "cmd10").count(), 1);

    let r = app
        .req(
            Method::POST,
            "/api/history",
            Some(&t),
            Some(json!({"command": ""})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    app.req(Method::DELETE, "/api/history", Some(&t), None)
        .await;
    let r = app.req(Method::GET, "/api/history", Some(&t), None).await;
    assert_eq!(r.json(), json!({"commands": []}));
}

#[tokio::test]
async fn sessions_require_existing_resources() {
    let app = TestApp::new();
    let t = app.register_login("alice").await;
    let r = app
        .req(Method::GET, "/api/terminal/sessions", Some(&t), None)
        .await;
    assert_eq!(r.json(), json!([]));

    let missing = "00000000-0000-4000-8000-000000000000";
    let r = app
        .req(
            Method::POST,
            "/api/terminal/sessions",
            Some(&t),
            Some(json!({"connectionId": missing})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);

    let r = app
        .req(
            Method::GET,
            "/api/sftp/sessions/nope/list?path=/",
            Some(&t),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
}
