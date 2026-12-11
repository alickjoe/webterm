//! Credential encryption, byte-compatible with the TypeScript backend:
//! HKDF-SHA256(ikm = MASTER_SECRET, salt = userId, info = "webterm-encryption")
//! -> AES-256-GCM, serialized as `base64(iv):base64(tag):base64(ciphertext)`.

use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hkdf::Hkdf;
use sha2::Sha256;

use crate::util::b64_decode_lenient;

const IV_LENGTH: usize = 12;
const TAG_LENGTH: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("Invalid ciphertext format")]
    InvalidFormat,
    /// Same message Node's `decipher.final()` throws on auth failure.
    #[error("Unsupported state or unable to authenticate data")]
    Authentication,
    #[error("Invalid initialization vector")]
    InvalidIv,
}

#[derive(Clone)]
pub struct Crypto {
    master_secret: String,
}

impl Crypto {
    pub fn new(master_secret: impl Into<String>) -> Self {
        Self {
            master_secret: master_secret.into(),
        }
    }

    fn cipher(&self, user_id: &str) -> Aes256Gcm {
        let hk = Hkdf::<Sha256>::new(Some(user_id.as_bytes()), self.master_secret.as_bytes());
        let mut key = [0u8; 32];
        hk.expand(b"webterm-encryption", &mut key)
            .expect("32 bytes is a valid HKDF-SHA256 output length");
        Aes256Gcm::new_from_slice(&key).expect("valid key length")
    }

    pub fn encrypt(&self, plaintext: &str, user_id: &str) -> String {
        let iv: [u8; IV_LENGTH] = rand::random();
        let mut out = self
            .cipher(user_id)
            .encrypt(&Nonce::from(iv), plaintext.as_bytes())
            .expect("AES-GCM encryption cannot fail for in-memory buffers");
        let tag = out.split_off(out.len() - TAG_LENGTH);
        format!(
            "{}:{}:{}",
            STANDARD.encode(iv),
            STANDARD.encode(tag),
            STANDARD.encode(out)
        )
    }

    pub fn decrypt(&self, ciphertext: &str, user_id: &str) -> Result<String, CryptoError> {
        let parts: Vec<&str> = ciphertext.split(':').collect();
        if parts.len() != 3 {
            return Err(CryptoError::InvalidFormat);
        }
        let iv = b64_decode_lenient(parts[0]);
        let tag = b64_decode_lenient(parts[1]);
        let mut data = b64_decode_lenient(parts[2]);
        if iv.len() != IV_LENGTH {
            return Err(CryptoError::InvalidIv);
        }
        if tag.len() != TAG_LENGTH {
            return Err(CryptoError::Authentication);
        }
        data.extend_from_slice(&tag);
        let nonce = Nonce::try_from(iv.as_slice()).map_err(|_| CryptoError::InvalidIv)?;
        let plain = self
            .cipher(user_id)
            .decrypt(
                &nonce,
                Payload {
                    msg: &data,
                    aad: b"",
                },
            )
            .map_err(|_| CryptoError::Authentication)?;
        Ok(String::from_utf8_lossy(&plain).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let c = Crypto::new("secret");
        let ct = c.encrypt("hunter2 密码", "user-1");
        assert_eq!(ct.split(':').count(), 3);
        assert_eq!(c.decrypt(&ct, "user-1").unwrap(), "hunter2 密码");
        assert!(c.decrypt(&ct, "user-2").is_err());
        assert!(matches!(
            c.decrypt("abc", "user-1"),
            Err(CryptoError::InvalidFormat)
        ));
    }
}
