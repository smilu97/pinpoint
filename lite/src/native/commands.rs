use super::*;
use p_cmd_request::Command;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicI32, Ordering},
        Mutex,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
struct Peer {
    remote: Option<std::net::SocketAddr>,
    agent: Agent,
    tx: mpsc::Sender<Result<PCmdRequest, Status>>,
    support: Vec<i32>,
    latest: Option<(i64, Vec<i32>)>,
    requested: i64,
    last_poll: i64,
}
#[derive(Default)]
pub struct CommandHub {
    peers: Mutex<HashMap<String, Peer>>,
    pending: Mutex<HashMap<(String, i32), oneshot::Sender<Value>>>,
    sequence: AtomicI32,
}
impl CommandHub {
    pub fn connections(&self, service: &str, app: &str, id: &str, start: i64) -> Vec<Value> {
        self.peers.lock().unwrap().values().filter_map(|p|{
            let a=&p.agent;
            let ts=serde_json::from_str::<Value>(&a.session).ok()?[3].as_str()?.parse::<i64>().ok()?;
            if a.application!=app || a.service!=service || (!id.is_empty() && id!=a.id) || (start>=0 && ts!=start){return None;}
            Some(json!({"remoteAddress":p.remote,"clusterKey":{"serviceName":service,"applicationName":app,"agentId":a.id,"startTimestamp":ts},"availableCheckConnectionState":p.support.contains(&710),"checkConnectionStatusResult":null}))
        }).collect()
    }
    fn next(&self) -> i32 {
        self.sequence.fetch_add(1, Ordering::Relaxed) + 1
    }
    pub fn counts(&self, app: &str, service: Option<&str>) -> Value {
        let now = db::now_ns() / 1000000;
        let mut counts = json!({});
        for peer in self.peers.lock().unwrap().values_mut() {
            if peer.agent.application != app || service.is_some_and(|s| s != peer.agent.service) {
                continue;
            }
            if !peer.support.contains(&730) {
                continue;
            }
            peer.last_poll = now;
            if now - peer.requested > 10000
                && peer.latest.as_ref().is_none_or(|(t, _)| now - t > 5000)
            {
                let command = Command::CommandActiveThreadCount(PCmdActiveThreadCount {});
                if peer
                    .tx
                    .try_send(Ok(PCmdRequest {
                        request_id: self.next(),
                        command: Some(command),
                    }))
                    .is_ok()
                {
                    peer.requested = now;
                }
            }
            if let Some((_, status)) = peer.latest.as_ref().filter(|(t, _)| now - t <= 5000) {
                counts[&peer.agent.id] =
                    json!({"agentName":"","code":0,"message":"OK","status":status});
            }
        }
        counts
    }
    pub async fn dump(
        &self,
        app: &str,
        id: &str,
        service: Option<&str>,
        command: Command,
    ) -> Option<Value> {
        self.request(app, id, service, None, command).await
    }
    pub async fn request(
        &self,
        app: &str,
        id: &str,
        service: Option<&str>,
        start: Option<i64>,
        command: Command,
    ) -> Option<Value> {
        let (key, tx) = self
            .peers
            .lock()
            .unwrap()
            .iter()
            .find(|(_, p)| {
                start.is_none_or(|ts| {
                    serde_json::from_str::<Value>(&p.agent.session)
                        .ok()
                        .and_then(|a| a[3].as_str()?.parse::<i64>().ok())
                        == Some(ts)
                }) && p.agent.id == id
                    && p.agent.application == app
                    && service.is_none_or(|s| s == p.agent.service)
            })
            .map(|(k, p)| (k.clone(), p.tx.clone()))?;
        let n = self.next();
        let (send, recv) = oneshot::channel();
        let token = (key, n);
        {
            let mut pending = self.pending.lock().unwrap();
            pending.retain(|_, tx| !tx.is_closed());
            pending.insert(token.clone(), send);
        }
        let reply = if tx
            .try_send(Ok(PCmdRequest {
                request_id: n,
                command: Some(command),
            }))
            .is_ok()
        {
            tokio::time::timeout(Duration::from_secs(4), recv)
                .await
                .ok()
                .and_then(Result::ok)
        } else {
            None
        };
        self.pending.lock().unwrap().remove(&token);
        reply.filter(|v| !v.is_null())
    }
    fn reply(&self, key: &str, n: i32, data: Value) {
        if let Some(sender) = self.pending.lock().unwrap().remove(&(key.to_owned(), n)) {
            let _ = sender.send(data);
        }
    }
    fn complete(&self, key: &str, data: Value) {
        let Some(n) = data["common_response"]["response_id"].as_i64() else {
            return;
        };
        let mut dumps = vec![];
        for d in data["thread_dump"].as_array().into_iter().flatten() {
            let thread = &d["thread_dump"];
            let state = thread["thread_state"]
                .as_i64()
                .and_then(|s| PThreadState::try_from(s as i32).ok())
                .map(|s| s.as_str_name().trim_start_matches("THREAD_STATE_"))
                .unwrap_or("UNKNOWN");
            let frames = thread["stack_trace"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            dumps.push(json!({"threadId":thread["thread_id"].to_string(),"threadName":thread["thread_name"],"threadState":state,
                "startTime":d["start_time"],"execTime":(db::now_ns()/1000000).saturating_sub(d["start_time"].as_i64().unwrap_or(0)),
                "localTraceId":d["local_trace_id"],"sampled":d["sampled"],"transactionId":d["transaction_id"],"entryPoint":d["entry_point"],"detailMessage":frames}));
        }
        self.reply(key,n as i32,json!({"code":data["common_response"]["status"],"message":{"threadDumpData":dumps,"type":data["type"],"subType":data["sub_type"],"version":data["version"]}}))
    }
}
type Commands = tokio_stream::wrappers::ReceiverStream<Result<PCmdRequest, Status>>;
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
        let agent = Agent::from(&req)?;
        let key = agent.session.clone();
        let hub = self.commands.clone();
        // v2 advertises capabilities in headers. Legacy agents use the first stream message.
        let support = req
            .metadata()
            .get("supportcommandcode")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("")
            .split(';')
            .filter_map(|s| s.parse::<i32>().ok())
            .collect();
        let remote = req.remote_addr();
        let mut stream = req.into_inner();
        let (tx, rx) = mpsc::channel(16);
        hub.peers.lock().unwrap().insert(
            key.clone(),
            Peer {
                remote,
                agent,
                tx: tx.clone(),
                support,
                latest: None,
                requested: 0,
                last_poll: 0,
            },
        );
        tokio::spawn(async move {
            use p_cmd_message::Message;
            while let Ok(Some(msg)) = stream.message().await {
                match msg.message {
                    Some(Message::HandshakeMessage(h)) => {
                        if let Some(peer) = hub
                            .peers
                            .lock()
                            .unwrap()
                            .get_mut(&key)
                            .filter(|p| p.tx.same_channel(&tx))
                        {
                            peer.support = h.support_command_service_key;
                        }
                    }
                    Some(Message::FailMessage(f)) => hub.reply(&key, f.response_id, Value::Null),
                    None => {}
                }
            }
            let mut peers = hub.peers.lock().unwrap();
            if peers.get(&key).is_some_and(|p| p.tx.same_channel(&tx)) {
                peers.remove(&key);
            }
        });
        Ok(Response::new(Commands::new(rx)))
    }
    async fn command_echo(&self, req: Request<PCmdEchoResponse>) -> Result<Response<()>, Status> {
        let a = Agent::from(&req)?;
        let d = req.into_inner();
        if let Some(c) = d.common_response {
            self.commands
                .reply(&a.session, c.response_id, json!(d.message))
        }
        Ok(Response::new(()))
    }
    async fn command_stream_active_thread_count(
        &self,
        req: Request<Streaming<PCmdActiveThreadCountRes>>,
    ) -> Result<Response<()>, Status> {
        let a = Agent::from(&req)?;
        let mut stream = req.into_inner();
        while let Some(msg) = stream.message().await? {
            let mut peers = self.commands.peers.lock().unwrap();
            let Some(p) = peers.get_mut(&a.session) else {
                break;
            };
            let now = db::now_ns() / 1000000;
            if now - p.last_poll > 10000 {
                p.latest = None;
                p.requested = 0;
                break;
            }
            p.latest = Some((now, msg.active_thread_count));
        }
        Ok(Response::new(()))
    }
    async fn command_active_thread_dump(
        &self,
        req: Request<PCmdActiveThreadDumpRes>,
    ) -> Result<Response<()>, Status> {
        let a = Agent::from(&req)?;
        self.commands.complete(&a.session, json!(req.into_inner()));
        Ok(Response::new(()))
    }
    async fn command_active_thread_light_dump(
        &self,
        req: Request<PCmdActiveThreadLightDumpRes>,
    ) -> Result<Response<()>, Status> {
        let a = Agent::from(&req)?;
        self.commands.complete(&a.session, json!(req.into_inner()));
        Ok(Response::new(()))
    }
}
