//! LevelDB access. `rusty_leveldb::DB` is not `Send`, so it lives on a
//! dedicated OS thread and is driven through a command channel.

use std::path::Path;
use std::thread;

use anyhow::{Context, anyhow};
use rusty_leveldb::{DB, LdbIterator, Options};
use tokio::sync::{mpsc, oneshot};

type Reply<T> = oneshot::Sender<anyhow::Result<T>>;

enum Cmd {
    Get(String, Reply<Option<String>>),
    Put(String, String, Reply<()>),
    Del(String, Reply<()>),
    Scan(String, Reply<Vec<(String, String)>>),
    Close(Reply<()>),
}

#[derive(Clone)]
pub struct Db {
    tx: mpsc::UnboundedSender<Cmd>,
}

/// Upper bound used by the TS backend: `prefix + '\xFF'` (U+00FF, UTF-8 `C3 BF`).
fn scan_upper(prefix: &str) -> Vec<u8> {
    let mut v = prefix.as_bytes().to_vec();
    v.extend_from_slice("\u{FF}".as_bytes());
    v
}

fn scan(db: &mut DB, prefix: &str) -> anyhow::Result<Vec<(String, String)>> {
    let upper = scan_upper(prefix);
    let mut it = db.new_iter().map_err(|e| anyhow!("{e}"))?;
    it.seek(prefix.as_bytes());
    let mut out = Vec::new();
    while it.valid() {
        let Some((k, v)) = it.current() else { break };
        if k.as_ref() > upper.as_slice() {
            break;
        }
        out.push((
            String::from_utf8_lossy(&k).into_owned(),
            String::from_utf8_lossy(&v).into_owned(),
        ));
        if !it.advance() {
            break;
        }
    }
    Ok(out)
}

impl Db {
    pub fn open(path: &str) -> anyhow::Result<Self> {
        std::fs::create_dir_all(Path::new(path))
            .with_context(|| format!("creating database directory {path}"))?;
        let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<anyhow::Result<()>>();
        let path = path.to_string();

        thread::Builder::new()
            .name("leveldb".into())
            .spawn(move || {
                let opts = Options {
                    create_if_missing: true,
                    ..Options::default()
                };
                let mut db = match DB::open(&path, opts) {
                    Ok(db) => {
                        let _ = ready_tx.send(Ok(()));
                        db
                    }
                    Err(e) => {
                        let _ =
                            ready_tx.send(Err(anyhow!("failed to open LevelDB at {path}: {e}")));
                        return;
                    }
                };
                while let Some(cmd) = rx.blocking_recv() {
                    match cmd {
                        Cmd::Get(k, r) => {
                            let v = db
                                .get(k.as_bytes())
                                .map(|b| String::from_utf8_lossy(&b).into_owned());
                            let _ = r.send(Ok(v));
                        }
                        Cmd::Put(k, v, r) => {
                            let res = db
                                .put(k.as_bytes(), v.as_bytes())
                                .map_err(|e| anyhow!("{e}"));
                            let _ = r.send(res);
                        }
                        Cmd::Del(k, r) => {
                            let res = db.delete(k.as_bytes()).map_err(|e| anyhow!("{e}"));
                            let _ = r.send(res);
                        }
                        Cmd::Scan(p, r) => {
                            let _ = r.send(scan(&mut db, &p));
                        }
                        Cmd::Close(r) => {
                            let res = db.close().map_err(|e| anyhow!("{e}"));
                            let _ = r.send(res);
                            return;
                        }
                    }
                }
                let _ = db.close();
            })?;

        ready_rx
            .recv()
            .map_err(|_| anyhow!("database thread exited unexpectedly"))??;
        Ok(Self { tx })
    }

    async fn call<T>(&self, make: impl FnOnce(Reply<T>) -> Cmd) -> anyhow::Result<T> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(make(tx))
            .map_err(|_| anyhow!("database is closed"))?;
        rx.await.map_err(|_| anyhow!("database is closed"))?
    }

    pub async fn get(&self, key: &str) -> anyhow::Result<Option<String>> {
        let key = key.to_string();
        self.call(|r| Cmd::Get(key, r)).await
    }

    pub async fn put(&self, key: &str, value: &str) -> anyhow::Result<()> {
        let (k, v) = (key.to_string(), value.to_string());
        self.call(|r| Cmd::Put(k, v, r)).await
    }

    pub async fn del(&self, key: &str) -> anyhow::Result<()> {
        let key = key.to_string();
        self.call(|r| Cmd::Del(key, r)).await
    }

    /// All entries with `prefix <= key <= prefix + '\xFF'`.
    pub async fn get_many(&self, prefix: &str) -> anyhow::Result<Vec<(String, String)>> {
        let p = prefix.to_string();
        self.call(|r| Cmd::Scan(p, r)).await
    }

    pub async fn close(&self) -> anyhow::Result<()> {
        self.call(Cmd::Close).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn crud_and_prefix_scan() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = Db::open(path.to_str().unwrap()).unwrap();
        db.put("connection:u1:a", "1").await.unwrap();
        db.put("connection:u1:b", "2").await.unwrap();
        db.put("connection:u10:c", "3").await.unwrap();
        db.put("connection:u2:d", "4").await.unwrap();
        assert_eq!(
            db.get("connection:u1:a").await.unwrap().as_deref(),
            Some("1")
        );
        assert_eq!(db.get("nope").await.unwrap(), None);

        let rows = db.get_many("connection:u1:").await.unwrap();
        let keys: Vec<_> = rows.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["connection:u1:a", "connection:u1:b"]);

        db.del("connection:u1:a").await.unwrap();
        assert_eq!(db.get("connection:u1:a").await.unwrap(), None);
        db.close().await.unwrap();

        let db = Db::open(path.to_str().unwrap()).unwrap();
        assert_eq!(
            db.get("connection:u1:b").await.unwrap().as_deref(),
            Some("2")
        );
        db.close().await.unwrap();
    }
}
