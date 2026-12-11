//! SSH connection establishment shared by terminal, SFTP and "test connection".
//! Error messages mimic the ones produced by the Node `ssh2` library so that
//! API consumers see the same strings.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use russh::client::{self, DisconnectReason, Handle};
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::models::Connection;
use crate::services::crypto::{Crypto, CryptoError};

pub const READY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Credentials {
    pub password: Option<String>,
    pub private_key: Option<String>,
}

/// Decrypts the stored secret matching the connection's auth type.
pub fn credentials(crypto: &Crypto, conn: &Connection) -> Result<Credentials, CryptoError> {
    let mut c = Credentials::default();
    match (
        conn.auth_type.as_str(),
        conn.encrypted_password.as_deref(),
        conn.encrypted_private_key.as_deref(),
    ) {
        ("password", Some(p), _) if !p.is_empty() => {
            c.password = Some(crypto.decrypt(p, &conn.user_id)?)
        }
        ("privateKey", _, Some(k)) if !k.is_empty() => {
            c.private_key = Some(crypto.decrypt(k, &conn.user_id)?)
        }
        _ => {}
    }
    Ok(c)
}

/// russh event handler: accepts any host key (same as the TS backend) and
/// reports fatal connection errors through an optional channel.
pub struct ClientHandler {
    errors: Option<mpsc::UnboundedSender<String>>,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }

    async fn disconnected(
        &mut self,
        reason: DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        match reason {
            DisconnectReason::ReceivedDisconnect(_) => Ok(()),
            DisconnectReason::Error(e) => {
                if let Some(tx) = &self.errors {
                    let _ = tx.send(e.to_string());
                }
                Err(e)
            }
        }
    }
}

pub type SshHandle = Handle<ClientHandler>;

fn errno(kind: io::ErrorKind) -> Option<&'static str> {
    use io::ErrorKind::*;
    Some(match kind {
        ConnectionRefused => "ECONNREFUSED",
        ConnectionReset => "ECONNRESET",
        TimedOut => "ETIMEDOUT",
        HostUnreachable => "EHOSTUNREACH",
        NetworkUnreachable => "ENETUNREACH",
        AddrNotAvailable => "EADDRNOTAVAIL",
        _ => return None,
    })
}

async fn tcp_connect(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| format!("getaddrinfo ENOTFOUND {host}"))?
        .collect();
    let mut last = format!("getaddrinfo ENOTFOUND {host}");
    for addr in addrs {
        match TcpStream::connect(addr).await {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => {
                last = match errno(e.kind()) {
                    Some(code) => format!("connect {code} {}:{}", addr.ip(), addr.port()),
                    None => e.to_string(),
                };
            }
        }
    }
    Err(last)
}

pub async fn connect_untimed(
    conn: &Connection,
    creds: &Credentials,
    errors: Option<mpsc::UnboundedSender<String>>,
) -> Result<SshHandle, String> {
    let stream = tcp_connect(&conn.host, conn.port).await?;
    let config = Arc::new(client::Config {
        inactivity_timeout: None,
        ..Default::default()
    });
    let mut handle = client::connect_stream(config, stream, ClientHandler { errors })
        .await
        .map_err(|e| e.to_string())?;

    let user = conn.username.clone();
    let result = if let Some(pw) = &creds.password {
        handle.authenticate_password(user, pw.clone()).await
    } else if let Some(key) = &creds.private_key {
        let key =
            decode_secret_key(key, None).map_err(|e| format!("Cannot parse privateKey: {e}"))?;
        let hash = if key.algorithm().is_rsa() {
            handle
                .best_supported_rsa_hash()
                .await
                .map_err(|e| e.to_string())?
                .flatten()
        } else {
            None
        };
        handle
            .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
            .await
    } else {
        handle.authenticate_none(user).await
    }
    .map_err(|e| e.to_string())?;

    if !result.success() {
        return Err("All configured authentication methods failed".into());
    }
    Ok(handle)
}

/// Connects and authenticates, bounded by the 10 s `readyTimeout`.
pub async fn connect(
    conn: &Connection,
    creds: &Credentials,
    errors: Option<mpsc::UnboundedSender<String>>,
) -> Result<SshHandle, String> {
    match tokio::time::timeout(READY_TIMEOUT, connect_untimed(conn, creds, errors)).await {
        Ok(r) => r,
        Err(_) => Err("Timed out while waiting for handshake".into()),
    }
}

pub async fn disconnect(handle: &SshHandle) {
    let _ = handle
        .disconnect(russh::Disconnect::ByApplication, "", "English")
        .await;
}
