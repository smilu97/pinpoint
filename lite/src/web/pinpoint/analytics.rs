use super::*;
use rusqlite::Connection;
pub fn routes() -> Router<Db> {
    Router::new()
        .route("/api/uriStat/summary", get(read))
        .route("/api/uriStat/chart", get(read))
        .route(
            "/api/errors/groups",
            get(|| async {
                Json(json!([
                    "Error Message",
                    "Error Class Name",
                    "Stack Trace",
                    "Path"
                ]))
            }),
        )
        .route("/api/errors/errorList", get(read))
        .route("/api/errors/errorList/groupBy", get(read))
        .route("/api/errors/chart", get(read))
        .route("/api/errors/transactionInfo", get(read))
}
async fn read(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    Query(q): Query<Params>,
) -> Api {
    let svc = service_header(&headers)?;
    if param(&q, "applicationName").is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let range = if uri.path().ends_with("/transactionInfo") {
        if param(&q, "transactionId").is_none() {
            return Err(StatusCode::BAD_REQUEST);
        }
        (0, i64::MAX / 1000000)
    } else {
        period(&q)?
    };
    db.read(move |c| report(c, uri.path(), &q, svc.as_deref(), range))
        .await
        .map(Json)
        .map_err(unavailable)
}
fn graph(name: &str, bins: &BTreeMap<i64, Summary>, ty: &str) -> Value {
    let fields: &[&str] = match ty {
        "failure" => &["failureCount"],
        "apdex" => &["apdex"],
        "latency" => &["avgTimeMs", "maxTimeMs"],
        _ => &["totalCount"],
    };
    let series: Vec<_> = fields
        .iter()
        .map(|k| json!({"fieldName":k,"values":bins.values().map(|v|v.metric(k)).collect::<Vec<_>>()}))
        .collect();
    json!({"title":name,"timestamp":bins.keys().collect::<Vec<_>>(),"metricValueGroups":[{"groupName":name,"chartType":"line","unit":if ty=="latency"{"ms"}else{"count"},"metricValues":series}]})
}
#[derive(Default)]
struct Summary {
    total: u64,
    failed: u64,
    sum: i64,
    max: i64,
    score: f64,
}
impl Summary {
    fn add(&mut self, ms: i64, failed: bool) {
        self.total += 1;
        self.failed += failed as u64;
        self.max = self.max.max(ms);
        self.sum += ms;
        self.score += if failed {
            0.
        } else if ms <= 1000 {
            1.
        } else if ms <= 3000 {
            0.5
        } else {
            0.
        };
    }
    fn metric(&self, key: &str) -> f64 {
        match key {
            "apdex" => self.score / self.total.max(1) as f64,
            "avgTimeMs" => self.sum as f64 / self.total.max(1) as f64,
            "maxTimeMs" => self.max as f64,
            "failureCount" => self.failed as f64,
            _ => self.total as f64,
        }
    }
}
#[derive(Default)]
struct Group {
    summary: Summary,
    bins: BTreeMap<i64, Summary>,
    latest: Value,
    first: i64,
}
// Prefer the agent's URI histograms, which include unsampled requests.
fn uri_stats(
    c: &Connection,
    q: &Params,
    service: Option<&str>,
    from: i64,
    to: i64,
    step: i64,
    chart: bool,
) -> anyhow::Result<BTreeMap<String, Group>> {
    let mut st = c.prepare(
        "SELECT time_ns/1000000,json_extract(payload,'$.point')
        FROM metrics WHERE name='agent.uri' AND time_ns BETWEEN ?1 AND ?2
        AND json_extract(payload,'$.application')=?3 AND (?4 IS NULL OR service=?4)
        AND (?5 IS NULL OR json_extract(payload,'$.agent')=?5)
        AND (?6 IS NULL OR json_extract(payload,'$.point.stat.uri')=?6)",
    )?;
    let mut rows = st.query(params![
        from * 1000000,
        to * 1000000,
        q["applicationName"],
        service,
        param(q, "agentId"),
        param(q, "uri")
    ])?;
    let mut groups = BTreeMap::new();
    while let Some(r) = rows.next()? {
        let t: i64 = r.get(0)?;
        let point: Value = serde_json::from_str(&r.get::<_, String>(1)?)?;
        let stat = &point["stat"];
        let Some(uri) = stat["uri"]
            .as_str()
            .filter(|s| !s.is_empty() && *s != "/NULL")
        else {
            continue;
        };
        let total = &stat["total_histogram"];
        let Some(bins) = total["histogram"].as_array().filter(|a| a.len() >= 5) else {
            continue;
        };
        let count = |a: &[Value]| a.iter().filter_map(Value::as_u64).sum::<u64>();
        let group = groups
            .entry(if chart { String::new() } else { uri.to_owned() })
            .or_insert_with(Group::default);
        group.latest = point["bucketVersion"].clone();
        let bucket = group
            .bins
            .entry(from + (t - from) / step * step)
            .or_default();
        for s in [&mut group.summary, bucket] {
            s.total += count(bins);
            s.failed += stat["failed_histogram"]["histogram"]
                .as_array()
                .map_or(0, |a| count(a));
            s.max = s.max.max(total["max"].as_i64().unwrap_or(0));
            s.sum = s.sum.saturating_add(total["total"].as_i64().unwrap_or(0));
            s.score += count(&bins[..4]) as f64 + 0.5 * bins[4].as_f64().unwrap_or(0.);
        }
    }
    Ok(groups)
}
fn report(
    c: &Connection,
    path: &str,
    q: &Params,
    service: Option<&str>,
    (from, to): (i64, i64),
) -> anyhow::Result<Value> {
    let errors = path.starts_with("/api/errors/");
    let ty = if errors {
        "total"
    } else {
        param(q, "type").unwrap_or("total")
    };
    let count = param(q, "count")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100)
        .min(10000);
    let mut results = vec![];
    let step = super::inspector::window(to - from, 30000);
    let mut groups = if errors {
        BTreeMap::new()
    } else {
        uri_stats(c, q, service, from, to, step, path.ends_with("/chart"))?
    };
    let keys = param(q, "groupBy")
        .unwrap_or("errorClassName")
        .replace("Error Class Name", "errorClassName")
        .replace("Error Message", "errorMessage")
        .replace("Stack Trace", "stackTraceHash")
        .replace("Path", "uriTemplate");
    let group_by = keys.as_str();
    if groups.is_empty()
        && (errors
            || param(q, "type").is_none()
            || std::env::var("PINPOINT_URI_FROM_SPANS").as_deref() == Ok("true"))
    {
        let mut stmt = c.prepare("SELECT s.accepted_ms,s.name,s.duration_ns/1000000,s.error,s.trace_id,s.span_id,
        json_extract(s.session,'$[2]'),CASE WHEN ?1 THEN s.payload END,l.payload,
        CASE WHEN ?1 THEN (SELECT json_extract(m.payload,'$.string_value') FROM metadata m WHERE m.session=s.session AND m.kind='string' AND m.id=cast(json_extract(s.payload,'$.exception_info.int_value') AS TEXT)) END
        FROM web_spans s LEFT JOIN logs l ON ?1 AND s.trace_id=l.trace_id AND s.span_id=l.span_id AND json_extract(l.payload,'$.exception') IS NOT NULL
        WHERE s.application=?2 AND s.accepted_ms BETWEEN ?3 AND ?4 AND (?1=0 OR s.error=1 OR l.payload IS NOT NULL)
        AND (?5 IS NULL OR s.service=?5) AND (?6 IS NULL OR json_extract(s.session,'$[2]')=?6)
        AND (?7 IS NULL OR s.name=?7) AND (?8 IS NULL OR s.trace_id=?8) AND (?9 IS NULL OR s.span_id=?9) ORDER BY s.accepted_ms DESC")?;
        let mut rows = stmt.query(params![
            errors,
            q["applicationName"],
            from,
            to,
            service,
            param(q, "agentId"),
            param(q, "uri"),
            param(q, "transactionId"),
            param(q, "spanId")
        ])?;

        while let Some(r) = rows.next()? {
            let t: i64 = r.get(0)?;
            let uri: String = r.get(1)?;
            let ms: i64 = r.get(2)?;
            let failed: bool = r.get(3)?;
            let mut key = uri.clone();
            let mut detail = Value::Null;
            if errors {
                let payload: Value = serde_json::from_str(&r.get::<_, String>(7)?)?;
                let http = payload["annotation"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|a| a["key"] == 46)
                    .and_then(|a| a.pointer("/value/field/IntValue"))
                    .and_then(Value::as_i64);
                let class = r
                    .get::<_, Option<String>>(9)?
                    .or_else(|| http.map(|v| format!("HTTP {v}")))
                    .unwrap_or_else(|| "Span error".into());
                let message = payload
                    .pointer("/exception_info/string_value")
                    .and_then(Value::as_str)
                    .unwrap_or(&class);
                detail = json!({"timestamp":t,"transactionId":r.get::<_,String>(4)?,"spanId":r.get::<_,String>(5)?,"agentId":r.get::<_,Option<String>>(6)?,
              "applicationName":q["applicationName"],"applicationServiceType":kind(payload["application_service_type"].as_i64().unwrap_or(0)),
              "exceptionId":"0","uriTemplate":uri,"errorClassName":class,"errorMessage":message,"exceptionDepth":0,"stackTrace":[],"stackTraceHash":""});
                if let Some(raw) = r.get::<_, Option<String>>(8)? {
                    let log: Value = serde_json::from_str(&raw)?;
                    let ex = &log["exception"];
                    detail["exceptionId"] = json!(ex["exception_id"].to_string());
                    detail["exceptionDepth"] = ex["exception_depth"].clone();
                    detail["errorClassName"] = ex["exception_class_name"].clone();
                    detail["errorMessage"] = ex["exception_message"].clone();
                    if log["uri"].as_str().is_some_and(|s| !s.is_empty()) {
                        detail["uriTemplate"] = log["uri"].clone();
                    }
                    let frames: Vec<_> = ex["stack_trace_element"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|x| json!({"className":x["class_name"],"fileName":x["file_name"],"methodName":x["method_name"],"lineNumber":x["line_number"]}))
                        .collect();
                    if !frames.is_empty() {
                        use std::hash::{DefaultHasher, Hash, Hasher};
                        let mut hash = DefaultHasher::new();
                        frames.hash(&mut hash);
                        detail["stackTraceHash"] = json!(format!("{:016x}", hash.finish()));
                        detail["stackTrace"] = json!(frames);
                    }
                }
                if param(q, "exceptionId").is_some_and(|id| detail["exceptionId"] != id) {
                    continue;
                }
                if ["Error Message", "Error Class Name", "Stack Trace", "Path"]
                    .iter()
                    .any(|k| param(q, k).is_some_and(|v| detail[*k] != v))
                {
                    continue;
                }
                if path.ends_with("errorList") || path.ends_with("transactionInfo") {
                    results.push(detail);
                    if results.len() == count
                        && param(q, "orderBy").unwrap_or("timestamp") == "timestamp"
                        && param(q, "isDesc") != Some("false")
                    {
                        break;
                    }
                    continue;
                }
                key = group_by
                    .split(',')
                    .map(|k| detail[k].to_string())
                    .collect::<Vec<_>>()
                    .join(",");
            }
            if !errors && path.ends_with("/chart") {
                key = String::new()
            }
            let group = groups.entry(key).or_default();
            group.summary.add(ms, failed);
            group
                .bins
                .entry(from + (t - from) / step * step)
                .or_default()
                .add(ms, failed);
            if group.latest.is_null() {
                group.latest = detail;
            }
            group.first = t;
        }
    }
    if errors && path.ends_with("/chart") {
        let step = super::inspector::window(to - from, 30000);
        let times: Vec<_> = (from / step * step..=to).step_by(step as usize).collect();
        let mut ranked: Vec<_> = groups.into_iter().collect();
        ranked.sort_by_key(|(_, g)| std::cmp::Reverse(g.summary.total));
        let series:Vec<_>=ranked.into_iter().take(5).map(|(k,g)|json!({"fieldName":k.trim_matches('"'),"values":times.iter().map(|t|g.bins.range(t..&(t+step)).map(|(_,b)|b.total).sum::<u64>()).collect::<Vec<_>>()})).collect();
        return Ok(
            json!({"title":"exceptionTrace","timestamp":times,"metricValueGroups":[{"groupName":"top5 error occurs","metricValues":series,"chartType":"line","unit":"COUNT"}]}),
        );
    }
    if path.ends_with("/chart") {
        if groups.is_empty() {
            let times: Vec<_> = (from / step * step..=to).step_by(step as usize).collect();
            return Ok(
                json!({"title":"uriStat","timestamp":times,"metricValueGroups":[{"chartType":if matches!(ty,"total"|"failure"){"bar"}else{"line"},"unit":"","metricValues":[],"groupName":""}]}),
            );
        }
        return Ok(graph(
            if errors { "Errors" } else { ty },
            &groups.remove("").unwrap_or_default().bins,
            ty,
        ));
    }
    for (uri, g) in groups {
        let s = g.summary;
        let chart = graph(&uri, &g.bins, ty);
        if !errors {
            results.push(json!({"uri":uri,"totalCount":s.total,"failureCount":s.failed,"avgTimeMs":s.metric("avgTimeMs"),"maxTimeMs":s.max,"apdex":s.metric("apdex"),"version":g.latest.as_i64().unwrap_or(1).to_string(),"chart":chart}));
        } else {
            let v = g.latest;
            let fields: serde_json::Map<_, _> = group_by
                .split(',')
                .filter(|k| v.get(*k).is_some())
                .map(|k| (k.to_owned(), v[k].clone()))
                .collect();
            results.push(json!({"mostRecentErrorClass":v["errorClassName"],"mostRecentErrorMessage":v["errorMessage"],"count":s.total,
                "firstOccurred":g.first,"lastOccurred":v["timestamp"],"chart":chart,"groupedFieldName":fields,"groupFilterParams":fields,
                "firstLineOfClassName":v["stackTrace"][0]["className"].as_str().unwrap_or(""),"firstLineOfMethodName":v["stackTrace"][0]["methodName"].as_str().unwrap_or(""),"lastTransactionSearchParams":v}));
        }
    }
    let order = param(q, "orderby")
        .or(param(q, "orderBy"))
        .unwrap_or(if errors {
            if path.ends_with("groupBy") {
                "count"
            } else {
                "timestamp"
            }
        } else {
            "totalCount"
        });
    results.sort_by(|a, b| {
        let cmp = match (a[order].as_f64(), b[order].as_f64()) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            _ => a[order].as_str().cmp(&b[order].as_str()),
        };
        if param(q, "isDesc") == Some("false") {
            cmp
        } else {
            cmp.reverse()
        }
    });
    results.truncate(count);
    Ok(json!(results))
}
