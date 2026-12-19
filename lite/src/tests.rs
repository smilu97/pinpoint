use super::*;
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use native::v1::{p_span_message::Field, span_server::Span, *};
use serde_json::{json, Value};
use tower::ServiceExt;

pub(crate) async fn get(db: &Db, path: &str) -> Value {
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
        local_async_id: Some(PLocalAsyncId {
            async_id: 7,
            sequence: 1,
        }),
        span_event: vec![PSpanEvent {
            start_elapsed: 8,
            end_elapsed: 4,
            depth: 1,
            ..Default::default()
        }],
        ..Default::default()
    });
    let span = Field::Span(PSpan {
        span_id: -42,
        parent_span_id: -1,
        start_time: 100,
        transaction_id: txn,
        elapsed: 30,
        exception_info: Some(PIntStringValue {
            int_value: 42,
            string_value: Some("test exception".into()),
        }),
        span_event: vec![PSpanEvent {
            start_elapsed: 1,
            end_elapsed: 2,
            async_event: 7,
            depth: 1,
            ..Default::default()
        }],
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
    let mut meta = tonic::Request::new(PStringMetaData {
        string_id: 42,
        string_value: "TestException".into(),
    });
    meta.metadata_mut()
        .insert("agentid", "agent".parse().unwrap());
    metadata_server::Metadata::request_string_meta_data(&db, meta)
        .await
        .unwrap();
    drop(db);
    let db = Db::open(path).unwrap();
    let result = get(&db, "/api/traces/agent%5E20%5E7").await;
    assert_eq!(result["spans"].as_array().unwrap().len(), 1);
    assert_eq!(result["spans"][0]["chunks"].as_array().unwrap().len(), 1);
    assert_eq!(result["spans"][0]["id"], "-42");
    let tree = get(&db, "/api/transaction/trace?traceId=agent%5E20%5E7").await;
    let rows = &tree["callStack"];
    assert_eq!(rows[3][0], 109);
    assert_eq!(rows[3][6], rows[2][5]);
    let flame = get(
        &db,
        "/api/transaction/traceViewerData?traceId=agent%5E20%5E7",
    )
    .await;
    assert_eq!(rows[1][9], "TestException");
    assert_eq!(rows[1][10], "test exception");
    assert_eq!(flame["traceEvents"][1]["name"], "TestException");
    assert_eq!(flame["traceEvents"][1]["args"]["parentId"], "1");
    assert_eq!(flame["traceEvents"][3]["ph"], "s");
    assert_eq!(flame["traceEvents"][4]["ph"], "f");
    assert_ne!(
        flame["traceEvents"][4]["tid"],
        flame["traceEvents"][2]["tid"]
    );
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

#[tokio::test]
async fn stock_react_server_map_to_call_tree() {
    use db::TraceStore;
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("pinpoint.db")).unwrap();
    db.write(|tx| {
        for (app, code, id, parent, t) in [
            ("front", 1400, "1", None, 100),
            ("orders", 1800, "-42", Some("1"), 105),
        ] {
            tx.append_span(db::Span {
                trace_id: "agent^20^7".into(),
                span_id: id.into(),
                parent_id: parent.map(str::to_owned),
                application: app.into(),
                service: "demo".into(),
                name: "/checkout".into(),
                start_ns: t * 1000000,
                duration_ns: 12000000,
                error: true,
                session: Some(json!(["demo", app, "agent", "20"]).to_string()),
                payload: json!({"application_service_type":code,"collector_accept_time":t+10}),
            })?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let args =
        "applicationName=front&serviceTypeName=NODE&from=19700101T000000Z&to=19700101T000001Z";
    let map = get(
        &db,
        &format!("/api/servermap/serverMap?{args}&callerRange=1&calleeRange=1"),
    )
    .await;
    assert_eq!(
        map["applicationMapData"]["linkDataArray"][0]["key"],
        "front^NODE~orders^GO"
    );
    let h = get(
        &db,
        &format!("/api/histogram/statistics?{args}&nodeKey=front%5ENODE"),
    )
    .await;
    assert_eq!(h["agentHistogram"]["agent"]["Error"], 1);
    assert_eq!(h["instanceErrorCount"], 1);
    let dots=get(&db,"/api/getScatterData?application=front&serviceTypeName=NODE&from=19700101T000000.050Z&to=1000&limit=100&xGroupUnit=10&yGroupUnit=5").await;
    assert_eq!(dots["scatter"]["dotList"], json!([[60, 12, 1, 0, 0, 1]]));
    assert_eq!(
        dots["scatter"]["metadata"]["1"],
        json!(["agent", "EMPTY^0^0", 0])
    );
    let drag=get(&db,"/api/heatmap/drag?application=front&serviceTypeName=NODE&x1=50&x2=120&y1=0&y2=30&dotStatus=false").await;
    assert_eq!(drag["metadata"][0]["traceId"], "agent^20^7");
    let trace = "traceId=agent%5E20%5E7&spanId=-42&agentId=agent";
    let tree = get(&db, &format!("/api/transaction/trace?{trace}")).await;
    let col = |k: &str| tree["callStackIndex"][k].as_u64().unwrap() as usize;
    assert_eq!(
        tree["callStack"][1][col("parentId")],
        tree["callStack"][0][col("id")]
    );
    assert_eq!(tree["callStack"][1][col("applicationName")], "orders");
    assert_eq!(tree["callStack"][1][col("beginOffsetNanos")], 5000000);
    let events = get(&db, &format!("/api/transaction/traceViewerData?{trace}")).await;
    assert_eq!(events["traceEvents"][1]["ts"], 105000);
    let meta = get(&db, &format!("/api/transaction/metadata?{trace}")).await;
    assert_eq!(meta["metadata"][0]["spanId"], "-42");
    let app = web::router().with_state(db);
    let response = app
        .clone()
        .oneshot(
            Request::post("/api/transactionmetadata")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(
                    "ApplicationName=orders&I0=agent%5E20%5E7&T0=115&R0=12",
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let value: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(value["metadata"], meta["metadata"]);
    let list = app
        .clone()
        .oneshot(
            Request::get("/api/applications")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let repeat = app
        .clone()
        .oneshot(
            Request::get("/api/applications")
                .header("If-None-Match", &list.headers()["etag"])
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(repeat.status(), StatusCode::NOT_MODIFIED);
    for (url, status) in [
        ("/api/getScatterData?from=bad", 400),
        ("/api/transactionmetadata", 405),
        ("/api/missing", 404),
        ("/serverMap/front@NODE", 200),
    ] {
        let r = app
            .clone()
            .oneshot(Request::get(url).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), status);
        if status != 200 {
            assert_eq!(r.headers()["content-type"], "application/problem+json");
        }
    }
}

async fn send(db: &Db, method: &str, url: &str, body: Value) -> Value {
    let r = web::router()
        .with_state(db.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(url)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = r.status();
    let bytes = to_bytes(r.into_body(), 1024 * 1024).await.unwrap();
    assert!(
        status.is_success(),
        "{method} {url} {status} {}",
        String::from_utf8_lossy(&bytes)
    );
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

#[tokio::test]
async fn upstream_ui_paths_have_handlers() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("web.db")).unwrap();
    let app = web::router()
        .with_state(db)
        .layer(axum::middleware::from_fn(
            |req: axum::extract::Request, next: axum::middleware::Next| async move {
                let matched = req
                    .extensions()
                    .get::<axum::extract::MatchedPath>()
                    .cloned();
                let mut response = next.run(req).await;
                if let Some(route) = matched {
                    response.extensions_mut().insert(route);
                }
                response
            },
        ));
    let constants =
        include_str!("../../web-frontend/src/main/v3/packages/ui/src/constants/EndPoints.ts");
    let mut paths = std::collections::BTreeSet::new();
    for line in constants.lines().filter(|l| l.starts_with("export const ")) {
        if let Some((_, suffix)) = line.split_once("${LOCAL_API_PATH}") {
            let path = format!("/api{}", suffix.split('`').next().unwrap());
            if !paths.insert(path.clone()) {
                continue;
            }
            let result = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("OPTIONS")
                        .uri(&path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            // A missing route also returns 405 from the GET-only SPA fallback.
            assert!(
                result
                    .extensions()
                    .get::<axum::extract::MatchedPath>()
                    .is_some(),
                "{path}"
            );
        }
    }
    assert!(paths.len() >= 69);
}
#[tokio::test]
async fn settings_and_rule_lifecycle() {
    use db::TraceStore;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.db");
    let db = Db::open(path.clone()).unwrap();
    send(
        &db,
        "POST",
        "/api/v2/services",
        json!({"serviceName":"shop"}),
    )
    .await;
    assert_eq!(get(&db, "/api/v2/services").await, json!(["shop"]));
    send(
        &db,
        "DELETE",
        "/api/v2/services/service?serviceName=shop",
        json!(null),
    )
    .await;
    send(
        &db,
        "POST",
        "/api/user",
        json!({"userId":"demo","name":"tester"}),
    )
    .await;
    send(
        &db,
        "POST",
        "/api/userGroup",
        json!({"id":"team","userId":"demo"}),
    )
    .await;
    assert_eq!(
        get(&db, "/api/userGroup/member?userGroupId=team").await,
        json!([])
    );
    send(
        &db,
        "POST",
        "/api/userGroup/member",
        json!({"userGroupId":"team","memberId":"demo"}),
    )
    .await;
    send(
        &db,
        "PUT",
        "/api/user",
        json!({"userId":"demo","name":"updated"}),
    )
    .await;
    let dashboard = json!({"applicationName":"Orders","appMetricDefinitionList":[{"metricName":"latency","layout":{"x":0,"y":0,"w":4,"h":2}}]});
    send(&db, "PATCH", "/api/otlp/metricDef/userDefined", dashboard).await;
    drop(db);
    let db = Db::open(path).unwrap();
    assert_eq!(
        get(&db, "/api/userGroup/member?userGroupId=team").await[0]["name"],
        "updated"
    );
    send(&db, "DELETE", "/api/user", json!({"userId":"demo"})).await;
    assert_eq!(
        get(&db, "/api/userGroup/member?userGroupId=team").await,
        json!([])
    );
    assert_eq!(
        get(
            &db,
            "/api/otlp/metricDef/userDefined?applicationName=Orders"
        )
        .await["appMetricDefinitionList"][0]["metricName"],
        "latency"
    );
    db.write(|tx| {
        tx.append_span(db::Span {
            application: "Orders".into(),
            name: "/checkout".into(),
            trace_id: "a^1^1".into(),
            span_id: "1".into(),
            start_ns: db::now_ns() - 1000000000,
            error: true,
            payload: json!({"application_service_type":1800}),
            ..Default::default()
        })
    })
    .await
    .unwrap();
    let presets = get(&db, "/api/alarm/template-presets").await;
    let mut item = presets
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|p| p["rules"].as_array().unwrap())
        .find(|r| r["conditions"]["metric"] == "error_rate")
        .unwrap()
        .clone();
    item["filters"] = json!([{"key":"uri","op":"CONTAINS","value":"check"},{"key":"uri","op":"NEQ","value":"/quote"}]);
    let mut template = send(
        &db,
        "POST",
        "/api/alarm/template",
        json!({"name":"Errors","items":[item]}),
    )
    .await;
    let apply = format!(
        "/api/alarm/template/{}/applications?applicationName=Orders&applicationType=GO",
        template["id"]
    );
    let rules = send(&db, "POST", &apply, json!(null)).await;
    let id = rules[0]["id"].as_i64().unwrap();
    let rule = format!("/api/alarm/rule/{id}");
    assert_eq!(get(&db, &format!("{rule}/state")).await["status"], "NORMAL");
    db.write(|tx| web::check_due(tx, db::now_ns() / 1000000 + 1100))
        .await
        .unwrap();
    assert_eq!(get(&db, &format!("{rule}/state")).await["status"], "FIRING");
    let channel = send(
        &db,
        "POST",
        "/api/alarm/channel",
        json!({"channelName":"local","methodType":"EMAIL","destination":"team"}),
    )
    .await;
    let links = format!("/api/alarm/channel/template/{}", template["id"]);
    send(
        &db,
        "POST",
        &format!("{links}/{}", channel["id"]),
        json!(null),
    )
    .await;
    assert_eq!(get(&db, &links).await[0]["channelName"], "local");
    template["items"][0]["conditions"]["threshold"] = json!(101);
    send(
        &db,
        "PUT",
        &format!("/api/alarm/template/{}", template["id"]),
        template,
    )
    .await;
    assert_eq!(get(&db, &format!("{rule}/state")).await["status"], "NORMAL");
    send(&db, "PATCH", &rule, json!({"enabled":false})).await;
    let events = get(&db, &format!("{rule}/history")).await;
    assert_eq!(events[0]["eventType"], "RESOLVED");
    assert_eq!(events[1]["eventType"], "FIRED");
    send(&db, "DELETE", &apply, json!(null)).await;
    assert_eq!(get(&db, "/api/alarm/rule").await, json!([]));
    let legacy = send(
        &db,
        "POST",
        "/api/application/alarmRule",
        json!({"applicationId":"Orders","checkerName":"ERROR_RATE","threshold":10}),
    )
    .await;
    let path = format!(
        "/api/alarm/rule/{}/state",
        legacy["ruleId"].as_str().unwrap()
    );
    assert_eq!(get(&db, &path).await["status"], "FIRING");
}

#[tokio::test]
async fn metrics_statistics_filters_and_services() {
    use db::{MetadataStore, MetricStore, TraceStore};
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("metrics.db")).unwrap();
    db.write(|tx|{
        let session=json!(["shop","Orders","agent","100"]).to_string();
        tx.register("shop",&session,"agent","",json!({"service_type":1800,"hostname":"local","agent_version":"1"}).to_string())?;
        tx.append_metric(db::Metric{service:"shop".into(),time_ns:200000000,name:"agent.stat".into(),value:None,payload:json!({"application":"Orders","agent":"agent","point":{"cpu_load":{"jvm_cpu_load":0.25,"system_cpu_load":0.5}}})})?;
        for (seq,failed) in [(1,false),(2,true)]{
            tx.append_span(db::Span{service:"shop".into(),application:"Orders".into(),name:"/checkout".into(),session:Some(session.clone()),trace_id:format!("agent^100^{seq}"),span_id:seq.to_string(),start_ns:200000000+seq*1000000,duration_ns:3000000,error:failed,payload:json!({"application_service_type":1800,"annotation":[{"key":46,"value":{"field":{"IntValue":502}}}]}),..Default::default()})?;
        }
        Ok(())
    }).await.unwrap();
    let args = "applicationName=Orders&serviceTypeName=GO&from=100&to=400";
    let read = |base: &str| format!("/api/{base}?{args}");
    assert_eq!(get(&db, &read("agents")).await[0]["agentId"], "agent");
    assert_eq!(
        get(&db, &read("uriStat/summary")).await[0]["failureCount"],
        1
    );
    assert_eq!(
        get(&db, &read("errors/errorList")).await[0]["errorClassName"],
        "HTTP 502"
    );
    assert_eq!(
        get(&db, &read("errors/errorList/groupBy")).await[0]["count"],
        1
    );
    db.write(|tx|tx.append_metric(db::Metric{service:"shop".into(),time_ns:200000000,name:"agent.uri".into(),value:None,
        payload:json!({"application":"Orders","agent":"agent","point":{"bucketVersion":0,"stat":{
            "uri":"/checkout","total_histogram":{"histogram":[2,1,0,0,1,0,0,0],"total":1500,"max":1200},
            "failed_histogram":{"histogram":[1,0,0,0,0,0,0,0]}
        }}})})).await.unwrap();
    let summary = get(&db, &read("uriStat/summary")).await;
    assert_eq!(summary[0]["totalCount"], 4);
    assert_eq!(summary[0]["avgTimeMs"], 375.);
    assert_eq!(summary[0]["apdex"], 0.875);
    let chart = get(
        &db,
        &format!("/api/inspector/agentStat/chart?{args}&agentId=agent&metricDefinitionId=cpu"),
    )
    .await;
    assert_eq!(chart["metricValues"][0]["valueList"][0], 25.0);
    let host=get(&db,"/api/systemMetric/hostGroup/host/collectedMetricData?from=100&to=400&hostGroupName=shop&hostName=local&metricDefinitionId=System%20CPU").await;
    assert_eq!(
        host["metricValueGroups"][0]["metricValues"][0]["values"][0],
        50.0
    );
    let filtered = get(
        &db,
        &format!("/api/servermap/filterServerMap?{args}&filter=%5B%7B%22ie%22%3Atrue%7D%5D"),
    )
    .await;
    assert_eq!(
        filtered["applicationMapData"]["nodeDataArray"][0]["totalCount"],
        1
    );
    let linked=get(&db,"/api/transaction/trace/link?traceId=agent%5E100%5E1&spanId=1&linkTraceId=agent%5E100%5E2&linkSpanId=2").await;
    assert_eq!(linked["callStack"].as_array().unwrap().len(), 4);
    assert_eq!(linked["callStack"][1][9], "http.status.code");
    assert_eq!(linked["callStack"][1][10], "502");
    assert_eq!(linked["spanId"], 2);
    let scatter = &filtered["applicationScatterData"]["Orders^GO"]["scatter"];
    let dot = &scatter["dotList"][0];
    let meta = &scatter["metadata"][dot[2].to_string()];
    assert_eq!(meta[1], "agent^100^2");
    let id = format!("{}^{}^{}", meta[1].as_str().unwrap(), meta[2], dot[3]);
    let form = format!(
        "I0={id}&T0={}&R0={}",
        dot[0].as_i64().unwrap()
            + filtered["applicationScatterData"]["Orders^GO"]["from"]
                .as_i64()
                .unwrap(),
        dot[1]
    );
    let response = web::router()
        .with_state(db.clone())
        .oneshot(
            Request::post("/api/transactionmetadata")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(form))
                .unwrap(),
        )
        .await
        .unwrap();
    let rows: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(rows["metadata"][0]["traceId"], meta[1]);
    let wrong_type = get(
        &db,
        &format!("/api/servermap/filterServerMap?{args}&filter=%5B%7B%22st%22%3A%22NODE%22%7D%5D"),
    )
    .await;
    assert_eq!(wrong_type["applicationMapData"]["nodeDataArray"], json!([]));
    let map = web::router()
        .with_state(db.clone())
        .oneshot(
            Request::get("/api/servermap/serviceMap?from=100&to=400")
                .header("pServiceName", "shop")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let value: Value =
        serde_json::from_slice(&to_bytes(map.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(
        value["applicationMapData"]["nodeDataArray"][0]["key"],
        "shop^Orders^GO"
    );
    let data = json!({"resourceMetrics":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"Orders"}}]},"scopeMetrics":[{"scope":{"name":"test"},"metrics":[{"name":"latency","unit":"ms","gauge":{"dataPoints":[{"timeUnixNano":"200000000","asDouble":30.0},{"timeUnixNano":"220000000","asDouble":10.0}]}}]}]}]});
    assert_eq!(post(&db, "/v1/metrics", data).await, StatusCode::OK);
    let property = get(&db, "/api/otlp/metricDef/property?applicationName=Orders").await;
    assert_eq!(property["metricGroupList"][0]["metricGroupName"], "latency");
    let result=send(&db,"POST","/api/otlp/metricData",json!({"from":100,"to":400,"applicationName":"Orders","metricGroupName":"test","metricName":"latency","aggregationFunction":"AVG"})).await;
    assert_eq!(result["metricValues"][0]["values"][0], 20.0);
    let query=get(&db,"/api/otlp/metricData?applicationName=Orders&from=100&to=400&metricGroupName=test&metricName=latency&fieldNameList=value&fieldNameList=other").await;
    assert_eq!(result, query);
}

#[tokio::test]
async fn protect_management_and_bind_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("test.db")).unwrap();
    let api = web::router().with_state(db.clone());
    for req in [
        Request::delete("/api/admin/agents?applicationName=shop&agentId=a&serviceTypeName=GO&password=redact-me").header("origin","http://elsewhere"),
        Request::delete("/api/admin/applications?applicationName=shop&serviceTypeName=GO"),
        Request::post("/api/user").header("origin","null"),
    ]{
        let response=api.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(),StatusCode::FORBIDDEN);
        let bytes=to_bytes(response.into_body(),4096).await.unwrap();
        let error:Value=serde_json::from_slice(&bytes).unwrap();
        assert!(error["parameters"].get("password").is_none());
        assert!(!String::from_utf8_lossy(&bytes).contains("redact-me"));
    }
    for (ty, query, args, expected) in [
        (
            "sql",
            "SELECT '?', ?, /* ? */ ?, ?",
            "a,,b, c",
            "SELECT '?', 'a,b', /* ? */ 'c', ?",
        ),
        ("mongoJson", r#"{"id":"?"}"#, "123", r#"{"id":123}"#),
    ] {
        let mut body = String::new();
        for (key, value) in [("type", ty), ("metaData", query), ("bind", args)] {
            body.push_str(&format!(
                "--test\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n"
            ));
        }
        body.push_str("--test--\r\n");
        let response = api
            .clone()
            .oneshot(
                Request::post("/api/bind")
                    .header("content-type", "multipart/form-data; boundary=test")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let data: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(data["bindedQuery"], expected);
    }
}

#[tokio::test]
async fn idle_agent_registration_ping_and_commands() {
    use profiler_command_service_client::ProfilerCommandServiceClient;
    use profiler_command_service_server::ProfilerCommandServiceServer;
    fn agent<T>(msg: T) -> tonic::Request<T> {
        let mut req = tonic::Request::new(msg);
        for (k, v) in [
            ("applicationname", "App"),
            ("agentid", "agent"),
            ("servicename", "shop"),
            ("supportcommandcode", "730;740;750"),
        ] {
            req.metadata_mut().insert(k, v.parse().unwrap());
        }
        req
    }
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("agent.db")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(
        Server::builder()
            .add_service(AgentServer::new(db.clone()))
            .add_service(ProfilerCommandServiceServer::new(db.clone()))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener)),
    );
    let mut client = agent_client::AgentClient::connect(url.clone())
        .await
        .unwrap();
    client
        .request_agent_info(agent(PAgentInfo {
            service_type: 1001,
            ..Default::default()
        }))
        .await
        .unwrap();
    assert_eq!(
        get(&db, "/api/applications").await[0]["serviceType"],
        "JAVA"
    );
    let mut pings = client
        .ping_session(agent(tokio_stream::iter([PPing::default()])))
        .await
        .unwrap()
        .into_inner();
    assert!(pings.message().await.unwrap().is_some());
    assert!(pings.message().await.unwrap().is_none());
    let end = crate::db::now_ns() / 1000000 + 100;
    let query = format!(
        "agentId=agent&applicationName=App&from={}&to={end}",
        end - 60000
    );
    let events = get(&db, &format!("/api/getAgentEvents?{query}")).await;
    assert_eq!(events[0]["eventTypeCode"], 10100);
    assert_eq!(events[1]["eventTypeCode"], 10200);
    let history = get(&db, &format!("/api/getAgentStatusTimeline?{query}")).await;
    assert_eq!(
        history["agentStatusTimeline"]["timelineSegments"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["value"],
        "SHUTDOWN"
    );
    let (keep_open, rx) = tokio::sync::mpsc::channel(1);
    let mut reopened = client
        .ping_session(agent(tokio_stream::wrappers::ReceiverStream::new(rx)))
        .await
        .unwrap()
        .into_inner();
    keep_open.send(PPing::default()).await.unwrap();
    assert!(reopened.message().await.unwrap().is_some());
    assert_eq!(db.disconnect_agents(true).await.unwrap(), 1);
    drop(keep_open);
    assert!(reopened.message().await.unwrap().is_none());
    let end = crate::db::now_ns() / 1000000 + 100;
    let events = get(
        &db,
        &format!(
            "/api/getAgentEvents?agentId=agent&applicationName=App&from={}&to={end}",
            end - 60000
        ),
    )
    .await;
    assert_eq!(events.as_array().unwrap().len(), 4);
    assert_eq!(events[3]["eventTypeCode"], 10300);
    let mut cmd = ProfilerCommandServiceClient::connect(url).await.unwrap();
    let (_tx, rx) = tokio::sync::mpsc::channel::<PCmdMessage>(1);
    let mut stream = cmd
        .handle_command_v2(agent(tokio_stream::wrappers::ReceiverStream::new(rx)))
        .await
        .unwrap()
        .into_inner();
    db.commands.counts("App", Some("other"));
    db.commands.counts("App", Some("shop"));
    let run = async {
        let count = stream.message().await.unwrap().unwrap();
        assert!(matches!(
            count.command,
            Some(p_cmd_request::Command::CommandActiveThreadCount(_))
        ));
        cmd.command_stream_active_thread_count(agent(tokio_stream::iter([
            PCmdActiveThreadCountRes {
                active_thread_count: vec![3, 2, 1, 0],
                ..Default::default()
            },
        ])))
        .await
        .unwrap();
        assert_eq!(
            db.commands.counts("App", Some("shop"))["agent"]["status"],
            json!([3, 2, 1, 0])
        );
        assert_eq!(db.commands.counts("App", Some("other")), json!({}));
        let answer = async {
            let request = stream.message().await.unwrap().unwrap();
            assert!(matches!(
                request.command,
                Some(p_cmd_request::Command::CommandActiveThreadDump(_))
            ));
            cmd.command_active_thread_dump(agent(PCmdActiveThreadDumpRes {
                common_response: Some(PCmdResponse {
                    response_id: request.request_id,
                    ..Default::default()
                }),
                version: "JAVA_21".into(),
                ..Default::default()
            }))
            .await
            .unwrap();
        };
        let (result, ()) = tokio::join!(
            get(
                &db,
                "/api/agent/activeThreadDump?applicationName=App&agentId=agent"
            ),
            answer
        );
        assert_eq!(result["message"]["version"], "JAVA_21");
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .unwrap();
    server.abort();
}

#[tokio::test]
async fn collector_disconnect_only_closes_open_streams_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("disconnect.db")).unwrap();
    db.write(|tx|{
        tx.execute_batch("INSERT INTO agent_events VALUES ('open',1,10100,1), ('closed',1,10100,2), ('closed',2,10200,2)")?;
        Ok(())
    }).await.unwrap();
    db.expire(1).await.unwrap();
    assert_eq!(db.disconnect_agents(false).await.unwrap(), 1);
    assert_eq!(db.disconnect_agents(true).await.unwrap(), 0);
    let code = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT code FROM agent_events ORDER BY time_ns DESC LIMIT 1",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(code, 10301);
}

#[tokio::test]
async fn host_metric_and_tail_stream() {
    use tokio_stream::StreamExt;
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(tmp.path().join("test.db")).unwrap();
    let body = json!({"metrics":[{"timestamp":100,"name":"cpu","tags":{"host":"box","cpu":"all"},"fields":{"usage":42}}]});
    assert_eq!(
        post(&db, "/telegraf", body.clone()).await,
        StatusCode::BAD_REQUEST
    );
    let response = otlp::http()
        .with_state(db.clone())
        .oneshot(
            Request::post("/telegraf")
                .header("hostGroupName", "lab")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let query="/api/systemMetric/hostGroup/host/collectedMetricData?hostGroupName=lab&hostName=box&metricDefinitionId=cpu.usage&from=90000&to=110000";
    assert_eq!(
        get(&db, query).await["metricValueGroups"][0]["metricValues"][0]["values"],
        json!([42.0])
    );
    let logs = |msg: &str| json!({"resourceLogs":[{"resource":{"attributes":[{"key":"host.name","value":{"stringValue":"box"}},{"key":"service.name","value":{"stringValue":"lab"}}]},"scopeLogs":[{"logRecords":[{"attributes":[{"key":"log.file.name","value":{"stringValue":"app.log"}}],"body":{"stringValue":msg}}]}]}]});
    assert_eq!(post(&db, "/v1/logs", logs("old")).await, StatusCode::OK);
    assert_eq!(
        get(&db, "/log/hostGroups/lab").await,
        json!({"files":["app.log"],"hosts":["box"]})
    );
    let response = web::router()
        .with_state(db.clone())
        .oneshot(
            Request::get("/log/hostGroups/lab/tail?hostNames=box&fileNames=app.log")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    assert_eq!(post(&db, "/v1/logs", logs("new")).await, StatusCode::OK);
    let bytes = tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let event = std::str::from_utf8(&bytes).unwrap();
    assert!(
        event.contains("tail-batch")
            && event.contains("lab:box:app.log")
            && event.contains("new")
            && !event.contains("old")
    );
}
#[tokio::test]
async fn collector_admin_and_live_sockets() {
    use tokio_stream::StreamExt;
    use tonic::service::Interceptor;
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(tmp.path().join("test.db")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut incoming = db.collector.incoming("agent", listener).unwrap();
    let _client = tokio::net::TcpStream::connect(addr).await.unwrap();
    let socket = incoming.next().await.unwrap().unwrap();
    assert_eq!(
        get(&db, "/channelz/servers/agent").await["stats"]["sockets"],
        json!([1])
    );
    drop(socket);
    assert_eq!(get(&db, "/channelz/sockets").await, json!([]));
    let app = web::router().with_state(db.clone());
    let req = || {
        Request::get("/admin/disableAccess")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(req()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let mut gate = db.collector.gate();
    assert!(gate.call(tonic::Request::new(())).is_ok());
    assert_eq!(
        app.layer(axum::Extension(web::login::Admin))
            .oneshot(req())
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(gate.call(tonic::Request::new(())).is_err());
}

#[tokio::test]
async fn otlp_distribution_charts_and_negative_contracts() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("dist.db")).unwrap();
    let metrics = json!({"resourceMetrics":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"Shop"}}]},"scopeMetrics":[{"metrics":[
        {"name":"shop.hist","histogram":{"aggregationTemporality":2,"dataPoints":[{"timeUnixNano":"2200000000","count":"3","explicitBounds":[4.0],"bucketCounts":["1","2"]}]}},
        {"name":"shop.exp","exponentialHistogram":{"aggregationTemporality":2,"dataPoints":[{"timeUnixNano":"2200000000","count":"3","scale":1,"positive":{"offset":2,"bucketCounts":["3"]}}]}},
        {"name":"shop.summary","summary":{"dataPoints":[{"timeUnixNano":"2200000000","count":"3","quantileValues":[{"quantile":0.95,"value":12.0}]}]}}
    ]}]}]});
    assert_eq!(post(&db, "/v1/metrics", metrics).await, StatusCode::OK);
    for (metric, field, n) in [
        ("hist", "(4.0, +Inf]", 2.),
        ("exp", "+0", 3.),
        ("exp", "positiveBucketsOffset", 2.),
        ("summary", "p95", 12.),
    ] {
        let value=send(&db,"POST","/api/otlp/metricData",json!({"applicationName":"Shop","metricGroupName":"shop","metricName":metric,"from":1100,"to":4500,"samplingInterval":2,"fieldNameList":[field],"primaryForFieldAndTagRelation":"tag"})).await;
        assert_eq!(value["timestamp"], json!([0, 2000, 4000]));
        assert_eq!(value["metricValues"][0]["legendName"], field);
        assert_eq!(value["metricValues"][0]["values"], json!([-1., n, -1.]));
    }
    for (path, status, detail) in [
        (
            "/api/user?userId=gone",
            500,
            "This api need to collect condition for search.",
        ),
        (
            "/api/transaction/traceCallTree",
            404,
            "No static resource api/transaction/traceCallTree.",
        ),
        ("/api/alarm/rule/91", 404, "Rule not found: 91"),
    ] {
        let response = web::router()
            .with_state(db.clone())
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["detail"], detail);
    }
}

#[tokio::test]
async fn map_cache_migration_boundaries_and_retention() {
    use db::TraceStore;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let span = |t: i64, ms: i64| db::Span {
        trace_id: t.to_string(),
        span_id: "1".into(),
        service: "shop".into(),
        application: "shop".into(),
        start_ns: t * 1000000,
        duration_ns: ms * 1000000,
        error: t == 120000,
        payload: json!({"application_service_type":1001,"accept_event":{}}),
        ..Default::default()
    };
    {
        let mut c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(include_str!("schema.sql")).unwrap();
        c.execute_batch("PRAGMA user_version=1; COMMIT").unwrap();
        let tx = c.transaction().unwrap();
        for (t, ms) in [
            (1, 3),
            (5, 5),
            (9, 7),
            (60000, 1300),
            (119999, 3400),
            (120000, 9),
            (120001, 6000),
        ] {
            tx.append_span(span(t, ms)).unwrap();
        }
        tx.commit().unwrap();
    }
    let db = Db::open(path.clone()).unwrap();
    let query =
        |a, b| format!("/api/serverMap?applicationName=shop&serviceTypeName=JAVA&from={a}&to={b}");
    for (a, b, count, sum, peak) in [
        (0, 120001, 7, 10724, 6000),
        (5, 8, 1, 5, 5),
        (5, 120000, 5, 4721, 3400),
        (60000, 119999, 2, 4700, 3400),
        (6, 119998, 2, 1307, 1300),
    ] {
        let v = get(&db, &query(a, b)).await;
        let nodes = v["applicationMapData"]["nodeDataArray"].as_array().unwrap();
        assert_eq!(nodes.len(), 2);
        for node in nodes {
            assert_eq!(node["totalCount"], count);
            assert_eq!(node["responseStatistics"]["Sum"], sum);
            assert_eq!(node["responseStatistics"]["Max"], peak);
            assert_eq!(node["responseStatistics"]["Avg"], sum / count);
        }
    }
    let before = get(&db, &query(0, 120001)).await;
    db.write(move |tx| tx.append_span(span(1, 9999)))
        .await
        .unwrap();
    assert!(db
        .write(|tx| -> anyhow::Result<()> {
            tx.execute("DELETE FROM spans", [])?;
            anyhow::bail!("rollback")
        })
        .await
        .is_err());
    drop(db);
    let db = Db::open(path).unwrap();
    assert_eq!(before, get(&db, &query(0, 120001)).await);
    db.expire(1).await.unwrap();
    db.read(|c| {
        for table in ["map_minutes", "map_facts", "map_pending", "map_dirty"] {
            assert_eq!(
                c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))?,
                0
            );
        }
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn late_map_dependencies_replace_placeholders() {
    use db::TraceStore;
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("late.db")).unwrap();
    let chunk = |dest: &str, next: i64| {
        json!({"span_event":[{"service_type":2101,"end_elapsed":10,
        "next_event":{"field":{"MessageEvent":{"next_span_id":next,"destination_id":dest,"end_point":"db:3306"}}}}]}).to_string()
    };
    let span = |id: &str, app: &str, parent: Option<&str>, t: i64| db::Span {
        trace_id: "trace".into(),
        span_id: id.into(),
        parent_id: parent.map(str::to_owned),
        service: "shop".into(),
        application: app.into(),
        start_ns: t * 1000000,
        duration_ns: 20000000,
        payload: json!({"application_service_type":1001}),
        ..Default::default()
    };
    db.write(move |tx| {
        tx.append_chunk("trace", "1", 1, chunk("placeholder", 2))?;
        tx.append_span(span("1", "front", Some("0"), 123))?;
        Ok(())
    })
    .await
    .unwrap();
    let path = "/api/serverMap?applicationName=front&serviceTypeName=JAVA&from=0&to=180000";
    assert!(get(&db, path).await.to_string().contains("placeholder"));
    db.write(move |tx| {
        tx.append_span(span("2", "child", Some("1"), 60100))?;
        tx.append_span(span("0", "parent", None, 120100))?;
        Ok(())
    })
    .await
    .unwrap();
    let map = get(&db, path).await;
    assert!(!map.to_string().contains("placeholder"));
    assert_eq!(
        map["applicationMapData"]["linkDataArray"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for _ in 0..2 {
        db.write(move |tx| tx.append_chunk("trace", "1", 2, chunk("mysql", -1)))
            .await
            .unwrap();
    }
    let map = get(&db, path).await;
    let links = map["applicationMapData"]["linkDataArray"]
        .as_array()
        .unwrap();
    assert_eq!(links.len(), 3);
    assert!(links.iter().all(|e| e["totalCount"] == 1));
    db.write(|tx| {
        tx.execute("DELETE FROM spans WHERE span_id='2'", [])?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(get(&db, path).await.to_string().contains("placeholder"));
}

#[tokio::test]
#[allow(deprecated)] // Exercise the legacy streaming RPC still used by older agents.
async fn stream_flushes_valid_prefix_on_error() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("stream.db")).unwrap();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(
        Server::builder()
            .add_service(span_server::SpanServer::new(db.clone()))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(socket)),
    );
    let mut client = span_client::SpanClient::connect(url).await.unwrap();
    let frames = (1..=70).map(|id| PSpanMessage {
        field: Some(Field::Span(PSpan {
            transaction_id: Some(PTransactionId {
                agent_id: "a".into(),
                agent_start_time: 1,
                sequence: id,
            }),
            span_id: id,
            parent_span_id: -1,
            elapsed: if id == 70 { -1 } else { 2 },
            ..Default::default()
        })),
    });
    let mut req = tonic::Request::new(tokio_stream::iter(frames));
    req.metadata_mut().insert("agentid", "a".parse().unwrap());
    assert!(client.send_span(req).await.is_err());
    db.read(|c| {
        assert_eq!(
            c.query_row("SELECT sum(samples) FROM map_minutes", [], |r| r
                .get::<_, i64>(0))?,
            69
        );
        Ok(())
    })
    .await
    .unwrap();
    server.abort();
}

#[tokio::test]
async fn compact_v2_migration_and_frozen_map_retention() {
    use db::TraceStore;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v2.db");
    let old = db::now_ns() - 2 * 86_400_000_000_000;
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(include_str!("schema.sql")).unwrap();
        c.execute_batch(include_str!("map.sql")).unwrap();
        c.execute("INSERT INTO spans VALUES ('old','1',NULL,'shop','shop','/',?,1,0,NULL,'{\"application_service_type\":1001}')",[old]).unwrap();
        c.execute_batch("COMMIT").unwrap();
    }
    let db = Db::open_profile(path.clone(), true).unwrap();
    db.write(|tx| {
        tx.append_native(
            db::Span {
                trace_id: "new".into(),
                span_id: "2".into(),
                start_ns: db::now_ns(),
                ..Default::default()
            },
            &PSpan {
                span_id: 2,
                application_service_type: 1001,
                ..Default::default()
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
    db.read(|c|{
        assert_eq!(c.query_row("SELECT count(*) FROM web_spans WHERE json_extract(payload,'$.application_service_type')=1001",[],|r|r.get::<_,i64>(0))?,2);
        assert!(c.query_row("SELECT typeof(payload)='blob' AND hex(substr(payload,1,4))='28B52FFD' FROM spans WHERE trace_id='new'",[],|r|r.get::<_,bool>(0))?);
        Ok(())
    }).await.unwrap();
    db.retain(1, 7).await.unwrap();
    drop(db);
    let db = Db::open(path).unwrap();
    for (days, count) in [(7, 2), (1, 1)] {
        db.retain(1, days).await.unwrap();
        db.read(move |c| {
            assert_eq!(
                c.query_row("SELECT count(*) FROM spans", [], |r| r.get::<_, i64>(0))?,
                1
            );
            assert_eq!(
                c.query_row("SELECT sum(samples) FROM map_minutes", [], |r| r
                    .get::<_, i64>(0))?,
                count
            );
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn concurrent_ingest_rollback_is_local_and_ack_follows_commit() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_profile(dir.path().join("queue.db"), true).unwrap();
    let mut jobs = tokio::task::JoinSet::new();
    for id in 0..48 {
        let db = db.clone();
        jobs.spawn(async move {
            let result = db
                .ingest(move |tx| {
                    tx.execute("INSERT INTO services VALUES (?)", [id])?;
                    anyhow::ensure!(id % 3 != 0, "invalid input");
                    Ok(id)
                })
                .await;
            assert_eq!(result.ok(), (id % 3 != 0).then_some(id));
            db.read(move |c| {
                assert_eq!(
                    c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM services WHERE name=?)",
                        [id],
                        |r| r.get::<_, bool>(0)
                    )?,
                    id % 3 != 0
                );
                Ok(())
            })
            .await
            .unwrap();
        });
    }
    while let Some(result) = jobs.join_next().await {
        result.unwrap();
    }
}
