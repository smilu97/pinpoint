use super::*;
use rusqlite::Connection;
use std::sync::LazyLock;
static DEFS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../web/dist/inspector.json"))
        .expect("upstream inspector definitions")
});

pub fn routes() -> Router<Db> {
    Router::new()
        .route("/api/agents", get(agents))
        .route("/api/agents/overview", get(agents))
        .route("/api/agents/statistics", get(agents))
        .route("/api/getDetailedAgentInfo", get(agents))
        .route("/api/getAgentEvents", get(agents))
        .route("/api/getAgentStatusTimeline", get(agents))
        .route("/api/inspector/agentStat/chart", get(chart))
        .route("/api/inspector/agentStat/chartList", get(chart))
        .route("/api/inspector/applicationStat/chart", get(chart))
        .route("/api/inspector/applicationStat/chartList", get(chart))
}

pub(super) fn registry(
    c: &Connection,
    q: &Params,
    service: Option<&str>,
) -> anyhow::Result<Vec<Value>> {
    let app = param(q, "applicationName").or(param(q, "application"));
    let mut st = c.prepare("SELECT json_extract(session,'$[1]'),json_extract(session,'$[2]'),cast(json_extract(session,'$[3]') as integer),payload,
      max(updated*1000,coalesce((SELECT max(time_ns)/1000000 FROM metrics WHERE name='agent.stat'
      AND metrics.service=json_extract(m.session,'$[0]') AND json_extract(metrics.payload,'$.application')=json_extract(m.session,'$[1]')
      AND json_extract(metrics.payload,'$.agent')=json_extract(m.session,'$[2]')),0),
      coalesce((SELECT max(start_ns)/1000000 FROM spans WHERE session=m.session),0)),json_extract(session,'$[0]')
      FROM metadata m WHERE kind='agent' AND (?1 IS NULL OR json_extract(session,'$[1]')=?1)
      AND (?2 IS NULL OR json_extract(session,'$[2]')=?2) AND (?3 IS NULL OR json_extract(session,'$[0]')=?3) ORDER BY 3 DESC")?;
    let mut rows = st.query(params![app, param(q, "agentId"), service])?;
    let mut result = vec![];
    while let Some(r) = rows.next()? {
        let app: String = r.get(0)?;
        let id: String = r.get(1)?;
        let start = r.get::<_, Option<i64>>(2)?.unwrap_or(0);
        let a: Value = serde_json::from_str(&r.get::<_, String>(3)?)?;
        let last: i64 = r.get(4)?;
        if param(q, "from")
            .and_then(timestamp)
            .is_some_and(|from| last < from)
            || param(q, "to")
                .or(param(q, "timestamp"))
                .and_then(timestamp)
                .is_some_and(|to| start > to)
        {
            continue;
        }
        let code = a["service_type"].as_i64().unwrap_or(0);
        let ty = kind(code);
        if param(q, "serviceTypeName").is_some_and(|t| ty != t)
            || param(q, "serviceTypeCode").is_some_and(|c| code.to_string() != c)
        {
            continue;
        }
        let running = now() - last < 90000 && a["end_timestamp"].as_i64().unwrap_or(0) == 0;
        let state = if running {
            json!({"desc":"Running","code":100})
        } else {
            json!({"desc":"Disconnected","code":300})
        };
        let meta = &a["server_meta_data"];
        let mut services = vec![];
        for s in meta["service_info"].as_array().into_iter().flatten() {
            services.push(json!({"serviceName":s["service_name"],"serviceLibs":s["service_lib"]}));
        }
        let mut v = json!({"applicationName":app,"agentId":id,"agentName":a["agent_name"].as_str().unwrap_or(""),
            "serviceName":r.get::<_,String>(5)?,"serviceTypeName":ty,"serviceType":ty,"serviceTypeCode":code,
            "startTimestamp":start,"initialStartTimestamp":start,"agentStartTime":start,"agentVersion":a["agent_version"],
            "ip":a["ip"],"pid":a["pid"],"ports":a["ports"],"hostName":a["hostname"],"vmVersion":a["vm_version"],
            "hasInspector":true,"container":a["container"].as_bool().unwrap_or(false),"linkList":[],
            "state":state,"currentState":state,"currentStateTimestamp":last,"lastState":state,"lastStateUpdateTimestamp":last});
        v["status"] = json!({"agentId":id,"eventTimestamp":last,"state":state});
        v["jvmInfo"] = json!({"jvmVersion":a["vm_version"],"gcTypeName":a["jvm_info"]["gc_type"].to_string(),"version":a["jvm_info"]["version"]});
        v["serverMetaData"] = json!({"serverInfo":meta["server_info"],"serviceInfos":services,"vmArgs":meta["vm_arg"].as_array().cloned().unwrap_or_default()});
        result.push(v);
    }
    Ok(result)
}
async fn agents(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    Query(q): Query<Params>,
) -> Api {
    let service = service_header(&headers)?;
    let path = uri.path();
    if path.starts_with("/api/get") && param(&q, "agentId").is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let range = if path.ends_with("Events") || path.ends_with("Timeline") {
        Some(period(&q)?)
    } else {
        None
    };
    let mut list = db
        .read(move |c| registry(c, &q, service.as_deref()))
        .await
        .map_err(unavailable)?;
    if path.ends_with("AgentInfo") {
        return list
            .into_iter()
            .next()
            .map(Json)
            .ok_or(StatusCode::NOT_FOUND);
    }
    if let Some((from, to)) = range {
        let mut events = vec![];
        let mut segments = vec![];
        let mut marks = vec![];
        for a in list.iter().rev() {
            let start = a["startTimestamp"].as_i64().unwrap();
            let last = a["lastStateUpdateTimestamp"].as_i64().unwrap();
            let running = a["state"]["code"] == 100;
            let end = if running { to } else { last.min(to) };
            segments.push(
                json!({"startTimestamp":start.max(from),"endTimestamp":end,"value":"RUNNING"}),
            );
            if end < to {
                segments
                    .push(json!({"startTimestamp":end,"endTimestamp":to,"value":"DISCONNECTED"}));
            }
            if (from..=to).contains(&start) {
                events.push(
                    json!({"agentId":a["agentId"],"eventTimestamp":start,"startTimestamp":start,"eventTypeCode":100,"eventTypeDesc":"Agent started","hasEventMessage":false}),
                );
                marks.push(
                    json!({"startTimestamp":start,"endTimestamp":start+1,"value":{"totalCount":1}}),
                );
            }
        }
        return Ok(Json(if path.ends_with("Events") {
            json!(events)
        } else {
            json!({"agentEventTimeline":{"timelineSegments":marks},"agentStatusTimeline":{"includeWarning":false,"timelineSegments":segments}})
        }));
    }
    for row in &mut list {
        row.as_object_mut().unwrap().remove("serverMetaData");
    }
    Ok(Json(json!(list)))
}

fn sample(point: &Value, key: &str, id: &str) -> Option<f64> {
    let path = match key {
        "heapUsed" => "/gc/jvm_memory_heap_used",
        "heapMax" => "/gc/jvm_memory_heap_max",
        "nonHeapUsed" => "/gc/jvm_memory_non_heap_used",
        "nonHeapMax" => "/gc/jvm_memory_non_heap_max",
        "gcOldCount" => "/gc/jvm_gc_old_count",
        "gcOldTime" => "/gc/jvm_gc_old_time",
        "jvm" => "/cpu_load/jvm_cpu_load",
        "system" => "/cpu_load/system_cpu_load",
        "totalThreadCount" => "/total_thread/total_thread_count",
        "openFileDescriptorCount" => "/file_descriptor/open_file_descriptor_count",
        "loaded" => "/loaded_class/loaded_class_count",
        "unLoaded" => "/loaded_class/unloaded_class_count",
        "directCount" => "/direct_buffer/direct_count",
        "directMemoryUsed" => "/direct_buffer/direct_memory_used",
        "mappedCount" => "/direct_buffer/mapped_count",
        "mappedMemoryUsed" => "/direct_buffer/mapped_memory_used",
        "avg" => "/response_time/avg",
        "max" => "/response_time/max",
        "deadlockedThreadCount" => "/deadlock/deadlocked_thread_count",
        "fastCount" => "/active_trace/histogram/active_trace_count/0",
        "normalCount" => "/active_trace/histogram/active_trace_count/1",
        "slowCount" => "/active_trace/histogram/active_trace_count/2",
        "verySlowCount" => "/active_trace/histogram/active_trace_count/3",
        "totalCount" if id == "activeTrace" => {
            return Some(
                point
                    .pointer("/active_trace/histogram/active_trace_count")?
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_f64)
                    .sum(),
            )
        }
        "collectInterval" => "/collect_interval",
        "totalCount" | "totalCountPerMs" => {
            let n: f64 = point["transaction"]
                .as_object()?
                .values()
                .filter_map(Value::as_f64)
                .sum();
            return Some(n * 1000. / point["collect_interval"].as_f64()?.max(1.));
        }
        "sampledNewCount" => "/transaction/sampled_new_count",
        "sampledContinuationCount" => "/transaction/sampled_continuation_count",
        "unsampledNewCount" => "/transaction/unsampled_new_count",
        "unsampledContinuationCount" => "/transaction/unsampled_continuation_count",
        "skippedNewSkipCount" => "/transaction/skipped_new_count",
        "skippedContinuationCount" => "/transaction/skipped_continuation_count",
        _ => return None,
    };
    let value = point.pointer(path)?.as_f64()?;
    if value < 0. {
        return None;
    }
    Some(if matches!(key, "jvm" | "system") {
        100. * value
    } else if path.starts_with("/transaction/") {
        value * 1000. / point["collect_interval"].as_f64()?.max(1.)
    } else {
        value
    })
}
async fn chart(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    Query(q): Query<Params>,
) -> Api {
    let (from, to) = period(&q)?;
    let service = service_header(&headers)?;
    let scope = if uri.path().contains("agentStat") {
        "agent"
    } else {
        "application"
    };
    let id = param(&q, "metricDefinitionId")
        .ok_or(StatusCode::BAD_REQUEST)?
        .to_owned();
    let def = &DEFS[scope][&id];
    if def.is_null()
        || param(
            &q,
            if scope == "agent" {
                "agentId"
            } else {
                "applicationName"
            },
        )
        .is_none()
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    db.read(move |c| stat_chart(c, &q, service.as_deref(), from, to, &id, def))
        .await
        .map(Json)
        .map_err(unavailable)
}

fn stat_chart(
    c: &Connection,
    q: &Params,
    service: Option<&str>,
    from: i64,
    to: i64,
    id: &str,
    def: &Value,
) -> anyhow::Result<Value> {
    let step = ((to - from + 599) / 600).max(5000);
    let mut st = c.prepare("SELECT time_ns/1000000,json_extract(payload,'$.point'),json_extract(payload,'$.agent') FROM metrics WHERE name='agent.stat'
        AND time_ns BETWEEN ?1 AND ?2 AND (?3 IS NULL OR json_extract(payload,'$.application')=?3) AND (?4 IS NULL OR json_extract(payload,'$.agent')=?4)
        AND (?5 IS NULL OR service=?5) ORDER BY time_ns")?;
    let app = param(q, "applicationName");
    let agent = param(q, "agentId");
    let mut rows = st.query(params![from * 1000000, to * 1000000, app, agent, service])?;
    let fields = def["fields"].as_array().unwrap();
    let mut buckets = BTreeMap::new();
    let mut sources: BTreeMap<String, BTreeMap<i64, Value>> = BTreeMap::new();
    let mut prev = BTreeMap::new();
    while let Some(r) = rows.next()? {
        let t = from + (r.get::<_, i64>(0)? - from) / step * step;
        let point: Value = serde_json::from_str(&r.get::<_, String>(1)?)?;
        let agent: String = r.get(2)?;
        let samples = buckets
            .entry(t)
            .or_insert_with(|| vec![Vec::new(); fields.len()]);
        for ds in point
            .pointer("/data_source_list/data_source")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            sources
                .entry(format!("{}:{}", agent, ds["id"]))
                .or_default()
                .insert(t, ds.clone());
        }
        for (i, f) in fields.iter().enumerate() {
            if let Some(mut v) = sample(&point, f["fieldName"].as_str().unwrap_or(""), id) {
                if f["postProcess"] == "delta" {
                    let old = prev.insert((agent.clone(), i), v).unwrap_or(v);
                    v = (v - old).max(0.);
                }
                samples[i].push(v);
            }
        }
    }
    if id == "apdex" {
        buckets.clear();
        let mut st = c.prepare("SELECT ?1+(accepted_ms-?1)/?2*?2,avg(case when error then 0 when duration_ns<=1000000000 then 1 when duration_ns<=3000000000 then 0.5 else 0 end)
          FROM web_spans WHERE accepted_ms BETWEEN ?1 AND ?3 AND (?4 IS NULL OR application=?4) AND (?5 IS NULL OR json_extract(session,'$[2]')=?5) AND (?6 IS NULL OR service=?6) GROUP BY 1")?;
        let mut rows = st.query(params![from, step, to, app, agent, service])?;
        while let Some(row) = rows.next()? {
            buckets.insert(row.get(0)?, vec![vec![row.get(1)?]]);
        }
    }
    let times: Vec<_> = buckets.keys().copied().collect();
    if id == "dataSource" {
        let groups: Vec<_> = sources
            .iter()
            .map(|(name, points)| {
                let values:Vec<_>=[("activeConnectionSize","active_connection_size"),("maxConnectionSize","max_connection_size")].iter().map(|(field,key)|{
                json!({"fieldName":field,"unit":"count","chartType":"spline","valueList":times.iter().map(|t|points.get(t).map(|p|&p[*key])).collect::<Vec<_>>()})
            }).collect();
                json!({"tags":[{"name":"id","value":name}],"metricValues":values})
            })
            .collect();
        return Ok(json!({"title":def["title"],"timestamp":times,"metricValueGroups":groups}));
    }
    let mut values = vec![];
    for (i, f) in fields.iter().enumerate() {
        let list: Vec<_> = buckets
            .values()
            .map(|samples| {
                let v = &samples[i];
                if v.is_empty() {
                    return None;
                }
                Some(match f["aggregationFunction"].as_str() {
                    Some("MAX") => v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    Some("SUM") => v.iter().sum(),
                    _ => v.iter().sum::<f64>() / v.len() as f64,
                })
            })
            .collect();
        if list.iter().any(Option::is_some) {
            values.push(json!({"fieldName":f["fieldName"],"chartType":f["chartType"],"unit":f["unit"],"valueList":list}));
        }
    }
    Ok(json!({"title":def["title"],"timestamp":times,"metricValues":values}))
}
