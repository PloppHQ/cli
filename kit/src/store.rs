use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Mutex;
use tokio::sync::broadcast;

/// Who made a change (`plopp.on('change')`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Tab,
    Widget,
    Action,
    Cli,
    Host,
}

/// One write of one client. `value: None` removes the key. `seq` rises by one per write of that client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Op {
    pub seq: u64,
    pub key: String,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeyValue {
    pub key: String,
    pub value: Option<String>,
}

/// Sent to subscribers after a batch changed the store; `rev` rises by one per change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    pub rev: u64,
    pub client: String,
    /// The last `seq` of `client` this change applied.
    pub seq: u64,
    pub source: Source,
    pub ops: Vec<KeyValue>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

struct Inner {
    conn: Connection,
    rev: u64,
    /// Last applied `seq` per client id: one entry per client (one per page load), kept in memory for
    /// the store's lifetime. Seq 0 means nothing applied, so client seq numbers start at 1.
    last_seq: HashMap<String, u64>,
}

impl Inner {
    fn data(&self) -> Result<BTreeMap<String, String>, StoreError> {
        let mut stmt = self.conn.prepare("SELECT key, value FROM kv")?;
        let data = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(data)
    }
}

/// One app's `localStorage` (`.data/<app-id>/kv.sqlite`), shared by all its frames.
pub struct Store {
    inner: Mutex<Inner>,
    tx: broadcast::Sender<Change>,
}

impl Store {
    fn init(conn: Connection) -> Result<Self, StoreError> {
        conn.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL)")?;
        let (tx, _) = broadcast::channel(256);
        Ok(Self { inner: Mutex::new(Inner { conn, rev: 0, last_seq: HashMap::new() }), tx })
    }
    /// Opens (or creates) the store file and its folder.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?)
    }
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }
    pub fn rev(&self) -> u64 {
        self.inner.lock().unwrap().rev
    }
    /// All keys and values, with the revision they belong to.
    pub fn snapshot(&self) -> Result<(u64, BTreeMap<String, String>), StoreError> {
        let inner = self.inner.lock().unwrap();
        Ok((inner.rev, inner.data()?))
    }
    /// Like `snapshot`, plus the last `seq` of `client` the data contains (0 when none).
    pub fn snapshot_for(&self, client: &str) -> Result<(u64, u64, BTreeMap<String, String>), StoreError> {
        let inner = self.inner.lock().unwrap();
        Ok((inner.rev, inner.last_seq.get(client).copied().unwrap_or(0), inner.data()?))
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.tx.subscribe()
    }
    /// True while a receiver from `subscribe` exists (a tab, a preview run or an event stream watches).
    pub fn watched(&self) -> bool {
        self.tx.receiver_count() > 0
    }
    /// Applies the client's writes whose `seq` is above the last one applied for that client, in `seq`
    /// order, in one transaction. Repeated and stale writes are skipped, so a client may resend a batch.
    /// Returns the change sent to subscribers, or `None` when nothing new was applied.
    pub fn apply(&self, client: &str, source: Source, ops: &[Op]) -> Result<Option<Change>, StoreError> {
        let mut guard = self.inner.lock().unwrap();
        let Inner { conn, rev, last_seq } = &mut *guard;
        let mut last = last_seq.get(client).copied().unwrap_or(0);
        let mut sorted: Vec<&Op> = ops.iter().collect();
        sorted.sort_by_key(|o| o.seq);
        let mut fresh = Vec::new();
        for op in sorted {
            if op.seq <= last {
                continue;
            }
            last = op.seq;
            fresh.push(op);
        }
        if fresh.is_empty() {
            return Ok(None);
        }
        let t = conn.transaction()?;
        for op in &fresh {
            match &op.value {
                Some(v) => t.execute("INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![op.key, v])?,
                None => t.execute("DELETE FROM kv WHERE key = ?1", params![op.key])?,
            };
        }
        t.commit()?;
        last_seq.insert(client.to_string(), last);
        *rev += 1;
        let change = Change {
            rev: *rev,
            client: client.to_string(),
            seq: last,
            source,
            ops: fresh.iter().map(|o| KeyValue { key: o.key.clone(), value: o.value.clone() }).collect(),
        };
        let _ = self.tx.send(change.clone());
        Ok(Some(change))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(seq: u64, key: &str, value: Option<&str>) -> Op {
        Op { seq, key: key.into(), value: value.map(Into::into) }
    }

    fn get(s: &Store, key: &str) -> Option<String> {
        s.snapshot().unwrap().1.get(key).cloned()
    }

    #[test]
    fn writes_persist_across_reopen() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".data/com.x.todo/kv.sqlite");
        let s = Store::open(&p).unwrap();
        s.apply("c1", Source::Tab, &[op(1, "a", Some("1")), op(2, "b", Some("2")), op(3, "b", None)]).unwrap();
        drop(s);
        let (_, data) = Store::open(&p).unwrap().snapshot().unwrap();
        assert_eq!(data, BTreeMap::from([("a".to_string(), "1".to_string())]));
    }

    #[test]
    fn ops_apply_in_seq_order_and_resends_are_skipped() {
        let s = Store::open_in_memory().unwrap();
        let c = s.apply("c1", Source::Tab, &[op(2, "k", Some("second")), op(1, "k", Some("first"))]).unwrap().unwrap();
        assert_eq!(c.ops.iter().map(|o| o.value.as_deref().unwrap()).collect::<Vec<_>>(), ["first", "second"]);
        assert_eq!(c.seq, 2);
        assert_eq!(get(&s, "k").as_deref(), Some("second"));
        // An overlapping resend: only seq 3 is new.
        let c = s.apply("c1", Source::Tab, &[op(1, "k", Some("first")), op(2, "k", Some("second")), op(3, "k", Some("third"))]).unwrap().unwrap();
        assert_eq!(c.ops.len(), 1);
        assert_eq!(c.seq, 3);
        assert_eq!(get(&s, "k").as_deref(), Some("third"));
        // A late, older request changes nothing.
        assert_eq!(s.apply("c1", Source::Tab, &[op(2, "k", Some("second"))]).unwrap(), None);
        assert_eq!(get(&s, "k").as_deref(), Some("third"));
    }

    #[test]
    fn clients_have_their_own_sequence() {
        let s = Store::open_in_memory().unwrap();
        s.apply("a", Source::Tab, &[op(5, "k", Some("from a"))]).unwrap();
        s.apply("b", Source::Cli, &[op(1, "k", Some("from b"))]).unwrap();
        assert_eq!(get(&s, "k").as_deref(), Some("from b"), "last write per key wins");
    }

    #[test]
    fn changes_are_broadcast_in_rev_order() {
        let s = Store::open_in_memory().unwrap();
        let mut rx = s.subscribe();
        s.apply("a", Source::Tab, &[op(1, "x", Some("1"))]).unwrap();
        s.apply("a", Source::Tab, &[op(1, "x", Some("1"))]).unwrap(); // resend: no change
        s.apply("b", Source::Widget, &[op(1, "y", None)]).unwrap();
        let first = rx.try_recv().unwrap();
        let second = rx.try_recv().unwrap();
        assert!(rx.try_recv().is_err());
        assert_eq!((first.rev, first.client.as_str(), first.source), (1, "a", Source::Tab));
        assert_eq!((second.rev, second.source, second.ops[0].clone()), (2, Source::Widget, KeyValue { key: "y".into(), value: None }));
        assert_eq!((s.rev(), s.snapshot().unwrap().0), (2, 2));
    }

    #[test]
    fn snapshot_for_tells_the_last_seq_of_a_client() {
        let s = Store::open_in_memory().unwrap();
        s.apply("c1", Source::Tab, &[op(1, "a", Some("1")), op(2, "b", Some("2")), op(3, "a", Some("3"))]).unwrap();
        let (rev, data) = s.snapshot().unwrap();
        assert_eq!(s.snapshot_for("c1").unwrap(), (rev, 3, data.clone()));
        assert_eq!(s.snapshot_for("other").unwrap(), (rev, 0, data));
    }
}
