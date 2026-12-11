use anyhow::anyhow;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};

use crate::models::User;
use crate::services::db::Db;
use crate::util::{now_iso, parse_ms};

const BCRYPT_ROUNDS: u32 = 12;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,
    pub username: String,
    pub iat: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("Username already exists")]
    UsernameExists,
    #[error("Email already exists")]
    EmailExists,
    #[error("Invalid credentials")]
    InvalidCredentials,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

#[derive(Clone)]
pub struct AuthService {
    db: Db,
    jwt_secret: String,
    jwt_expires_in: String,
}

impl AuthService {
    pub fn new(db: Db, jwt_secret: impl Into<String>, jwt_expires_in: impl Into<String>) -> Self {
        Self {
            db,
            jwt_secret: jwt_secret.into(),
            jwt_expires_in: jwt_expires_in.into(),
        }
    }

    pub async fn create_user(
        &self,
        username: &str,
        email: &str,
        password: &str,
    ) -> Result<User, AuthError> {
        if is_truthy(self.db.get(&format!("user:username:{username}")).await?) {
            return Err(AuthError::UsernameExists);
        }
        if is_truthy(self.db.get(&format!("user:email:{email}")).await?) {
            return Err(AuthError::EmailExists);
        }

        let id = uuid::Uuid::new_v4().to_string();
        let pw = password.to_string();
        let password_hash = tokio::task::spawn_blocking(move || bcrypt::hash(pw, BCRYPT_ROUNDS))
            .await
            .map_err(|e| anyhow!(e))?
            .map_err(|e| anyhow!(e))?;
        let now = now_iso();
        let user = User {
            id: id.clone(),
            username: username.to_string(),
            email: email.to_string(),
            password_hash,
            created_at: now.clone(),
            updated_at: now,
        };

        let json = serde_json::to_string(&user).map_err(|e| anyhow!(e))?;
        self.db.put(&format!("user:{id}"), &json).await?;
        self.db
            .put(&format!("user:username:{username}"), &id)
            .await?;
        self.db.put(&format!("user:email:{email}"), &id).await?;
        tracing::info!(user_id = %id, username, "User created");
        Ok(user)
    }

    pub async fn authenticate(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(User, String), AuthError> {
        let Some(user_id) = self
            .db
            .get(&format!("user:username:{username}"))
            .await?
            .filter(|s| !s.is_empty())
        else {
            return Err(AuthError::InvalidCredentials);
        };
        let Some(data) = self
            .db
            .get(&format!("user:{user_id}"))
            .await?
            .filter(|s| !s.is_empty())
        else {
            return Err(AuthError::InvalidCredentials);
        };
        let user: User = serde_json::from_str(&data).map_err(|e| anyhow!(e))?;

        let pw = password.to_string();
        let hash = user.password_hash.clone();
        // Node's bcrypt.compare resolves false (not an error) on malformed hashes.
        let matched =
            tokio::task::spawn_blocking(move || bcrypt::verify(pw, &hash).unwrap_or(false))
                .await
                .map_err(|e| anyhow!(e))?;
        if !matched {
            return Err(AuthError::InvalidCredentials);
        }

        let token = self.generate_token(&user)?;
        tracing::info!(user_id = %user.id, "User authenticated");
        Ok((user, token))
    }

    pub async fn get_user(&self, id: &str) -> anyhow::Result<Option<User>> {
        match self.db.get(&format!("user:{id}")).await? {
            Some(d) if !d.is_empty() => Ok(Some(serde_json::from_str(&d)?)),
            _ => Ok(None),
        }
    }

    pub fn generate_token(&self, user: &User) -> anyhow::Result<String> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let iat = now_ms.div_euclid(1000);
        let span = parse_ms(&self.jwt_expires_in).ok_or_else(|| {
            anyhow!("\"expiresIn\" should be a number of seconds or string representing a timespan")
        })?;
        let exp = (iat as f64 + span / 1000.0).floor() as i64;
        let claims = Claims {
            sub: user.id.clone(),
            username: user.username.clone(),
            iat,
            exp: Some(exp),
        };
        Ok(jsonwebtoken::encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(self.jwt_secret.as_bytes())?,
        )?)
    }

    pub fn verify_token(&self, token: &str) -> anyhow::Result<Claims> {
        let header = jsonwebtoken::decode_header(token)?;
        let alg = match header.alg {
            a @ (Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512) => a,
            _ => return Err(anyhow!("invalid algorithm")),
        };
        let mut v = Validation::new(alg);
        v.leeway = 0;
        v.validate_exp = true;
        v.validate_nbf = true;
        v.required_spec_claims.clear();
        let data = jsonwebtoken::decode::<Claims>(
            token,
            &DecodingKey::from_secret(self.jwt_secret.as_bytes())?,
            &v,
        )?;
        Ok(data.claims)
    }
}

fn is_truthy(v: Option<String>) -> bool {
    v.is_some_and(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc(expires: &str) -> (tempfile::TempDir, AuthService) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("db").to_str().unwrap()).unwrap();
        (dir, AuthService::new(db, "jwt-secret", expires))
    }

    fn user() -> User {
        User {
            id: "u1".into(),
            username: "alice".into(),
            email: "a@example.com".into(),
            password_hash: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[tokio::test]
    async fn token_roundtrip_and_expiry() {
        let (_d, s) = svc("24h");
        let t = s.generate_token(&user()).unwrap();
        let c = s.verify_token(&t).unwrap();
        assert_eq!(c.sub, "u1");
        assert_eq!(c.exp.unwrap() - c.iat, 86_400);

        let (_d2, other) = svc("24h");
        let bad = AuthService::new(other.db.clone(), "other-secret", "24h");
        assert!(bad.verify_token(&t).is_err());

        let (_d3, s) = svc("-10s");
        let t = s.generate_token(&user()).unwrap();
        assert!(s.verify_token(&t).is_err());

        let (_d4, s) = svc("not a timespan");
        assert!(s.generate_token(&user()).is_err());
    }

    #[tokio::test]
    async fn register_and_login() {
        let (_d, s) = svc("1h");
        let u = s
            .create_user("alice", "a@example.com", "secret1")
            .await
            .unwrap();
        assert!(u.password_hash.starts_with("$2b$12$"));
        assert!(matches!(
            s.create_user("alice", "b@example.com", "secret1").await,
            Err(AuthError::UsernameExists)
        ));
        assert!(matches!(
            s.create_user("bob", "a@example.com", "secret1").await,
            Err(AuthError::EmailExists)
        ));
        let (lu, token) = s.authenticate("alice", "secret1").await.unwrap();
        assert_eq!(lu.id, u.id);
        assert_eq!(s.verify_token(&token).unwrap().username, "alice");
        assert!(matches!(
            s.authenticate("alice", "wrong").await,
            Err(AuthError::InvalidCredentials)
        ));
        assert!(matches!(
            s.authenticate("nobody", "x").await,
            Err(AuthError::InvalidCredentials)
        ));
    }
}
