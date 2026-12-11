//! Cross-implementation compatibility: data produced by the legacy Node.js
//! backend (see `scripts/gen-fixtures.mjs`) must be readable by the Rust one.

use std::path::{Path, PathBuf};

use serde_json::Value;
use webterm_backend::services::{auth::AuthService, crypto::Crypto, db::Db};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn meta() -> Value {
    let raw = std::fs::read_to_string(fixtures().join("node-fixtures.json")).unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap()
}

/// Opening a LevelDB mutates it, so work on a scratch copy.
fn copy_db() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(fixtures().join("node-leveldb")).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
    }
    dir
}

#[test]
fn decrypts_node_ciphertext() {
    let m = meta();
    let crypto = Crypto::new(s(&m, "masterSecret"));
    let plain = crypto
        .decrypt(s(&m, "ciphertext"), s(&m, "userId"))
        .unwrap();
    assert_eq!(plain, s(&m, "secretText"));
    assert!(crypto.decrypt(s(&m, "ciphertext"), "other-user").is_err());
}

#[tokio::test]
async fn reads_node_leveldb_and_authenticates() {
    let m = meta();
    let dir = copy_db();
    let db = Db::open(dir.path().to_str().unwrap()).unwrap();
    let uid = s(&m, "userId");

    assert_eq!(
        db.get("user:username:alice").await.unwrap().as_deref(),
        Some(uid)
    );
    assert_eq!(
        db.get("user:email:alice@example.com")
            .await
            .unwrap()
            .as_deref(),
        Some(uid)
    );
    assert_eq!(db.get("unicode:键").await.unwrap().as_deref(), Some("值✓"));
    let history: Vec<String> =
        serde_json::from_str(&db.get(&format!("history:{uid}")).await.unwrap().unwrap()).unwrap();
    assert_eq!(history, ["ls -la", "echo 你好"]);

    // Table entries shadowed by later log deletes/overwrites; survivors are i % 4 == 3.
    let conns = db.get_many(&format!("conn:{uid}:")).await.unwrap();
    assert_eq!(conns.len(), 250);
    assert!(conns.windows(2).all(|w| w[0].0 < w[1].0));
    let idx = |k: &str| k.rsplit('-').next().unwrap().parse::<u32>().unwrap();
    assert!(conns.iter().all(|(k, _)| idx(k) % 4 == 3));
    let first: Value = serde_json::from_str(&conns[0].1).unwrap();
    assert_eq!(first["name"], "host-3-updated");

    // Node-generated bcrypt hash, verified through the real login path.
    let auth = AuthService::new(db.clone(), s(&m, "jwtSecret"), "24h");
    let (user, token) = auth.authenticate("alice", s(&m, "password")).await.unwrap();
    assert_eq!(user.id, uid);
    assert_eq!(auth.verify_token(&token).unwrap().sub, uid);
    assert!(auth.authenticate("alice", "wrong").await.is_err());

    // Node-issued JWT is accepted.
    let claims = auth.verify_token(s(&m, "token")).unwrap();
    assert_eq!(claims.sub, uid);
    assert_eq!(claims.username, "alice");

    // Writes after migration persist across a reopen.
    db.put("user:username:bob", "b").await.unwrap();
    db.del("user:username:alice").await.unwrap();
    db.close().await.unwrap();
    let db = Db::open(dir.path().to_str().unwrap()).unwrap();
    assert_eq!(
        db.get("user:username:bob").await.unwrap().as_deref(),
        Some("b")
    );
    assert_eq!(db.get("user:username:alice").await.unwrap(), None);
    db.close().await.unwrap();
}
