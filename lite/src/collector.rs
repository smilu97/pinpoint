use crate::{
    db::Db,
    native::v1::{p_cmd_request::Command, PCmdEcho},
    web::login::Admin,
};
use axum::{
    extract::{OriginalUri, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::get,
    Extension, Json, Router,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
};
use tokio_stream::{wrappers::TcpListenerStream, Stream, StreamExt};
use tonic::transport::server::Connected;

#[derive(Default)]
pub struct Collector {
    disabled: AtomicBool,
    next: AtomicU64,
    sockets: Mutex<BTreeMap<u64, (std::net::SocketAddr, std::net::SocketAddr)>>,
    servers: Mutex<BTreeMap<&'static str, u16>>,
}
pub struct Socket {
    inner: TcpStream,
    id: u64,
    state: Arc<Collector>,
}
impl Drop for Socket {
    fn drop(&mut self) {
        self.state.sockets.lock().unwrap().remove(&self.id);
    }
}
impl Connected for Socket {
    type ConnectInfo = <TcpStream as Connected>::ConnectInfo;
    fn connect_info(&self) -> Self::ConnectInfo {
        self.inner.connect_info()
    }
}
impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}
impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
impl Collector {
    pub async fn http_gate(
        State(db): State<Db>,
        req: axum::extract::Request,
        next: axum::middleware::Next,
    ) -> Response {
        if db.collector.disabled.load(Relaxed) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        next.run(req).await
    }
    pub fn incoming(
        self: &Arc<Self>,
        name: &'static str,
        listener: TcpListener,
    ) -> io::Result<impl Stream<Item = io::Result<Socket>>> {
        let local = listener.local_addr()?;
        self.servers.lock().unwrap().insert(name, local.port());
        let state = self.clone();
        Ok(TcpListenerStream::new(listener).map(move |stream| {
            let inner = stream?;
            let id = state.next.fetch_add(1, Relaxed) + 1;
            state
                .sockets
                .lock()
                .unwrap()
                .insert(id, (local, inner.peer_addr()?));
            Ok(Socket {
                inner,
                id,
                state: state.clone(),
            })
        }))
    }
    pub fn gate(self: &Arc<Self>) -> impl tonic::service::Interceptor + Clone {
        let state = self.clone();
        move |request: tonic::Request<()>| {
            if state.disabled.load(Relaxed) {
                Err(tonic::Status::unavailable("collector access disabled"))
            } else {
                Ok(request)
            }
        }
    }
}
pub fn routes() -> Router<Db> {
    Router::new()
        .route("/admin/enableAccess", get(access))
        .route("/admin/disableAccess", get(access))
        .route("/admin/isEnable", get(access))
        .route("/channelz/servers", get(info))
        .route("/channelz/servers/:name", get(info))
        .route("/channelz/sockets", get(info))
        .route("/channelz/sockets/:logId", get(info))
        .route("/cluster/getClusterPoint", get(info))
        .route("/cluster/checkConnectionStatus", get(info))
        .route("/cluster/html/getClusterPoint", get(info))
        .route("/cluster/grpc/getClusterPoint", get(info))
        .route("/cluster/grpc/checkConnectionStatus", get(info))
        .route("/cluster/grpc/html/getClusterPoint", get(info))
}
async fn access(
    State(db): State<Db>,
    role: Option<Extension<Admin>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    if role.is_none() {
        return Err(StatusCode::FORBIDDEN);
    }
    if uri.path().ends_with("/isEnable") {
        return Ok(Json(
            json!({"result":"SUCCESS","isEnable":!db.collector.disabled.load(Relaxed)}),
        ));
    }
    if headers
        .get("sec-fetch-site")
        .is_some_and(|v| v != "same-origin")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    db.collector
        .disabled
        .store(uri.path().ends_with("/disableAccess"), Relaxed);
    Ok(Json(json!({"result":"SUCCESS"})))
}
async fn info(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Result<Response, StatusCode> {
    let path = uri.path();
    let bad = StatusCode::BAD_REQUEST;
    let arg = |k: &str| q.get(k).map(String::as_str);
    let result = if path.starts_with("/cluster/") {
        let app = arg("applicationName").ok_or(bad)?;
        let service = arg("serviceName").unwrap_or("DEFAULT");
        let agent = arg("agentId").unwrap_or("");
        let start = arg("startTimestamp")
            .unwrap_or("-1")
            .parse()
            .map_err(|_| bad)?;
        let mut rows = db.commands.connections(service, app, agent, start);
        if path.ends_with("/checkConnectionStatus") {
            if agent.is_empty() || start < 0 {
                return Err(bad);
            }
            let n = arg("checkCount")
                .unwrap_or("3")
                .parse::<usize>()
                .ok()
                .filter(|v| (1..=10).contains(v))
                .ok_or(bad)?;
            for row in &mut rows {
                let mut hits = 0;
                for i in 0..n {
                    let message = format!("ping-{i}");
                    let reply = db
                        .commands
                        .request(
                            app,
                            agent,
                            Some(service),
                            Some(start),
                            Command::CommandEcho(PCmdEcho {
                                message: message.clone(),
                            }),
                        )
                        .await;
                    if reply.as_ref().and_then(Value::as_str) == Some(&message) {
                        hits += 1;
                    }
                }
                row["checkConnectionStatusResult"] = json!(format!("{hits}/{n}"));
            }
        }
        Value::Array(rows)
    } else {
        let sockets = db.collector.sockets.lock().unwrap();
        let port = arg("localPort")
            .map(str::parse::<u16>)
            .transpose()
            .map_err(|_| bad)?;
        let rows: Vec<Value> = if path.starts_with("/channelz/servers") {
            db.collector
                .servers
                .lock()
                .unwrap()
                .iter()
                .filter(|(name, _)| {
                    path.ends_with("/servers") || path.rsplit('/').next() == Some(**name)
                })
                .map(|(name, port)| {
                    let ids: Vec<_> = sockets
                        .iter()
                        .filter(|(_, v)| v.0.port() == *port)
                        .map(|(id, _)| id)
                        .collect();
                    json!({"id":port,"name":name,"stats":{"listenSockets":[port],"sockets":ids}})
                })
                .collect()
        } else {
            let id = path
                .strip_prefix("/channelz/sockets/")
                .map(str::parse::<u64>)
                .transpose()
                .map_err(|_| bad)?;
            sockets.iter().filter(|(key,(local,remote))|id.is_none_or(|i|i==**key)&&port.is_none_or(|p|p==local.port())&&arg("remoteAddress").is_none_or(|r|r==remote.to_string()||r==remote.ip().to_string())).map(|(id,(local,remote))|json!({"id":id,"stats":{"local":local,"remote":remote}})).collect()
        };
        if path.matches('/').count() > 2 {
            rows.into_iter().next().ok_or(StatusCode::NOT_FOUND)?
        } else {
            Value::Array(rows)
        }
    };
    if path.contains("/html/")
        || headers
            .get("accept")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/html"))
    {
        let escaped = serde_json::to_string_pretty(&result)
            .unwrap()
            .replace('&', "&amp;")
            .replace('<', "&lt;");
        return Ok(Html(format!("<pre>{escaped}</pre>")).into_response());
    }
    Ok(Json(result).into_response())
}
