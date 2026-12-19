use crate::{
    db::{self, Db, Log, LogStore, MetadataStore, Metric, MetricStore, TraceStore},
    otlp::failure,
};
use anyhow::{ensure, Result};

use serde_json::{json, Value};
use tonic::{Request, Response, Status, Streaming};

#[allow(clippy::all)]
pub mod v1 {
    tonic::include_proto!("v1");
}
use v1::*;

#[derive(Clone)]
struct Agent {
    service: String,
    application: String,
    id: String,
    session: String,
}
impl Agent {
    fn from<T>(req: &Request<T>) -> Result<Self, Status> {
        let header = |k: &'static str| {
            req.metadata()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
        };
        let id = header("agentid")
            .ok_or_else(|| Status::invalid_argument("agentid required"))?
            .to_owned();
        let application = header("applicationname").unwrap_or(&id).to_owned();
        let service = header("servicename").unwrap_or("DEFAULT").to_owned();
        let session = json!([service, application, id, header("starttime")]).to_string();
        Ok(Self {
            service,
            application,
            id,
            session,
        })
    }
    fn trace_id(&self, tx: Option<PTransactionId>) -> Result<String> {
        let t = tx.ok_or_else(|| anyhow::anyhow!("missing transaction ID"))?;
        let id = if t.agent_id.is_empty() {
            &self.id
        } else {
            &t.agent_id
        };
        Ok(format!("{id}^{}^{}", t.agent_start_time, t.sequence))
    }
    fn span(&self, tx: &impl TraceStore, msg: PSpanMessage) -> Result<()> {
        use p_span_message::Field;
        match msg.field.ok_or_else(|| anyhow::anyhow!("empty span"))? {
            Field::Span(s) => {
                ensure!(s.elapsed >= 0, "negative duration");
                tx.append_native(
                    db::Span {
                        trace_id: self.trace_id(s.transaction_id.clone())?,
                        span_id: s.span_id.to_string(),
                        parent_id: (s.parent_span_id != -1).then(|| s.parent_span_id.to_string()),
                        service: self.service.clone(),
                        application: self.application.clone(),
                        name: s
                            .accept_event
                            .as_ref()
                            .map(|a| a.rpc.clone())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("API {}", s.api_id)),
                        start_ns: millis(s.start_time)?,
                        duration_ns: i64::from(s.elapsed) * 1_000_000,
                        error: s.err != 0 || s.exception_info.is_some(),
                        session: Some(self.session.clone()),
                        payload: Value::Null,
                    },
                    &s,
                )?;
            }
            Field::SpanChunk(c) => {
                let trace = self.trace_id(c.transaction_id.clone())?;
                tx.append_chunk(
                    &trace,
                    &c.span_id.to_string(),
                    millis(c.key_time)?,
                    serde_json::to_string(&c)?,
                )?;
            }
        }
        Ok(())
    }
    fn stat(&self, tx: &impl MetricStore, msg: PStatMessage) -> Result<()> {
        use p_stat_message::Field;
        let save =
            |name: &str, time: i64, payload: Value| {
                tx.append_metric(Metric{
            service:self.service.clone(),name:name.into(),time_ns:millis(time)?,value:None,
            payload:json!({"application":self.application,"agent":self.id,"point":payload})
        })
            };
        match msg.field.ok_or_else(|| anyhow::anyhow!("empty stat"))? {
            Field::AgentStat(s) => save("agent.stat", s.timestamp, json!(s))?,
            Field::AgentStatBatch(batch) => {
                for s in batch.agent_stat {
                    save("agent.stat", s.timestamp, json!(s))?
                }
            }
            Field::AgentUriStat(batch) => {
                for s in batch.each_uri_stat {
                    save(
                        "agent.uri",
                        s.timestamp,
                        json!({"bucketVersion":batch.bucket_version,"stat":s}),
                    )?
                }
            }
            Field::ProfilerMetric(m) => save(&m.name, m.timestamp, json!(m))?,
        }
        Ok(())
    }
}
fn millis(ms: i64) -> Result<i64> {
    if ms == 0 {
        return Ok(db::now_ns());
    }
    ms.checked_mul(1_000_000)
        .ok_or_else(|| anyhow::anyhow!("timestamp out of range"))
}
fn success() -> Response<PResult> {
    Response::new(PResult {
        success: true,
        message: String::new(),
    })
}

fn lifecycle(
    c: &rusqlite::Connection,
    session: &str,
    code: i64,
    stream: i64,
) -> anyhow::Result<()> {
    use rusqlite::OptionalExtension;
    let prev=c.query_row("SELECT code,stream FROM agent_events WHERE session=? ORDER BY time_ns DESC,rowid DESC LIMIT 1",[session],
        |r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).optional()?;
    if let Some((last, owner)) = prev {
        // An obsolete ping stream must not close its replacement.
        if stream != 0 && (owner > stream || code != 10100 && last != 10100)
            || code == last && (stream == 0 || stream == owner)
        {
            return Ok(());
        }
        if last == 10100 && code == 10100 {
            c.execute("UPDATE agent_events SET stream=?1 WHERE rowid=(SELECT rowid FROM agent_events WHERE session=?2 ORDER BY time_ns DESC,rowid DESC LIMIT 1)",rusqlite::params![stream,session])?;
            return Ok(());
        }
    }
    c.execute(
        "INSERT INTO agent_events VALUES (?,?,?,?)",
        rusqlite::params![session, db::now_ns(), code, stream],
    )?;
    Ok(())
}

impl Db {
    async fn ingest_stream<T: prost::Message + 'static>(
        &self,
        req: Request<Streaming<T>>,
        save: fn(&Agent, &rusqlite::Transaction<'_>, T) -> Result<()>,
    ) -> Result<Response<()>, Status> {
        let agent = Agent::from(&req)?;
        let mut stream = req.into_inner();
        while let Some(first) = stream.message().await? {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(2);
            let mut size = first.encoded_len();
            let mut batch = vec![first];
            let mut end = None;
            while batch.len() < 64 && size < 512 * 1024 {
                match tokio::time::timeout_at(deadline, stream.message()).await {
                    Ok(Ok(Some(msg))) => {
                        size += msg.encoded_len();
                        batch.push(msg);
                    }
                    Ok(result) => {
                        end = Some(result);
                        break;
                    }
                    Err(_) => break,
                }
            }
            let agent = agent.clone();
            self.ingest(move |tx| {
                // A malformed packet must not roll back earlier valid packets from this stream.
                for msg in batch {
                    tx.execute_batch("SAVEPOINT packet")?;
                    if let Err(e) = save(&agent, tx, msg) {
                        tx.execute_batch("ROLLBACK TO packet; RELEASE packet")?;
                        return Ok(Err(e));
                    }
                    tx.execute_batch("RELEASE packet")?;
                }
                Ok(Ok(()))
            })
            .await
            .map_err(failure)?
            .map_err(failure)?;
            if let Some(result) = end {
                result?;
                break;
            }
        }
        Ok(Response::new(()))
    }

    async fn metadata<T: serde::Serialize + Send + 'static>(
        &self,
        req: Request<T>,
        kind: &'static str,
        id: String,
    ) -> Result<Response<PResult>, Status> {
        let agent = Agent::from(&req)?;
        let value = req.into_inner();
        self.write(move |tx| {
            tx.register(
                &agent.service,
                &agent.session,
                kind,
                &id,
                serde_json::to_string(&value)?,
            )?;
            Ok(())
        })
        .await
        .map_err(failure)?;
        Ok(success())
    }
}
#[tonic::async_trait]
impl agent_server::Agent for Db {
    async fn request_agent_info(
        &self,
        req: Request<PAgentInfo>,
    ) -> Result<Response<PResult>, Status> {
        let agent = Agent::from(&req)?;
        let info = req.into_inner();
        self.write(move |tx| {
            tx.register(
                &agent.service,
                &agent.session,
                "agent",
                "",
                serde_json::to_string(&info)?,
            )?;
            let code = if info.end_timestamp == 0 {
                10100
            } else if info.end_status == 201 {
                10201
            } else {
                10200
            };
            lifecycle(tx, &agent.session, code, 0)
        })
        .await
        .map_err(failure)?;
        Ok(success())
    }
    type PingSessionStream = tokio_stream::wrappers::ReceiverStream<Result<PPing, Status>>;
    async fn ping_session(
        &self,
        req: Request<Streaming<PPing>>,
    ) -> Result<Response<Self::PingSessionStream>, Status> {
        let agent = Agent::from(&req)?;
        let token = db::now_ns();
        let session = agent.session.clone();
        self.write(move |tx| lifecycle(tx, &session, 10100, token))
            .await
            .map_err(failure)?;
        let mut stream = req.into_inner();
        let db = self.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            let mut last = None;
            let mut code = 10201;
            loop {
                let msg = tokio::select! {
                    _=tx.closed()=>break,
                    msg=stream.message()=>msg,
                };
                let ping = match msg {
                    Ok(Some(ping)) => ping,
                    Ok(None) => {
                        code = 10200;
                        break;
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        break;
                    }
                };
                if tx.send(Ok(ping)).await.is_err() {
                    break;
                }
                // An idle agent can keep its ping stream open without reporting spans or stats.
                if last.is_none_or(|t: std::time::Instant| t.elapsed().as_secs() >= 30) {
                    let session = agent.session.clone();
                    if let Err(e)=db.write(move|c|{
                        c.execute("UPDATE metadata SET updated=unixepoch() WHERE session=? AND kind='agent'",[session])?;
                        Ok(())
                    }).await {eprintln!("agent heartbeat: {e}");}
                    last = Some(std::time::Instant::now());
                }
            }
            if let Err(e) = db
                .write(move |tx| lifecycle(tx, &agent.session, code, token))
                .await
            {
                eprintln!("agent disconnect: {e}");
            }
        });
        Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
            rx,
        )))
    }
}
#[tonic::async_trait]
impl metadata_server::Metadata for Db {
    async fn request_sql_meta_data(
        &self,
        r: Request<PSqlMetaData>,
    ) -> Result<Response<PResult>, Status> {
        let id = r.get_ref().sql_id.to_string();
        self.metadata(r, "sql", id).await
    }
    async fn request_sql_uid_meta_data(
        &self,
        r: Request<PSqlUidMetaData>,
    ) -> Result<Response<PResult>, Status> {
        let id = hex::encode(&r.get_ref().sql_uid);
        self.metadata(r, "sql_uid", id).await
    }
    async fn request_api_meta_data(
        &self,
        r: Request<PApiMetaData>,
    ) -> Result<Response<PResult>, Status> {
        let id = r.get_ref().api_id.to_string();
        self.metadata(r, "api", id).await
    }
    async fn request_string_meta_data(
        &self,
        r: Request<PStringMetaData>,
    ) -> Result<Response<PResult>, Status> {
        let id = r.get_ref().string_id.to_string();
        self.metadata(r, "string", id).await
    }
    async fn request_exception_meta_data(
        &self,
        r: Request<PExceptionMetaData>,
    ) -> Result<Response<PResult>, Status> {
        let agent = Agent::from(&r)?;
        let m = r.into_inner();
        self.write(move |tx| {
            let trace = agent.trace_id(m.transaction_id)?;
            for ex in m.exceptions {
                tx.append_log(Log {
                    time_ns: millis(ex.start_time)?,
                    trace_id: Some(trace.clone()),
                    span_id: Some(m.span_id.to_string()),
                    severity: 17,
                    service: agent.service.clone(),
                    body: format!("{}: {}", ex.exception_class_name, ex.exception_message),
                    payload: json!({"exception":ex,"uri":m.uri_template}),
                })?;
            }
            Ok(())
        })
        .await
        .map_err(failure)?;
        Ok(success())
    }
}

#[tonic::async_trait]
impl span_server::Span for Db {
    async fn send_span_batch(
        &self,
        req: Request<PSpanMessageBatch>,
    ) -> Result<Response<PSpanResultBatch>, Status> {
        let agent = Agent::from(&req)?;
        let batch = req.into_inner();
        self.ingest(move |tx| {
            for msg in batch.span {
                agent.span(tx, msg)?;
            }
            Ok(())
        })
        .await
        .map_err(failure)?;
        Ok(Response::new(PSpanResultBatch::default()))
    }
    async fn send_span(
        &self,
        req: Request<Streaming<PSpanMessage>>,
    ) -> Result<Response<()>, Status> {
        self.ingest_stream(req, |a, t, m| a.span(t, m)).await
    }
}
#[tonic::async_trait]
impl stat_server::Stat for Db {
    async fn send_agent_stat(
        &self,
        req: Request<Streaming<PStatMessage>>,
    ) -> Result<Response<()>, Status> {
        self.ingest_stream(req, |a, t, m| a.stat(t, m)).await
    }
}

mod commands;
pub use commands::CommandHub;
