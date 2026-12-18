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
       ,(SELECT code FROM agent_events WHERE session=m.session ORDER BY time_ns DESC,rowid DESC LIMIT 1),
      (SELECT max(time_ns)/1000000 FROM agent_events WHERE session=m.session) FROM metadata m WHERE kind='agent' AND (?1 IS NULL OR json_extract(session,'$[1]')=?1)
      AND (?2 IS NULL OR json_extract(session,'$[2]')=?2) AND (?3 IS NULL OR json_extract(session,'$[0]')=?3) ORDER BY 3 DESC")?;
    let mut rows = st.query(params![app, param(q, "agentId"), service])?;
    let mut result = vec![];
    while let Some(r) = rows.next()? {
        let app: String = r.get(0)?;
        let id: String = r.get(1)?;
        let start = r.get::<_, Option<i64>>(2)?.unwrap_or(0);
        let a: Value = serde_json::from_str(&r.get::<_, String>(3)?)?;
        let mut last: i64 = r.get(4)?;
        let event = r.get::<_, Option<i64>>(6)?;
        let when = r.get::<_, Option<i64>>(7)?.unwrap_or(0);
        last = last.max(when);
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
        let state = match event {
            Some(10200) => json!({"desc":"Shutdown","code":200}),
            Some(10201) => json!({"desc":"Unexpected Shutdown","code":201}),
            Some(10300 | 10301) => json!({"desc":"Disconnected","code":300}),
            _ if a["end_timestamp"].as_i64().unwrap_or(0) > 0 => {
                json!({"desc":"Shutdown","code":200})
            }
            _ if now() - last < 90000 => json!({"desc":"Running","code":100}),
            _ => json!({"desc":"Disconnected","code":300}),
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
    if let Some((from, to)) = range {
        let events = path.ends_with("Events");
        return db
            .read(move |c| history(c, &q, service.as_deref(), from, to, events))
            .await
            .map(Json)
            .map_err(unavailable);
    }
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
    for row in &mut list {
        row.as_object_mut().unwrap().remove("serverMetaData");
    }
    Ok(Json(json!(list)))
}

fn history(
    c: &Connection,
    q: &Params,
    service: Option<&str>,
    from: i64,
    to: i64,
    events_only: bool,
) -> anyhow::Result<Value> {
    let mut stmt = c.prepare(
        "SELECT time_ns/1000000,code,coalesce(cast(json_extract(session,'$[3]') as integer), min(time_ns) over (partition by session)/1000000)
        FROM agent_events WHERE json_extract(session,'$[2]')=?1 AND time_ns/1000000<=?2
        AND (?3 IS NULL OR json_extract(session,'$[0]')=?3)
        AND (?4 IS NULL OR json_extract(session,'$[1]')=?4) ORDER BY time_ns,rowid",
    )?;
    let id = param(q, "agentId");
    let mut rows = stmt.query(params![
        id,
        to,
        service,
        param(q, "applicationName").or(param(q, "application"))
    ])?;
    let mut events = vec![];
    let mut segments = vec![];
    let mut marks = BTreeMap::<i64, usize>::new();
    let mut sessions = BTreeMap::new();
    let mut cursor = from;
    let mut state = "UNKNOWN";
    while let Some(row) = rows.next()? {
        let t: i64 = row.get(0)?;
        let code: i64 = row.get(1)?;
        let (desc, next) = match code {
            10100 => ("Agent connected", "RUNNING"),
            10199 => ("Agent ping", "RUNNING"),
            10200 => ("Agent shutdown", "SHUTDOWN"),
            10201 => ("Agent unexpected shutdown", "SHUTDOWN"),
            10300 => ("Agent connection closed by server", "UNKNOWN"),
            _ => ("Agent connection unexpectedly closed by server", "UNKNOWN"),
        };
        if t >= from {
            let start = row.get::<_, Option<i64>>(2)?.unwrap_or(t);
            events.push(
                json!({"agentId":id,"eventTimestamp":t,"startTimestamp":start,
                "eventTypeCode":code,"eventTypeDesc":desc,"hasEventMessage":false}),
            );
            *marks.entry(t).or_default() += 1;
            sessions.insert(start, (if next == "RUNNING" { to } else { t }, next));
        } else {
            state = next;
        }
    }
    if events_only {
        return Ok(json!(events));
    }
    // Java partitions by start timestamp before merging overlapping sessions.
    let mut merged: Vec<(i64, i64, &str)> = vec![];
    let mut warning = false;
    for (start, (end, next)) in sessions {
        let start = start.clamp(from, end);
        if let Some(last) = merged.last_mut().filter(|v| v.1 >= start) {
            warning = true;
            if end > last.1 {
                last.1 = end;
                last.2 = next;
            }
        } else {
            merged.push((start, end, next));
        }
    }
    for (start, end, next) in merged {
        if cursor < start {
            warning |= state == "RUNNING";
            segments.push(json!({"startTimestamp":cursor,"endTimestamp":start,"value":state}));
        }
        segments.push(json!({"startTimestamp":start,"endTimestamp":end,"value":"RUNNING"}));
        cursor = end;
        state = next;
    }
    if cursor < to {
        segments.push(json!({"startTimestamp":cursor,"endTimestamp":to,"value":state}));
    }
    let marks: Vec<_> = marks
        .into_iter()
        .map(|(t, n)| json!({"startTimestamp":t,"endTimestamp":t+1,"value":{"totalCount":n}}))
        .collect();
    Ok(
        json!({"agentEventTimeline":{"timelineSegments":marks},"agentStatusTimeline":{"includeWarning":warning,"timelineSegments":segments}}),
    )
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
            return Some(if key == "totalCount" {
                n
            } else {
                n * 1000. / point["collect_interval"].as_f64()?.max(1.)
            });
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
    db.read(move |c| {
        stat_chart(
            c,
            &q,
            service.as_deref(),
            (from, to),
            &id,
            def,
            scope == "application",
        )
    })
    .await
    .map(Json)
    .map_err(unavailable)
}

// TimeWindowSlotCentricSampler chooses the slot count nearest to 200.
fn window(duration: i64, min: i64) -> i64 {
    let low = (duration / 200 / min).max(1) * min;
    let high = low + min;
    if (duration - 200 * low).abs() * high < (duration - 200 * high).abs() * low {
        low
    } else {
        high
    }
}
fn stat_chart(
    c: &Connection,
    q: &Params,
    service: Option<&str>,
    (from, to): (i64, i64),
    id: &str,
    def: &Value,
    application: bool,
) -> anyhow::Result<Value> {
    let step = window(to - from, if application { 30000 } else { 10000 });
    let base = from / step * step;
    let mut st = c.prepare("SELECT time_ns/1000000,json_extract(payload,'$.point'),json_extract(payload,'$.agent') FROM metrics WHERE name='agent.stat'
        AND time_ns BETWEEN ?1 AND ?2 AND (?3 IS NULL OR json_extract(payload,'$.application')=?3) AND (?4 IS NULL OR json_extract(payload,'$.agent')=?4)
        AND (?5 IS NULL OR service=?5) ORDER BY time_ns")?;
    let app = param(q, "applicationName");
    let agent = param(q, "agentId");
    let mut rows = st.query(params![from * 1000000, to * 1000000, app, agent, service])?;
    let fields = def["fields"].as_array().unwrap();
    let mut buckets = BTreeMap::new();
    let mut sources: BTreeMap<String, BTreeMap<i64, Value>> = BTreeMap::new();

    while let Some(r) = rows.next()? {
        let t = r.get::<_, i64>(0)? / step * step;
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
            if let Some(v) = sample(&point, f["fieldName"].as_str().unwrap_or(""), id) {
                samples[i].push(v);
            }
        }
    }
    if id == "apdex" {
        buckets.clear();
        let mut st = c.prepare("SELECT accepted_ms/?2*?2,
          ((sum(error=0 and duration_ns/1000000<=1000)+sum(error=0 and duration_ns/1000000 between 1001 and 3000)/2)*1000/count(*))/1000.0
          FROM web_spans WHERE accepted_ms BETWEEN ?1 AND ?3 AND (?4 IS NULL OR application=?4) AND (?5 IS NULL OR json_extract(session,'$[2]')=?5) AND (?6 IS NULL OR service=?6) GROUP BY 1")?;
        let mut rows = st.query(params![from, step, to, app, agent, service])?;
        while let Some(row) = rows.next()? {
            buckets.insert(row.get(0)?, vec![vec![row.get(1)?]]);
        }
    }
    let times: Vec<_> = (base..=to).step_by(step as usize).collect();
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
    let interval = fields
        .iter()
        .position(|f| f["fieldName"] == "collectInterval");
    for (i, f) in fields.iter().enumerate() {
        if interval == Some(i) {
            continue;
        }
        let key = f["fieldName"].as_str().unwrap_or("");
        let agg = f["aggregationFunction"].as_str().unwrap_or("AVG");
        let name = f["fieldAlias"].as_str().unwrap_or(key);
        let series = match agg {
            "AVG_MIN_MAX" => vec!["MIN", "AVG", "MAX"],
            "AVG_MIN" => vec!["MIN", "AVG"],
            "MIN_MAX" => vec!["MIN", "MAX"],
            _ if application && id == "transaction" => vec!["AVG"],
            _ => vec![name],
        };
        for field in series {
            let mut previous = None;
            let list: Vec<f64> = times
                .iter()
                .map(|t| {
                    let Some(samples) = buckets.get(t) else {
                        return -1.;
                    };
                    let xs = &samples[i];
                    if xs.is_empty() {
                        return -1.;
                    }
                    let mut v = match field {
                        "MIN" => xs.iter().copied().fold(f64::INFINITY, f64::min),
                        "MAX" => xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                        _ if agg == "MAX" => xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                        _ if agg == "SUM" => xs.iter().sum(),
                        _ => xs.iter().sum::<f64>() / xs.len() as f64,
                    };
                    if let Some(pos) = interval.filter(|_| agg == "SUM") {
                        let dt = samples[pos].iter().sum::<f64>();
                        if dt <= 0. {
                            return -1.;
                        }
                        v = (v * 10000. / dt).round() / 10.;
                    }
                    if f["postProcess"] == "delta" {
                        let prior = previous.replace(v).unwrap_or(v);
                        if v >= prior {
                            v -= prior;
                        }
                    }
                    v
                })
                .collect();
            let chart = if id == "transaction" && !application {
                json!("areaSpline")
            } else {
                f["chartType"].clone()
            };
            values.push(json!({"fieldName":field,"chartType":chart,"unit":f["unit"],"valueList":list,"tagList":[]}));
        }
    }
    if id == "transaction" && !application {
        let list: Vec<_> = (0..times.len())
            .map(|i| {
                let total = values
                    .iter()
                    .filter_map(|s| s["valueList"][i].as_f64())
                    .sum::<f64>();
                (total * 10.).round() / 10.
            })
            .collect();
        values.push(json!({"fieldName":"totalCount","chartType":"tooltip","unit":"count","valueList":list,"tagList":[]}));
    }
    if application {
        values.sort_by_key(|v| match v["fieldName"].as_str() {
            Some("MIN") => 0,
            Some("AVG") => 1,
            _ => 2,
        });
    }
    Ok(json!({"title":def["title"],"timestamp":times,"metricValues":values}))
}
