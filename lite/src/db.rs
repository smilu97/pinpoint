use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OpenFlags, Transaction};
use serde::Deserialize;
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

#[derive(Clone)]
pub struct Db {
    pub commands: Arc<crate::native::CommandHub>,
    pub collector: Arc<crate::collector::Collector>,
    path: Arc<PathBuf>,
    writer: Arc<Mutex<Connection>>,
    pending: Arc<Semaphore>,
    readers: Arc<Semaphore>,
}

#[derive(Default)]
pub struct Span {
    pub trace_id: String,
    pub span_id: String,
    pub parent_id: Option<String>,
    pub service: String,
    pub application: String,
    pub name: String,
    pub start_ns: i64,
    pub duration_ns: i64,
    pub error: bool,
    pub session: Option<String>,
    pub payload: Value,
}

pub struct Metric {
    pub service: String,
    pub name: String,
    pub time_ns: i64,
    pub value: Option<f64>,
    pub payload: Value,
}

pub struct Log {
    pub service: String,
    pub time_ns: i64,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
    pub severity: i32,
    pub body: String,
    pub payload: Value,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub service: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub error: Option<bool>,
    pub name: Option<String>,
    pub trace_id: Option<String>,
    pub severity: Option<i32>,
    pub q: Option<String>,
}

impl Db {
    pub fn open(path: PathBuf) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(&path)?;
        let application_id = conn.query_row("PRAGMA application_id", [], |r| r.get::<_, i32>(0))?;
        ensure!(
            application_id == 0x50504C54
                || (application_id == 0
                    && !conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| r
                        .get::<_, bool>(0))?),
            "PINPOINT_DB must be an empty file or a Pinpoint Lite database"
        );
        ensure!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))? <= 1,
            "newer database schema"
        );
        conn.execute_batch(include_str!("schema.sql"))?;
        Ok(Self {
            path: Arc::new(path),
            commands: Default::default(),
            collector: Default::default(),
            writer: Arc::new(Mutex::new(conn)),
            pending: Arc::new(Semaphore::new(8)),
            readers: Arc::new(Semaphore::new(3)),
        })
    }

    pub async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self.pending.clone().try_acquire_owned()?;
        let writer = self.writer.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut conn = writer
                .lock()
                .map_err(|_| anyhow::anyhow!("writer failed"))?;
            let tx = conn.transaction()?;
            let result = f(&tx)?;
            tx.commit()?;
            Ok(result)
        })
        .await?
    }

    pub async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit =
            tokio::time::timeout(Duration::from_secs(2), self.readers.clone().acquire_owned())
                .await??;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut conn = Connection::open_with_flags(&*path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let tx = conn.transaction()?;
            f(&tx)
        })
        .await?
    }

    pub async fn disconnect_agents(&self, graceful: bool) -> Result<usize> {
        self.write(move|tx|Ok(tx.execute(
            "INSERT INTO agent_events(session,time_ns,code,stream)
             SELECT session,max(time_ns,?1),?2,stream FROM agent_events a
             WHERE code=10100 AND stream<>0 AND rowid=(
                SELECT rowid FROM agent_events WHERE session=a.session ORDER BY time_ns DESC,rowid DESC LIMIT 1
             )",rusqlite::params![now_ns(),if graceful{10300}else{10301}])?)).await
    }

    pub async fn expire(&self, days: u32) -> Result<()> {
        self.write(|c|{
            c.execute("INSERT OR IGNORE INTO agent_counts SELECT (unixepoch()/86400-1)*86400000,count(DISTINCT json_extract(session,'$[2]')) FROM agent_events WHERE time_ns/1000000000 BETWEEN (unixepoch()/86400-1)*86400 AND unixepoch()/86400*86400-1 AND code=10100 HAVING count(*)>0",[])?;
            Ok(())
        }).await?;
        let cutoff = now_ns().saturating_sub(i64::from(days) * 86_400_000_000_000);
        for (table, column) in [
            ("spans", "start_ns"),
            ("chunks", "start_ns"),
            ("agent_events", "time_ns"),
            ("metrics", "time_ns"),
            ("logs", "time_ns"),
        ] {
            // SQLite builds can omit DELETE LIMIT. Use the unique key in a subquery.
            let key = if table == "spans" {
                "trace_id,span_id"
            } else {
                "rowid"
            };
            // Keep the connection that is still open across the retention boundary.
            let closed = if table == "agent_events" {
                "AND (code<>10100 OR stream=0 OR rowid<>(SELECT rowid FROM agent_events e WHERE e.session=agent_events.session ORDER BY time_ns DESC,rowid DESC LIMIT 1))"
            } else {
                ""
            };
            let sql = format!(
                "DELETE FROM {table} WHERE ({key}) IN (
                    SELECT {key} FROM {table} WHERE {column} < ?1 {closed} LIMIT 500
                )"
            );
            loop {
                let query = sql.clone();
                if self
                    .write(move |tx| Ok(tx.execute(&query, [cutoff])?))
                    .await?
                    < 500
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        Ok(())
    }
}
pub fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as i64
}

pub trait TraceStore {
    fn append_span(&self, span: Span) -> Result<()>;
    fn append_chunk(&self, trace: &str, span: &str, time: i64, payload: String) -> Result<()>;
}
pub trait MetricStore {
    fn append_metric(&self, metric: Metric) -> Result<()>;
}
pub trait LogStore {
    fn append_log(&self, log: Log) -> Result<()>;
}
pub trait MetadataStore {
    fn register(
        &self,
        service: &str,
        session: &str,
        kind: &str,
        id: &str,
        payload: String,
    ) -> Result<()>;
}

impl MetadataStore for Transaction<'_> {
    fn register(
        &self,
        service: &str,
        session: &str,
        kind: &str,
        id: &str,
        payload: String,
    ) -> Result<()> {
        self.execute("INSERT OR IGNORE INTO services VALUES (?)", [service])?;
        self.execute(
            "INSERT OR REPLACE INTO metadata(session,kind,id,payload) VALUES (?,?,?,?)",
            params![session, kind, id, payload],
        )?;
        Ok(())
    }
}
impl TraceStore for Transaction<'_> {
    fn append_chunk(&self, trace: &str, span: &str, time: i64, payload: String) -> Result<()> {
        self.execute(
            "INSERT OR IGNORE INTO chunks VALUES (?,?,?,?)",
            params![trace, span, time, payload],
        )?;
        Ok(())
    }
    fn append_span(&self, s: Span) -> Result<()> {
        self.prepare_cached(
            "INSERT INTO spans VALUES (?,?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(trace_id,span_id) DO NOTHING",
        )?
        .execute(params![
            s.trace_id,
            s.span_id,
            s.parent_id,
            s.service,
            s.application,
            s.name,
            s.start_ns,
            s.duration_ns,
            s.error,
            s.session,
            s.payload.to_string()
        ])?;
        Ok(())
    }
}
impl MetricStore for Transaction<'_> {
    fn append_metric(&self, m: Metric) -> Result<()> {
        self.prepare_cached("INSERT INTO metrics VALUES (?,?,?,?,?)")?
            .execute(params![
                m.service,
                m.name,
                m.time_ns,
                m.value,
                m.payload.to_string()
            ])?;
        Ok(())
    }
}
impl LogStore for Transaction<'_> {
    fn append_log(&self, l: Log) -> Result<()> {
        self.prepare_cached("INSERT INTO logs VALUES (?,?,?,?,?,?,?)")?
            .execute(params![
                l.service,
                l.time_ns,
                l.trace_id,
                l.span_id,
                l.severity,
                l.body,
                l.payload.to_string()
            ])?;
        Ok(())
    }
}
