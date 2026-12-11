use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Stored at `user:<id>`. Field order matches the TS backend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: String,
    pub username: String,
    pub email: String,
    pub password_hash: String,
    pub created_at: String,
    pub updated_at: String,
}

impl User {
    pub fn public(&self) -> Value {
        json!({ "id": self.id, "username": self.username, "email": self.email })
    }
}

/// Stored at `connection:<userId>:<id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_type: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_private_key: Option<String>,
}

impl Connection {
    /// Connection without the encrypted secrets (POST/PUT responses).
    pub fn safe(&self) -> Value {
        json!({
            "id": self.id,
            "userId": self.user_id,
            "name": self.name,
            "host": self.host,
            "port": self.port,
            "username": self.username,
            "authType": self.auth_type,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        })
    }

    /// Safe view plus `hasPassword` / `hasPrivateKey` (GET responses).
    pub fn safe_with_flags(&self) -> Value {
        let mut v = self.safe();
        let m = v.as_object_mut().expect("object");
        m.insert(
            "hasPassword".into(),
            json!(
                self.encrypted_password
                    .as_deref()
                    .is_some_and(|s| !s.is_empty())
            ),
        );
        m.insert(
            "hasPrivateKey".into(),
            json!(
                self.encrypted_private_key
                    .as_deref()
                    .is_some_and(|s| !s.is_empty())
            ),
        );
        v
    }
}
