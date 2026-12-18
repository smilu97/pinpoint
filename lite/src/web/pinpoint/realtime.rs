use super::*;
use crate::native::v1::{p_cmd_request::Command, PCmdActiveThreadDump, PCmdActiveThreadLightDump};
use axum::extract::ws::{Message, WebSocketUpgrade};
pub fn routes() -> Router<Db> {
    Router::new()
        .route("/api/command/echo", get(dump))
        .route("/api/agent/activeThread", get(socket))
        .route("/api/agent/activeThreadDump", get(dump))
        .route("/api/agent/activeThreadLightDump", get(dump))
}
async fn dump(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    Query(q): Query<Params>,
) -> Result<axum::response::Response, StatusCode> {
    let service = service_header(&headers)?;
    let bad = StatusCode::BAD_REQUEST;
    let app = param(&q, "applicationName").ok_or(bad)?;
    let id = param(&q, "agentId").ok_or(bad)?;
    if uri.path().ends_with("/echo") {
        let message = param(&q, "message").ok_or(bad)?.to_owned();
        let start = param(&q, "startTimeStamp").and_then(timestamp).ok_or(bad)?;
        let result = db
            .commands
            .request(
                app,
                id,
                service.as_deref(),
                Some(start),
                Command::CommandEcho(crate::native::v1::PCmdEcho { message }),
            )
            .await
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        return Ok(result
            .as_str()
            .ok_or(StatusCode::BAD_GATEWAY)?
            .to_owned()
            .into_response());
    }
    let limit = param(&q, "limit")
        .unwrap_or("-1")
        .parse()
        .map_err(|_| bad)?;
    let thread_name = param(&q, "threadName")
        .into_iter()
        .flat_map(|s| s.split(','))
        .map(String::from)
        .collect();
    let local_trace_id = param(&q, "localTraceId")
        .into_iter()
        .flat_map(|s| s.split(','))
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|_| bad)?;
    let command = if uri.path().ends_with("LightDump") {
        Command::CommandActiveThreadLightDump(PCmdActiveThreadLightDump {
            limit,
            thread_name,
            local_trace_id,
        })
    } else {
        Command::CommandActiveThreadDump(PCmdActiveThreadDump {
            limit,
            thread_name,
            local_trace_id,
        })
    };
    db.commands
        .dump(app, id, service.as_deref(), command)
        .await
        .map(|v| Json(v).into_response())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}
async fn socket(State(db): State<Db>, ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.max_message_size(16384)
        .on_upgrade(move |mut socket| async move {
            let mut target = Value::Null;
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
            loop {
                tokio::select! {
                    msg = socket.recv() => match msg {
                        Some(Ok(Message::Text(s))) => {
                            let Ok(v) = serde_json::from_str::<Value>(&s) else { break };
                            if v["type"] == "REQUEST" && v["command"] == "activeThreadCount" {
                                target = v["parameters"].clone();
                            }
                        }
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                        _ => break
                    },
                    _ = tick.tick() => {
                        let data = if let Some(app) = target["applicationName"].as_str() {
                            let counts = db.commands.counts(app, target["serviceName"].as_str());
                            json!({"type":"RESPONSE","result":{
                                "timeStamp":now(),"applicationName":app,"activeThreadCounts":counts
                            }})
                        } else {
                            json!({"type":"PING"})
                        };
                        if socket.send(Message::Text(data.to_string())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        })
}
