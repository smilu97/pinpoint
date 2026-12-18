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
                let mut payload = json!(s);
                payload["collector_accept_time"] = json!(db::now_ns() / 1_000_000);
                tx.append_span(db::Span {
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
                    payload,
                })?;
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

impl Db {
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
        self.metadata(req, "agent", String::new()).await
    }
    type PingSessionStream = Streaming<PPing>;
    async fn ping_session(
        &self,
        req: Request<Streaming<PPing>>,
    ) -> Result<Response<Self::PingSessionStream>, Status> {
        Agent::from(&req)?;
        Ok(Response::new(req.into_inner()))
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
        self.write(move |tx| {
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
        let agent = Agent::from(&req)?;
        let mut stream = req.into_inner();
        while let Some(msg) = stream.message().await? {
            let agent = agent.clone();
            self.write(move |tx| agent.span(tx, msg))
                .await
                .map_err(failure)?;
        }
        Ok(Response::new(()))
    }
}
#[tonic::async_trait]
impl stat_server::Stat for Db {
    async fn send_agent_stat(
        &self,
        req: Request<Streaming<PStatMessage>>,
    ) -> Result<Response<()>, Status> {
        let agent = Agent::from(&req)?;
        let mut stream = req.into_inner();
        while let Some(msg) = stream.message().await? {
            let agent = agent.clone();
            self.write(move |tx| agent.stat(tx, msg))
                .await
                .map_err(failure)?;
        }
        Ok(Response::new(()))
    }
}

// Agents keep the command stream open even when no realtime view is attached.
// Consume the capability handshake until the agent disconnects.
type Commands =
    std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Result<PCmdRequest, Status>> + Send>>;
#[tonic::async_trait]
impl profiler_command_service_server::ProfilerCommandService for Db {
    type HandleCommandStream = Commands;
    type HandleCommandV2Stream = Commands;
    async fn handle_command(
        &self,
        req: Request<Streaming<PCmdMessage>>,
    ) -> Result<Response<Commands>, Status> {
        self.handle_command_v2(req).await
    }
    async fn handle_command_v2(
        &self,
        req: Request<Streaming<PCmdMessage>>,
    ) -> Result<Response<Commands>, Status> {
        use tokio_stream::StreamExt;
        Agent::from(&req)?;
        let stream = req.into_inner().filter_map(|item| item.err().map(Err));
        Ok(Response::new(Box::pin(stream)))
    }
    async fn command_echo(&self, _: Request<PCmdEchoResponse>) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("no active command"))
    }
    async fn command_stream_active_thread_count(
        &self,
        _: Request<Streaming<PCmdActiveThreadCountRes>>,
    ) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("realtime commands disabled"))
    }
    async fn command_active_thread_dump(
        &self,
        _: Request<PCmdActiveThreadDumpRes>,
    ) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("realtime commands disabled"))
    }
    async fn command_active_thread_light_dump(
        &self,
        _: Request<PCmdActiveThreadLightDumpRes>,
    ) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("realtime commands disabled"))
    }
}
