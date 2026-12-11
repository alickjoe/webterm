//! Interactive SSH shell sessions fanned out to any number of SSE clients.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use russh::client::Msg;
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::models::Connection;
use crate::services::ssh::{self, Credentials, SshHandle};
use crate::util::iso;

pub const TERM: &str = "xterm-256color";

/// Event delivered to SSE clients. `Close` and `Error` end the stream.
#[derive(Debug, Clone)]
pub enum SseEvent {
    Output(String),
    Close(&'static str),
    Error(String),
}

impl SseEvent {
    pub fn render(&self) -> String {
        let (name, data) = match self {
            SseEvent::Output(b64) => ("output", json!({ "output": b64 })),
            SseEvent::Close(reason) => ("close", json!({ "reason": reason })),
            SseEvent::Error(msg) => ("error", json!({ "code": "SSH_ERROR", "message": msg })),
        };
        format!("event: {name}\ndata: {data}\n\n")
    }

    pub fn is_terminal(&self) -> bool {
        !matches!(self, SseEvent::Output(_))
    }
}

pub struct TerminalSession {
    pub id: String,
    pub user_id: String,
    pub connection_id: String,
    pub created_at: DateTime<Utc>,
    last_activity: Mutex<DateTime<Utc>>,
    size: Mutex<(u32, u32)>,
    writer: ChannelWriteHalf<Msg>,
    handle: SshHandle,
    clients: Mutex<HashMap<u64, mpsc::UnboundedSender<SseEvent>>>,
}

impl TerminalSession {
    pub fn touch(&self) {
        *self.last_activity.lock().unwrap() = Utc::now();
    }

    pub fn last_activity(&self) -> DateTime<Utc> {
        *self.last_activity.lock().unwrap()
    }

    fn broadcast(&self, ev: SseEvent) {
        let mut clients = self.clients.lock().unwrap();
        clients.retain(|_, tx| tx.send(ev.clone()).is_ok());
        if ev.is_terminal() {
            clients.clear();
        }
    }

    pub fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "connectionId": self.connection_id,
            "createdAt": iso(self.created_at),
            "lastActivityAt": iso(self.last_activity()),
        })
    }
}

pub struct Terminals {
    sessions: Mutex<HashMap<String, Arc<TerminalSession>>>,
    next_client: AtomicU64,
    max_per_user: usize,
    timeout: Duration,
}

impl Terminals {
    pub fn new(max_per_user: usize, timeout_minutes: u64) -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::new(HashMap::new()),
            next_client: AtomicU64::new(1),
            max_per_user,
            timeout: Duration::from_secs(timeout_minutes * 60),
        })
    }

    pub fn get(&self, id: &str) -> Option<Arc<TerminalSession>> {
        self.sessions.lock().unwrap().get(id).cloned()
    }

    fn take(&self, id: &str) -> Option<Arc<TerminalSession>> {
        self.sessions.lock().unwrap().remove(id)
    }

    pub fn user_session_count(&self, user_id: &str) -> usize {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.user_id == user_id)
            .count()
    }

    /// Ensures the per-user limit is not exceeded.
    pub fn check_limit(&self, user_id: &str) -> Result<(), String> {
        if self.user_session_count(user_id) >= self.max_per_user {
            return Err(format!("Maximum sessions ({}) reached", self.max_per_user));
        }
        Ok(())
    }

    pub async fn create(
        self: &Arc<Self>,
        user_id: &str,
        conn: &Connection,
        creds: Credentials,
    ) -> Result<String, String> {
        let session_id = uuid::Uuid::new_v4().to_string();
        let (err_tx, err_rx) = mpsc::unbounded_channel();
        let handle = ssh::connect(conn, &creds, Some(err_tx)).await?;

        let (reader, writer) = match open_shell(&handle).await {
            Ok(v) => v,
            Err(e) => {
                ssh::disconnect(&handle).await;
                return Err(e);
            }
        };

        let now = Utc::now();
        let session = Arc::new(TerminalSession {
            id: session_id.clone(),
            user_id: user_id.to_string(),
            connection_id: conn.id.clone(),
            created_at: now,
            last_activity: Mutex::new(now),
            size: Mutex::new((80, 24)),
            writer,
            handle,
            clients: Mutex::new(HashMap::new()),
        });
        self.sessions
            .lock()
            .unwrap()
            .insert(session_id.clone(), session.clone());
        tracing::info!(session_id, host = %conn.host, "SSH session created");

        tokio::spawn(self.clone().pump(session, reader, err_rx));
        Ok(session_id)
    }

    /// Relays SSH output to SSE clients until the channel or connection ends.
    async fn pump(
        self: Arc<Self>,
        session: Arc<TerminalSession>,
        mut reader: ChannelReadHalf,
        mut errors: mpsc::UnboundedReceiver<String>,
    ) {
        let id = session.id.clone();
        loop {
            tokio::select! {
                msg = reader.wait() => match msg {
                    Some(ChannelMsg::Data { data }) => {
                        session.touch();
                        session.broadcast(SseEvent::Output(STANDARD.encode(&data)));
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        session.broadcast(SseEvent::Output(STANDARD.encode(&data)));
                    }
                    Some(ChannelMsg::Close) | None => break,
                    Some(_) => {}
                },
                Some(err) = errors.recv() => {
                    tracing::error!(session_id = %id, error = %err, "SSH client error");
                    if let Some(s) = self.take(&id) {
                        s.broadcast(SseEvent::Error(err));
                    }
                    return;
                }
            }
        }

        // Give the connection task a moment to report a transport error.
        let err = tokio::time::timeout(Duration::from_millis(100), errors.recv())
            .await
            .ok()
            .flatten();
        let Some(s) = self.take(&id) else { return };
        match err {
            Some(e) => {
                tracing::error!(session_id = %id, error = %e, "SSH client error");
                s.broadcast(SseEvent::Error(e));
            }
            None if s.handle.is_closed() => {
                tracing::info!(session_id = %id, "SSH client connection closed");
                s.broadcast(SseEvent::Close("ssh_disconnected"));
            }
            None => {
                tracing::info!(session_id = %id, "SSH stream closed");
                s.broadcast(SseEvent::Close("stream_closed"));
                ssh::disconnect(&s.handle).await;
            }
        }
    }

    /// Registers an SSE client; returns its id and event receiver.
    pub fn add_client(
        &self,
        session: &TerminalSession,
    ) -> (u64, mpsc::UnboundedReceiver<SseEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let cid = self.next_client.fetch_add(1, Ordering::Relaxed);
        session.clients.lock().unwrap().insert(cid, tx);
        session.touch();
        (cid, rx)
    }

    pub fn remove_client(&self, session_id: &str, client_id: u64) {
        if let Some(s) = self.get(session_id) {
            s.clients.lock().unwrap().remove(&client_id);
            tracing::debug!(session_id, "SSE client disconnected");
        }
    }

    pub async fn send_input(&self, session: &TerminalSession, data: Vec<u8>) -> Result<(), String> {
        session.touch();
        session
            .writer
            .data(&data[..])
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn resize(
        &self,
        session: &TerminalSession,
        cols: u32,
        rows: u32,
    ) -> Result<(), String> {
        *session.size.lock().unwrap() = (cols, rows);
        session
            .writer
            .window_change(cols, rows, 0, 0)
            .await
            .map_err(|e| e.to_string())?;
        tracing::debug!(session_id = %session.id, cols, rows, "Terminal resized");
        Ok(())
    }

    pub async fn close(&self, id: &str) {
        let Some(s) = self.take(id) else { return };
        s.broadcast(SseEvent::Close("session_closed"));
        let _ = s.writer.close().await;
        ssh::disconnect(&s.handle).await;
        tracing::info!(session_id = id, "Session closed");
    }

    pub fn list_for_user(&self, user_id: &str) -> Vec<Value> {
        let mut v: Vec<_> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.user_id == user_id)
            .cloned()
            .collect();
        v.sort_by_key(|s| s.created_at);
        v.iter().map(|s| s.summary()).collect()
    }

    /// Closes sessions idle for longer than the configured timeout.
    pub async fn sweep(&self) {
        let now = Utc::now();
        let expired: Vec<String> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| {
                (now - s.last_activity())
                    .to_std()
                    .is_ok_and(|idle| idle > self.timeout)
            })
            .map(|s| s.id.clone())
            .collect();
        for id in expired {
            tracing::info!(session_id = %id, "Session timed out, closing");
            self.close(&id).await;
        }
    }

    pub async fn close_all(&self) {
        let ids: Vec<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.close(&id).await;
        }
    }
}

async fn open_shell(
    handle: &SshHandle,
) -> Result<(ChannelReadHalf, ChannelWriteHalf<Msg>), String> {
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| e.to_string())?;
    let (mut reader, writer) = channel.split();
    writer
        .request_pty(true, TERM, 80, 24, 0, 0, &[])
        .await
        .map_err(|e| e.to_string())?;
    wait_reply(&mut reader, "Unable to request a pseudo-terminal").await?;
    writer
        .request_shell(true)
        .await
        .map_err(|e| e.to_string())?;
    wait_reply(&mut reader, "Unable to open shell").await?;
    Ok((reader, writer))
}

async fn wait_reply(reader: &mut ChannelReadHalf, failure: &str) -> Result<(), String> {
    loop {
        match reader.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => return Err(failure.to_string()),
            Some(ChannelMsg::Close) | Some(ChannelMsg::Eof) | None => {
                return Err(failure.to_string());
            }
            Some(_) => {}
        }
    }
}
