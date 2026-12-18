use super::*;
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use native::v1::{p_span_message::Field, span_server::Span, *};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn get(db: &Db, path: &str) -> Value {
    let response = web::router()
        .with_state(db.clone())
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}
async fn post(db: &Db, path: &str, body: Value) -> StatusCode {
    otlp::http()
        .with_state(db.clone())
        .oneshot(
            Request::post(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn native_retry_chunk_restart_and_expiration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    let db = Db::open(path.clone()).unwrap();
    let txn = Some(PTransactionId {
        agent_id: String::new(),
        agent_start_time: 20,
        sequence: 7,
    });
    let chunk = Field::SpanChunk(PSpanChunk {
        transaction_id: txn.clone(),
        span_id: -42,
        key_time: 101,
        ..Default::default()
    });
    let span = Field::Span(PSpan {
        span_id: -42,
        parent_span_id: -1,
        start_time: 100,
        transaction_id: txn,
        elapsed: 3,
        ..Default::default()
    });
    for field in [chunk.clone(), chunk, span.clone(), span] {
        let mut req = tonic::Request::new(PSpanMessageBatch {
            span: vec![PSpanMessage { field: Some(field) }],
        });
        req.metadata_mut()
            .insert("agentid", "agent".parse().unwrap());
        db.send_span_batch(req).await.unwrap();
    }
    drop(db);
    let db = Db::open(path).unwrap();
    let result = get(&db, "/api/traces/agent%5E20%5E7").await;
    assert_eq!(result["spans"].as_array().unwrap().len(), 1);
    assert_eq!(result["spans"][0]["chunks"].as_array().unwrap().len(), 1);
    assert_eq!(result["spans"][0]["id"], "-42");
    db.expire(1).await.unwrap();
    assert_eq!(get(&db, "/api/traces").await, json!([]));
    assert_eq!(
        db.read(|c| Ok(c.query_row("SELECT count(*) FROM chunks", [], |r| r.get::<_, i64>(0))?))
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn otlp_json_metrics_and_atomic_failure() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("test.db")).unwrap();
    let samples = json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":[
        {"name":"queue","gauge":{"dataPoints":[{"timeUnixNano":"200","asInt":"42"}]}},
        {"name":"size","histogram":{"aggregationTemporality":2,"dataPoints":[{"timeUnixNano":"300","count":"2","bucketCounts":["1","1"],"explicitBounds":[4.0]}]}}
    ]}]}]});
    assert_eq!(post(&db, "/v1/metrics", samples).await, StatusCode::OK);
    let result = get(&db, "/api/metrics").await;
    assert_eq!(result[0]["data"]["point"]["bucketCounts"], json!([1, 1]));
    assert_eq!(result[1]["value"], 42.0);
    let buckets = get(
        &db,
        "/api/metrics/minutes?service=unknown_service&name=queue",
    )
    .await;
    assert_eq!(buckets[0]["avg"], 42.0);
    let span = json!({"traceId":"11".repeat(16),"spanId":"22".repeat(8),"name":"call","startTimeUnixNano":"100","endTimeUnixNano":"200"});
    let bad = json!({"resourceSpans":[{"scopeSpans":[{"spans":[span,{}]}]}]});
    assert_eq!(post(&db, "/v1/traces", bad).await, StatusCode::BAD_REQUEST);
    assert_eq!(get(&db, "/api/traces").await, json!([]));
    assert_eq!(
        post(
            &db,
            "/v1/traces",
            json!({"resourceSpans":[{"scopeSpans":[{"spans":[span]}]}]})
        )
        .await,
        StatusCode::OK
    );
    let log = json!({"resourceLogs":[{"scopeLogs":[{"logRecords":[{"traceId":"11".repeat(16),"severityNumber":17,"body":{"stringValue":"failed"}}]}]}]});
    assert_eq!(post(&db, "/v1/logs", log).await, StatusCode::OK);
    let trace = get(&db, &format!("/api/traces/{}", "11".repeat(16))).await;
    assert_eq!(trace["logs"][0]["name"], "failed");
    assert_eq!(get(&db, "/api/logs?severity=20").await, json!([]));
}

#[tokio::test]
async fn otlp_grpc_gzip_and_http_protobuf_share_a_trace() {
    use opentelemetry_proto::tonic::{
        collector::trace::v1::{
            trace_service_client::TraceServiceClient, ExportTraceServiceRequest,
        },
        trace::v1::{ResourceSpans, ScopeSpans, Span as OtelSpan},
    };
    use prost::Message;
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("grpc.db")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(
        Server::builder()
            .add_service(TraceServiceServer::new(db.clone()).accept_compressed(Gzip))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener)),
    );
    let request = |id: u8, parent: Vec<u8>| ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            scope_spans: vec![ScopeSpans {
                spans: vec![OtelSpan {
                    trace_id: vec![3; 16],
                    span_id: vec![id; 8],
                    parent_span_id: parent,
                    start_time_unix_nano: 1000,
                    end_time_unix_nano: 2000,
                    name: format!("op{id}"),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    let mut client = TraceServiceClient::connect(format!("http://{address}"))
        .await
        .unwrap()
        .send_compressed(Gzip);
    client.export(request(2, vec![1; 8])).await.unwrap();
    let response = otlp::http()
        .with_state(db.clone())
        .oneshot(
            Request::post("/v1/traces")
                .header("content-type", "application/x-protobuf")
                .body(Body::from(request(1, vec![]).encode_to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let traces = get(&db, "/api/traces").await;
    assert_eq!(traces[0]["count"], 2);
    assert_eq!(traces[0]["name"], "op1");
    server.abort();
}

#[test]
fn refuse_an_unrelated_sqlite_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unrelated.db");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute("CREATE TABLE logs(message TEXT)", []).unwrap();
    assert!(Db::open(path).is_err());
    assert_eq!(
        c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}
