use super::*;
#[tokio::test]
#[ignore = "requires the Maven reference runner in lite/parity/check.py"]
async fn compare_java_reference() {
    use crate::db::{MetricStore, TraceStore};
    use crate::native::v1::{p_span_message::Field, span_server::Span, *};
    use crate::tests::get;
    use prost::Message;
    let j: Value = serde_json::from_slice(
        &std::fs::read(std::env::var("PP_JAVA_REFERENCE").unwrap()).unwrap(),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("compare.db")).unwrap();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let app = crate::web::router().with_state(db.clone());
    let listener = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    for key in ["sql", "mongo", "user", "badUser"] {
        let input = j[key].clone();
        let (status, body) = tokio::task::spawn_blocking(move || {
            let mut http = Easy::new();
            http.proxy("").unwrap();
            http.url(&format!("http://{addr}{}", input["url"].as_str().unwrap()))
                .unwrap();
            let mut headers = List::new();
            headers
                .append(&format!(
                    "Content-Type: {}",
                    input["type"].as_str().unwrap()
                ))
                .unwrap();
            http.http_headers(headers).unwrap();
            http.post_fields_copy(input["request"].as_str().unwrap().as_bytes())
                .unwrap();
            let mut output = vec![];
            {
                let mut transfer = http.transfer();
                transfer
                    .write_function(|bytes| {
                        output.extend_from_slice(bytes);
                        Ok(bytes.len())
                    })
                    .unwrap();
                transfer.perform().unwrap();
            }
            (http.response_code().unwrap(), output)
        })
        .await
        .unwrap();
        assert_eq!(json!(status), j[key]["status"], "{key}");
        if status == 200 {
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                j[key]["body"],
                "{key}"
            );
        }
    }
    listener.abort();
    let elapsed = j["elapsed"].as_array().unwrap().clone();
    db.write(move|c|{
            for (index,ms) in elapsed.iter().enumerate(){
                c.append_span(crate::db::Span{application:"Orders".into(),service:"shop".into(),trace_id:format!("t{index}"),span_id:"1".into(),
                    start_ns:200000000,duration_ns:ms.as_i64().unwrap()*1000000,error:ms==5500,payload:json!({"application_service_type":1001}),..Default::default()})?;
            }
            c.append_metric(crate::db::Metric{service:"shop".into(),name:"agent.uri".into(),time_ns:200000000,value:None,
                payload:json!({"application":"Orders","point":{"bucketVersion":0,"stat":{"uri":"/checkout",
                "total_histogram":{"histogram":[2,1,0,0,1,0,0,0],"total":1500,"max":1200},
                "failed_histogram":{"histogram":[1,0,0,0,0,0,0,0]}}}})})?;
            for (t,code) in [(100,10100),(350,10200)]{
                c.execute("INSERT INTO agent_events VALUES(?,?,?,0)",params![json!(["shop","Orders","agent","100"]).to_string(),t*1000000,code])?;
            }
            Ok(())
        }).await.unwrap();
    let args = "applicationName=Orders&serviceTypeName=JAVA&from=50&to=400";
    let data = get(&db, &format!("/api/servermap/serverMap?{args}")).await;
    let node = &data["applicationMapData"]["nodeDataArray"][0];
    assert_eq!(node["histogram"], j["histogram"]);
    assert_eq!(node["apdex"], j["apdex"]);
    assert_eq!(node["responseStatistics"]["Avg"], j["average"]);
    let uri = get(&db, &format!("/api/uriStat/summary?{args}")).await;
    assert_eq!(uri[0]["apdex"], j["uriApdex"]);
    assert_eq!(uri[0]["failureCount"], j["uriFailures"]);
    assert_eq!(
        get(&db, &format!("/api/getAgentEvents?{args}&agentId=agent")).await,
        j["events"]
    );
    let timeline = get(
        &db,
        &format!("/api/getAgentStatusTimeline?{args}&agentId=agent"),
    )
    .await;
    assert_eq!(
        timeline["agentStatusTimeline"]["timelineSegments"],
        j["timeline"]
    );
    db.write(|tx|{
            for (n,interval) in [(2,5000),(3,10000)]{
                tx.append_metric(crate::db::Metric{service:"shop".into(),time_ns:200000000,name:"agent.stat".into(),value:None,
                    payload:json!({"agent":"agent","application":"Orders","point":{"collect_interval":interval,
                        "gc":{"jvm_memory_heap_used":n},"transaction":{"sampled_new_count":n,"sampled_continuation_count":n,
                        "unsampled_new_count":n,"unsampled_continuation_count":n,"skipped_new_count":n,"skipped_continuation_count":n}}})})?;
            }
            Ok(())
        }).await.unwrap();
    let tps = get(
        &db,
        &format!(
            "/api/inspector/agentStat/chart?{args}&agentId=agent&metricDefinitionId=transaction"
        ),
    )
    .await;
    assert_eq!(tps, j["tps"]);
    let slots=get(&db,"/api/inspector/applicationStat/chart?applicationName=Orders&from=50000&to=14000000&metricDefinitionId=heap").await;
    assert_eq!(slots["timestamp"], j["slots"]);
    let heap = get(
        &db,
        &format!("/api/inspector/applicationStat/chart?{args}&metricDefinitionId=heap"),
    )
    .await;
    for (i, value) in [2., 2.5, 3.].into_iter().enumerate() {
        assert_eq!(heap["metricValues"][i]["valueList"][0], value);
    }
    let decode = |k: &str| hex::decode(j[k].as_str().unwrap()).unwrap();
    let fields = [
        Field::SpanChunk(PSpanChunk::decode(decode("chunk").as_slice()).unwrap()),
        Field::Span(PSpan::decode(decode("span").as_slice()).unwrap()),
    ];
    let mut req = tonic::Request::new(PSpanMessageBatch {
        span: fields
            .into_iter()
            .map(|f| PSpanMessage { field: Some(f) })
            .collect(),
    });
    req.metadata_mut()
        .insert("agentid", "agent".parse().unwrap());
    db.send_span_batch(req).await.unwrap();
    let tree = get(&db, "/api/transaction/trace?traceId=agent%5E100%5E1").await;
    let stack = &tree["callStack"];
    assert_eq!(stack[2][0], j["asyncStart"]);
    assert_eq!(json!(stack[2][6] == stack[1][5]), j["asyncLink"]);
    let viewer = get(
        &db,
        "/api/transaction/traceViewerData?traceId=agent%5E100%5E1",
    )
    .await;
    assert_eq!(viewer["traceEvents"], j["viewer"]);
    let rule = json!({"applicationName":"Orders","serviceName":"shop","severity":"CRITICAL","name":"Errors","dataSource":"APPLICATION_RESPONSE"});
    assert_eq!(
        prepare(&rule, &json!({"methodType":"SMS"}), "TIME", &[])["content"],
        j["sms"]
    );
    for format in ["DEFAULT", "SLACK"] {
        let channel = json!({"methodType":"WEBHOOK","config":{"format":format,"template":"${service_name} / ${application_name}"}});
        assert_eq!(prepare(&rule, &channel, "", &[]), j[format]);
        let default = json!({"methodType":"WEBHOOK","config":{"format":format}});
        assert_eq!(
            prepare(&rule, &default, "TIME", &[]),
            j[format!("default{format}")]
        );
    }
}
