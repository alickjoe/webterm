//! SFTP sessions (no per-user limit and no idle timeout, as in the TS backend).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags};
use serde::Serialize;
use tokio::sync::mpsc;

use crate::models::Connection;
use crate::services::ssh::{self, Credentials, SshHandle};
use crate::util::iso;

const REQUEST_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    pub modified_at: String,
    pub permissions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
}

impl FileEntry {
    pub fn from_attrs(name: String, path: String, attrs: &FileAttributes) -> Self {
        let mtime = i64::from(attrs.mtime.unwrap_or(0));
        let modified = DateTime::<Utc>::from_timestamp(mtime, 0).unwrap_or_default();
        Self {
            name,
            path,
            kind: file_type(attrs),
            size: attrs.size,
            modified_at: iso(modified),
            permissions: format_permissions(attrs.permissions.unwrap_or(0) & 0o777),
            owner: attrs.uid,
            group: attrs.gid,
        }
    }

    pub fn is_dir(&self) -> bool {
        self.kind == "directory"
    }
}

fn file_type(attrs: &FileAttributes) -> &'static str {
    match attrs.file_type() {
        FileType::Dir => "directory",
        FileType::Symlink => "symlink",
        _ => "file",
    }
}

/// Open for writing (create + truncate) like ssh2's `createWriteStream`:
/// mode 0666 on open, then an explicit fchmod so the server umask is bypassed.
pub async fn create_file(
    sftp: &SftpSession,
    path: &str,
) -> Result<russh_sftp::client::fs::File, SftpError> {
    let attrs = || FileAttributes {
        permissions: Some(0o666),
        ..FileAttributes::empty()
    };
    let file = sftp
        .open_with_flags_and_attributes(
            path,
            OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
            attrs(),
        )
        .await?;
    file.set_metadata(attrs()).await?;
    Ok(file)
}

pub fn format_permissions(mode: u32) -> String {
    const P: [&str; 8] = ["---", "--x", "-w-", "-wx", "r--", "r-x", "rw-", "rwx"];
    format!(
        "{}{}{}",
        P[((mode >> 6) & 7) as usize],
        P[((mode >> 3) & 7) as usize],
        P[(mode & 7) as usize]
    )
}

/// Approximation of `String.prototype.localeCompare` (ICU root collation):
/// case-insensitive first, lowercase before uppercase on ties.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    let la = a.to_lowercase();
    let lb = b.to_lowercase();
    la.cmp(&lb).then_with(|| {
        for (x, y) in a.chars().zip(b.chars()) {
            if x != y {
                return match (x.is_lowercase(), y.is_lowercase()) {
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    _ => x.cmp(&y),
                };
            }
        }
        a.len().cmp(&b.len())
    })
}

/// Error text as `ssh2` reports it: the server's status message.
pub fn sftp_message(e: &SftpError) -> String {
    match e {
        SftpError::Status(s) if !s.error_message.is_empty() => s.error_message.clone(),
        other => other.to_string(),
    }
}

pub struct SftpSessionEntry {
    pub id: String,
    pub user_id: String,
    pub connection_id: String,
    pub created_at: DateTime<Utc>,
    last_activity: Mutex<DateTime<Utc>>,
    pub sftp: SftpSession,
    handle: SshHandle,
}

impl SftpSessionEntry {
    pub fn touch(&self) {
        *self.last_activity.lock().unwrap() = Utc::now();
    }

    pub async fn list(&self, dir: &str) -> Result<Vec<FileEntry>, SftpError> {
        self.touch();
        let rd = self.sftp.read_dir(dir).await?;
        let mut entries: Vec<FileEntry> = rd
            .filter(|e| {
                let n = e.file_name();
                n != "." && n != ".."
            })
            .map(|e| {
                let name = e.file_name().to_string();
                let path = if dir == "/" {
                    format!("/{name}")
                } else {
                    format!("{dir}/{name}")
                };
                FileEntry::from_attrs(name, path, &e.metadata())
            })
            .collect();
        entries.sort_by(|a, b| match (a.is_dir(), b.is_dir()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => locale_compare(&a.name, &b.name),
        });
        Ok(entries)
    }

    pub async fn stat(&self, path: &str) -> Result<FileEntry, SftpError> {
        self.touch();
        let attrs = self.sftp.metadata(path).await?;
        let name = match path.rsplit('/').next() {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => path.to_string(),
        };
        Ok(FileEntry::from_attrs(name, path.to_string(), &attrs))
    }
}

pub struct SftpSessions {
    sessions: Mutex<HashMap<String, Arc<SftpSessionEntry>>>,
}

impl SftpSessions {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::new(HashMap::new()),
        })
    }

    pub fn get(&self, id: &str) -> Option<Arc<SftpSessionEntry>> {
        self.sessions.lock().unwrap().get(id).cloned()
    }

    pub async fn create(
        self: &Arc<Self>,
        user_id: &str,
        conn: &Connection,
        creds: Credentials,
    ) -> Result<String, String> {
        let session_id = uuid::Uuid::new_v4().to_string();
        let (err_tx, mut err_rx) = mpsc::unbounded_channel::<String>();
        let handle = ssh::connect(conn, &creds, Some(err_tx)).await?;

        let sftp = match open_sftp(&handle).await {
            Ok(s) => s,
            Err(e) => {
                ssh::disconnect(&handle).await;
                return Err(e);
            }
        };
        sftp.set_timeout(REQUEST_TIMEOUT_SECS);

        let now = Utc::now();
        let entry = Arc::new(SftpSessionEntry {
            id: session_id.clone(),
            user_id: user_id.to_string(),
            connection_id: conn.id.clone(),
            created_at: now,
            last_activity: Mutex::new(now),
            sftp,
            handle,
        });
        self.sessions
            .lock()
            .unwrap()
            .insert(session_id.clone(), entry);
        tracing::info!(session_id, host = %conn.host, "SFTP session created");

        // A transport error after "ready" drops the session, like `client.on('error')`.
        let this = Arc::downgrade(self);
        let sid = session_id.clone();
        tokio::spawn(async move {
            if let Some(err) = err_rx.recv().await {
                tracing::error!(session_id = %sid, error = %err, "SFTP client error");
                if let Some(this) = this.upgrade() {
                    this.sessions.lock().unwrap().remove(&sid);
                }
            }
        });
        Ok(session_id)
    }

    pub async fn close(&self, id: &str) {
        let entry = self.sessions.lock().unwrap().remove(id);
        if let Some(e) = entry {
            let _ = e.sftp.close().await;
            ssh::disconnect(&e.handle).await;
            tracing::info!(session_id = id, "SFTP session closed");
        }
    }

    pub async fn close_all(&self) {
        let ids: Vec<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.close(&id).await;
        }
    }
}

async fn open_sftp(handle: &SshHandle) -> Result<SftpSession, String> {
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| e.to_string())?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| e.to_string())?;
    SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| format!("Unable to start subsystem: sftp ({e})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions() {
        assert_eq!(format_permissions(0o755), "rwxr-xr-x");
        assert_eq!(format_permissions(0o640), "rw-r-----");
    }

    #[test]
    fn locale_like_sort() {
        let mut v = vec!["b", "A", "a", "B", "_x", "10", "2"];
        v.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(v, vec!["10", "2", "_x", "a", "A", "b", "B"]);
    }
}
