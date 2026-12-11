use std::sync::Arc;

use axum::{
    body::Body,
    extract::{FromRequest, Multipart, Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

use crate::app::SharedState;
use crate::error::{ApiError, ApiResult, json_response, ok};
use crate::extract::{AuthUser, JsonBody, Query};
use crate::services::sftp::{SftpSessionEntry, sftp_message};
use crate::services::ssh;
use crate::util::basename;
use crate::validate::{Check, Validator};

pub const MAX_EDIT_SIZE: u64 = 1024 * 1024;
pub const MAX_UPLOAD_SIZE: u64 = 100 * 1024 * 1024;

fn session_access(
    state: &SharedState,
    user: &AuthUser,
    id: &str,
) -> Result<Arc<SftpSessionEntry>, ApiError> {
    let s = state
        .sftp
        .get(id)
        .ok_or_else(|| ApiError::not_found("Session not found"))?;
    if s.user_id != user.user_id {
        return Err(ApiError::forbidden());
    }
    Ok(s)
}

fn path_param(body: &Value, key: &str) -> Result<String, ApiError> {
    let mut v = Validator::new(body);
    let p = v.string(key, &[Check::Min(1)]);
    v.finish()?;
    Ok(p.unwrap())
}

pub async fn create(
    State(state): State<SharedState>,
    user: AuthUser,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let mut v = Validator::new(&body);
    let connection_id = v.string("connectionId", &[Check::Uuid]);
    v.finish()?;
    let connection_id = connection_id.unwrap();

    let fail = |e: String| {
        tracing::error!(error = %e, "Create SFTP session error");
        let msg = if e.is_empty() {
            "Failed to create SFTP session".to_string()
        } else {
            e
        };
        ApiError::internal(msg)
    };
    let data = state
        .db
        .get(&format!("connection:{}:{connection_id}", user.user_id))
        .await
        .map_err(|e| fail(e.to_string()))?;
    let Some(data) = data.filter(|d| !d.is_empty()) else {
        return Err(ApiError::not_found("Connection not found"));
    };
    let conn = serde_json::from_str(&data).map_err(|e| fail(e.to_string()))?;
    let creds = ssh::credentials(&state.crypto, &conn).map_err(|e| fail(e.to_string()))?;
    let session_id = state
        .sftp
        .create(&user.user_id, &conn, creds)
        .await
        .map_err(fail)?;
    Ok(json_response(
        StatusCode::CREATED,
        &json!({ "sessionId": session_id }),
    ))
}

pub async fn list(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    query: Query,
) -> ApiResult {
    let s = session_access(&state, &user, &id)?;
    let dir = query
        .get("path")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "/".into());
    match s.list(&dir).await {
        Ok(entries) => Ok(ok(&entries)),
        Err(e) => {
            tracing::error!(error = %e, "List directory error");
            Err(ApiError::internal("Failed to list directory"))
        }
    }
}

/// `Content-Disposition` value as Express would set it. Node rejects header
/// values outside latin1; for such names an RFC 5987 `filename*` is used
/// instead of failing (documented deviation).
fn content_disposition(name: &str) -> HeaderValue {
    let node_ok = name
        .chars()
        .all(|c| c == '\t' || (' '..='~').contains(&c) || ('\u{80}'..='\u{FF}').contains(&c));
    if node_ok {
        let bytes: Vec<u8> = format!("attachment; filename=\"{name}\"")
            .chars()
            .map(|c| c as u8)
            .collect();
        if let Ok(v) = HeaderValue::from_bytes(&bytes) {
            return v;
        }
    }
    let fallback: String = name
        .chars()
        .map(|c| {
            if (' '..='~').contains(&c) && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(b) {
            encoded.push(*b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    HeaderValue::from_str(&format!(
        "attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

pub async fn download(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    query: Query,
) -> ApiResult {
    let s = session_access(&state, &user, &id)?;
    let Some(file_path) = query.get("path").filter(|p| !p.is_empty()) else {
        return Err(ApiError::bad_request("Path is required"));
    };
    let disposition = content_disposition(basename(&file_path));
    s.touch();

    match s.sftp.open(file_path.as_str()).await {
        Ok(file) => {
            let mut res = Response::new(Body::from_stream(ReaderStream::with_capacity(
                file,
                64 * 1024,
            )));
            let h = res.headers_mut();
            h.insert(header::CONTENT_DISPOSITION, disposition);
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            Ok(res)
        }
        Err(e) => {
            tracing::error!(error = %e, "Download file error");
            let mut res = ApiError::internal("Failed to download file").into_response();
            res.headers_mut()
                .insert(header::CONTENT_DISPOSITION, disposition);
            Ok(res)
        }
    }
}

struct UploadedFile {
    file: tokio::fs::File,
    original_name: String,
}

/// Reads the multipart body like `multer.single('file')` with memory limits
/// replaced by a temporary file on disk.
async fn read_multipart(
    req: Request,
    state: &SharedState,
    body: &mut Value,
) -> Result<Option<UploadedFile>, ApiError> {
    let is_multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("multipart/"));
    if !is_multipart {
        return Ok(None);
    }
    let unhandled = |e: String| {
        tracing::error!(error = %e, "Unhandled error");
        ApiError::unhandled()
    };
    let mut multipart = Multipart::from_request(req, state)
        .await
        .map_err(|e| unhandled(e.to_string()))?;

    let mut fields = serde_json::Map::new();
    let mut uploaded: Option<UploadedFile> = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| unhandled(e.to_string()))?
    {
        let name = field.name().unwrap_or_default().to_string();
        match field.file_name().map(str::to_string) {
            Some(original_name) => {
                if name != "file" || uploaded.is_some() {
                    return Err(unhandled("Unexpected field".into()));
                }
                let std_file = tempfile::tempfile().map_err(|e| unhandled(e.to_string()))?;
                let mut file = tokio::fs::File::from_std(std_file);
                let mut size: u64 = 0;
                while let Some(chunk) = field.chunk().await.map_err(|e| unhandled(e.to_string()))? {
                    size += chunk.len() as u64;
                    if size > MAX_UPLOAD_SIZE {
                        return Err(unhandled("File too large".into()));
                    }
                    file.write_all(&chunk)
                        .await
                        .map_err(|e| unhandled(e.to_string()))?;
                }
                file.flush().await.map_err(|e| unhandled(e.to_string()))?;
                uploaded = Some(UploadedFile {
                    file,
                    original_name,
                });
            }
            None => {
                let text = field.text().await.map_err(|e| unhandled(e.to_string()))?;
                fields.insert(name, Value::String(text));
            }
        }
    }
    *body = Value::Object(fields);
    Ok(uploaded)
}

pub async fn upload(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    JsonBody(mut body): JsonBody,
    req: Request,
) -> ApiResult {
    let uploaded = read_multipart(req, &state, &mut body).await?;
    let s = session_access(&state, &user, &id)?;

    let target = body
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    let (Some(mut uploaded), Some(target)) = (uploaded, target) else {
        return Err(ApiError::bad_request("File and path are required"));
    };
    let remote = if target.ends_with('/') {
        format!("{target}{}", uploaded.original_name)
    } else {
        target
    };

    s.touch();
    let result: Result<(), String> = async {
        uploaded
            .file
            .seek(std::io::SeekFrom::Start(0))
            .await
            .map_err(|e| e.to_string())?;
        let mut dst = s
            .sftp
            .create(remote.as_str())
            .await
            .map_err(|e| sftp_message(&e))?;
        tokio::io::copy(&mut uploaded.file, &mut dst)
            .await
            .map_err(|e| e.to_string())?;
        dst.shutdown().await.map_err(|e| e.to_string())
    }
    .await;
    match result {
        Ok(()) => Ok(ok(&json!({ "success": true, "path": remote }))),
        Err(e) => {
            tracing::error!(error = %e, "Upload file error");
            Err(ApiError::internal("Failed to upload file"))
        }
    }
}

pub async fn remove(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let s = session_access(&state, &user, &id)?;
    let path = path_param(&body, "path")?;
    let result = async {
        let info = s.stat(&path).await?;
        s.touch();
        if info.is_dir() {
            s.sftp.remove_dir(path.as_str()).await
        } else {
            s.sftp.remove_file(path.as_str()).await
        }
    }
    .await;
    match result {
        Ok(()) => Ok(ok(&json!({ "success": true }))),
        Err(e) => {
            tracing::error!(error = %e, "Delete file error");
            Err(ApiError::internal("Failed to delete file"))
        }
    }
}

pub async fn mkdir(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let s = session_access(&state, &user, &id)?;
    let path = path_param(&body, "path")?;
    s.touch();
    match s.sftp.create_dir(path.as_str()).await {
        Ok(()) => Ok(ok(&json!({ "success": true }))),
        Err(e) => {
            tracing::error!(error = %e, "Make directory error");
            Err(ApiError::internal("Failed to create directory"))
        }
    }
}

pub async fn rename(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let s = session_access(&state, &user, &id)?;
    let mut v = Validator::new(&body);
    let old_path = v.string("oldPath", &[Check::Min(1)]);
    let new_path = v.string("newPath", &[Check::Min(1)]);
    v.finish()?;
    s.touch();
    match s.sftp.rename(old_path.unwrap(), new_path.unwrap()).await {
        Ok(()) => Ok(ok(&json!({ "success": true }))),
        Err(e) => {
            tracing::error!(error = %e, "Rename file error");
            Err(ApiError::internal("Failed to rename"))
        }
    }
}

pub async fn stat(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    query: Query,
) -> ApiResult {
    let s = session_access(&state, &user, &id)?;
    let Some(path) = query.get("path").filter(|p| !p.is_empty()) else {
        return Err(ApiError::bad_request("Path is required"));
    };
    match s.stat(&path).await {
        Ok(info) => Ok(ok(&info)),
        Err(e) => {
            tracing::error!(error = %e, "Stat file error");
            Err(ApiError::internal("Failed to get file info"))
        }
    }
}

pub async fn read_content(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    query: Query,
) -> ApiResult {
    let s = session_access(&state, &user, &id)?;
    let Some(path) = query.get("path").filter(|p| !p.is_empty()) else {
        return Err(ApiError::bad_request("Path is required"));
    };
    let fail = |msg: String| {
        tracing::error!(error = %msg, "Read file content error");
        ApiError::internal(msg)
    };

    let info = s.stat(&path).await.map_err(|e| fail(sftp_message(&e)))?;
    if info.is_dir() {
        return Err(ApiError::bad_request("Cannot edit a directory"));
    }
    if let Some(size) = info.size.filter(|s| *s > MAX_EDIT_SIZE) {
        return Err(ApiError::with_body(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({ "error": "File too large for editing", "size": size, "limit": MAX_EDIT_SIZE }),
        ));
    }

    s.touch();
    let mut buf = Vec::new();
    let mut file = s
        .sftp
        .open(path.as_str())
        .await
        .map_err(|e| fail(sftp_message(&e)))?;
    file.read_to_end(&mut buf)
        .await
        .map_err(|e| fail(e.to_string()))?;
    if buf.contains(&0) {
        tracing::error!("Read file content error: binary file");
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Binary file cannot be edited",
        ));
    }
    let content = String::from_utf8_lossy(&buf).into_owned();
    Ok(ok(
        &json!({ "content": content, "path": path, "size": info.size }),
    ))
}

pub async fn write_content(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let s = session_access(&state, &user, &id)?;
    let mut v = Validator::new(&body);
    let path = v.string("path", &[Check::Min(1)]);
    let content = v.string("content", &[Check::Max(1_048_576)]);
    v.finish()?;
    let (path, content) = (path.unwrap(), content.unwrap());

    s.touch();
    let result: Result<(), String> = async {
        let mut f = s
            .sftp
            .create(path.as_str())
            .await
            .map_err(|e| sftp_message(&e))?;
        f.write_all(content.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        f.shutdown().await.map_err(|e| e.to_string())
    }
    .await;
    match result {
        Ok(()) => Ok(ok(
            &json!({ "success": true, "path": path, "size": content.len() }),
        )),
        Err(e) => {
            tracing::error!(error = %e, "Write file content error");
            Err(ApiError::internal(e))
        }
    }
}

pub async fn close(
    State(state): State<SharedState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> ApiResult {
    session_access(&state, &user, &id)?;
    state.sftp.close(&id).await;
    Ok(ok(&json!({ "success": true })))
}
