mod db;
mod native;
mod otlp;
mod query;
mod web;
use anyhow::{ensure, Result};
use axum::{extract::DefaultBodyLimit, Router};
use db::Db;
use native::v1::{
    agent_server::AgentServer, metadata_server::MetadataServer, span_server::SpanServer,
    stat_server::StatServer,
};
use opentelemetry_proto::tonic::collector::{
    logs::v1::logs_service_server::LogsServiceServer,
    metrics::v1::metrics_service_server::MetricsServiceServer,
    trace::v1::trace_service_server::TraceServiceServer,
};
use std::{
    env,
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tonic::{codec::CompressionEncoding::Gzip, transport::Server};
use tower_http::decompression::RequestDecompressionLayer;

async fn serve(addr: SocketAddr, app: Router) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let host: IpAddr = env::var("PINPOINT_BIND")
        .unwrap_or_else(|_| "127.0.0.1".into())
        .parse()?;
    let days: u32 = env::var("PINPOINT_DAYS")
        .unwrap_or_else(|_| "7".into())
        .parse()?;
    ensure!(
        (1..=36500).contains(&days),
        "PINPOINT_DAYS must be 1..36500"
    );
    let db = Db::open(
        env::var("PINPOINT_DB")
            .unwrap_or_else(|_| "data/pinpoint.db".into())
            .into(),
    )?;
    let cleanup = db.clone();
    tokio::spawn(web::monitor(db.clone()));
    tokio::spawn(async move {
        loop {
            if let Err(e) = cleanup.expire(days).await {
                eprintln!("retention: {e}");
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
    let addr = |port| SocketAddr::new(host, port);
    let api = web::router().with_state(db.clone());
    let ingest = otlp::http()
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .layer(RequestDecompressionLayer::new())
        .with_state(db.clone());
    eprintln!(
        "Pinpoint Lite http://{} | OTLP 4317/4318 | Pinpoint 9991/9992/9993",
        addr(8080)
    );
    let grpc = async {
        tokio::try_join!(
            Server::builder()
                .add_service(AgentServer::new(db.clone()).accept_compressed(Gzip))
                .add_service(MetadataServer::new(db.clone()).accept_compressed(Gzip))
                .add_service(
                    native::v1::profiler_command_service_server::ProfilerCommandServiceServer::new(
                        db.clone()
                    )
                    .accept_compressed(Gzip)
                )
                .serve(addr(9991)),
            Server::builder()
                .add_service(StatServer::new(db.clone()).accept_compressed(Gzip))
                .serve(addr(9992)),
            Server::builder()
                .add_service(SpanServer::new(db.clone()).accept_compressed(Gzip))
                .serve(addr(9993)),
            Server::builder()
                .add_service(TraceServiceServer::new(db.clone()).accept_compressed(Gzip))
                .add_service(MetricsServiceServer::new(db.clone()).accept_compressed(Gzip))
                .add_service(LogsServiceServer::new(db.clone()).accept_compressed(Gzip))
                .serve(addr(4317))
        )?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(serve(addr(8080), api), serve(addr(4318), ingest), grpc)?;
    Ok(())
}

#[cfg(test)]
mod tests;
