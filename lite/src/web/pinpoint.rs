use super::*;
use serde_json::json;

fn now() -> i64 {
    crate::db::now_ns() / 1_000_000
}
async fn time() -> Json<Value> {
    Json(json!({"currentServerTime":now()}))
}
async fn config() -> Json<Value> {
    let mut v = json!({"version":"4.0.1","openSource":true});
    for key in [
        "webhookEnable",
        "showActiveThread",
        "showActiveThreadDump",
        "sendUsage",
        "editUserInfo",
        "enableServerMapRealTime",
        "showApplicationStat",
        "showStackTraceOnError",
        "showSystemMetric",
        "showUrlStat",
        "showExceptionTrace",
        "showOtlpMetric",
        "showInspector",
        "showHeatmap",
    ] {
        v[key] = json!(false);
    }
    for key in [
        "enableHeatmap",
        "enableServerMapRealTime",
        "enableServerSideScanForScatter",
        "useStatisticsAgentState",
        "sampleScatter",
        "enableServiceMap",
    ] {
        v[format!("experimental.{key}.value")] = json!(false);
        v[format!("experimental.{key}.description")] = json!("");
    }
    for key in [
        "inspector",
        "serverMap",
        "exceptionTrace",
        "otlpMetric",
        "systemMetric",
        "uriStat",
    ] {
        v[format!("periodMax.{key}")] = json!(2);
        v[format!("periodInterval.{key}")] =
            json!(["5m", "20m", "1h", "3h", "6h", "12h", "1d", "2d"]);
    }
    Json(v)
}
fn kind(code: i64) -> &'static str {
    match code {
        1001 => "JAVA",
        1010 => "TOMCAT",
        1400 => "NODE",
        1700 => "PYTHON",
        1800 => "GO",
        _ => "UNKNOWN",
    }
}
fn service_header(headers: &axum::http::HeaderMap) -> Result<Option<String>, StatusCode> {
    headers
        .get("pServiceName")
        .map(|v| v.to_str().map(str::to_owned))
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)
}
async fn applications(
    State(db): State<Db>,
    headers: axum::http::HeaderMap,
    Query(params): Query<BTreeMap<String, String>>,
) -> Result<impl IntoResponse, StatusCode> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let service = service_header(&headers)?;
    let applications=db.read(move|c|{
        let mut stmt=c.prepare("SELECT DISTINCT application,coalesce(json_extract(payload,'$.application_service_type'),0)
             FROM spans WHERE ?1 IS NULL OR service=?1 ORDER BY 1,2")?;
        let rows=stmt.query_map([service],|r|{
            let code:i64=r.get(1)?;
            Ok(json!({"applicationName":r.get::<_,String>(0)?,"code":code,"serviceType":kind(code)}))
        })?;
        Ok(rows.collect::<Result<Vec<_>,_>>()?)
    }).await.map_err(unavailable)?;
    let mut hash = DefaultHasher::new();
    applications.hash(&mut hash);
    let etag = format!("\"{:x}\"", hash.finish());
    let response = if !params.contains_key("clearCache")
        && headers
            .get(header::IF_NONE_MATCH)
            .is_some_and(|tag| tag == etag.as_str())
    {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(applications).into_response()
    };
    Ok((
        [
            (header::ETAG, etag),
            (header::CACHE_CONTROL, "no-cache".into()),
            (header::VARY, "pServiceName, Accept-Encoding".into()),
        ],
        response,
    ))
}
mod transaction;
pub fn routes() -> Router<Db> {
    transaction::routes()
        .route("/api/serverTime", get(time))
        .route("/api-public/serverTime", get(time))
        .route("/api/configuration", get(config))
        .route("/api/applications", get(applications))
        .route("/api/servermap/serverMap", get(search))
        .route("/api/serverMap", get(search))
        .route("/api/histogram/statistics", get(search))
        .route("/api/statistics", get(search))
        .route("/api/histogram/statistics/links", get(search))
        .route("/api/statistics/links", get(search))
        .route("/api/getScatterData", get(search))
        .route("/api/heatmap/applicationData", get(search))
        .route("/api/getApdexScore", get(search))
}

use axum::extract::OriginalUri;
use chrono::{DateTime, NaiveDateTime};
use rusqlite::params;
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

fn timestamp(s: &str) -> Option<i64> {
    s.parse().ok().or_else(|| {
        NaiveDateTime::parse_from_str(s, "%Y%m%dT%H%M%S%.fZ")
            .ok()
            .map(|t| t.and_utc().timestamp_millis())
    })
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Search {
    from: String,
    to: String,
    #[serde(skip)]
    trace: Option<String>,
    #[serde(skip)]
    service: Option<String>,
    #[serde(alias = "application")]
    application_name: String,
    service_type_name: Option<String>,
    service_type_code: Option<i64>,
    agent_id: Option<String>,
    node_key: Option<String>,
    link_key: Option<String>,
    caller_range: Option<u8>,
    callee_range: Option<u8>,
    bidirectional: Option<bool>,
    limit: Option<usize>,
    x_group_unit: Option<i64>,
    y_group_unit: Option<i64>,
    min_elapsed_time: Option<i64>,
    max_elapsed_time: Option<i64>,
}
const BINS: [&str; 5] = ["1s", "3s", "5s", "Slow", "Error"];
#[derive(Default)]
struct Stats {
    counts: [u64; 5],
    sum: i64,
    max: i64,
    series: BTreeMap<usize, [u64; 9]>,
}
impl Stats {
    fn add(&mut self, index: usize, ms: i64, error: bool) {
        let bin = if error {
            4
        } else if ms <= 1000 {
            0
        } else if ms <= 3000 {
            1
        } else if ms <= 5000 {
            2
        } else {
            3
        };
        self.counts[bin] += 1;
        let row = self.series.entry(index).or_default();
        row[bin] += 1;
        row[8] += 1;
        row[7] += ms as u64;
        row[6] = row[6].max(ms as u64);
        row[5] = row[7] / row[8];
        self.sum += ms;
        self.max = self.max.max(ms);
    }
    fn view(&self, n: usize) -> Value {
        let total = self.counts.iter().sum::<u64>();
        let [fast, normal, slow, _, error] = self.counts;
        let mut histogram = json!({});
        let mut series = vec![];
        for (i, key) in BINS
            .iter()
            .chain(["Avg", "Max", "Sum", "Tot"].iter())
            .enumerate()
        {
            if i < 5 {
                histogram[*key] = json!(self.counts[i]);
            }
            let mut values = vec![0; n];
            for (&x, counts) in &self.series {
                values[x] = counts[i];
            }
            series.push(json!({"key":key,"values":values}));
        }
        json!({"totalCount":total,"slowCount":slow,"errorCount":error,"hasAlert":false,
            "histogram":histogram,"timeSeriesHistogram":series,
            "responseStatistics":{"Tot":total,"Sum":self.sum,"Avg":self.sum/total.max(1) as i64,"Max":self.max},
            "apdex":{"apdexScore":((fast+normal/2)*1000/total.max(1)) as f64/1000.,
                "apdexFormula":{"satisfiedCount":fast,"toleratingCount":normal,"totalSamples":total}}})
    }
}

#[derive(Default)]
struct Node {
    info: Value,
    stats: Stats,
    agents: BTreeMap<String, Stats>,
}
impl Node {
    fn error_count(&self) -> usize {
        self.agents.values().filter(|s| s.counts[4] > 0).count()
    }
    fn view(&self, key: &str, n: usize) -> Value {
        let mut v = self.stats.view(n);
        v.as_object_mut()
            .unwrap()
            .extend(self.info.as_object().unwrap().clone());
        let agents: Vec<_> = self
            .agents
            .keys()
            .map(|a| json!({"id":a,"name":a}))
            .collect();
        v["agents"] = json!(agents);
        v["key"] = json!(key);
        v["nodeKey"] = json!(key);
        v["serviceKey"] = json!(format!(
            "{}^{key}",
            self.info["serviceName"].as_str().unwrap()
        ));
        v["instanceCount"] = json!(agents.len());
        v["instanceErrorCount"] = json!(self.error_count());
        v["isQueue"] = json!(false);
        v["isAuthorized"] = json!(true);
        v
    }
}

async fn search(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    Query(mut q): Query<Search>,
) -> Api {
    let bad = StatusCode::BAD_REQUEST;
    q.service = service_header(&headers)?;
    let from = timestamp(&q.from).ok_or(bad)?;
    let to = timestamp(&q.to).ok_or(bad)?;
    if q.min_elapsed_time.unwrap_or(0) < 0
        || q.max_elapsed_time.unwrap_or(10000) > i32::MAX as i64
        || q.min_elapsed_time.unwrap_or(0) >= q.max_elapsed_time.unwrap_or(10000)
        || q.application_name.trim().is_empty()
        || from < 0
        || to <= from
        || to > i64::MAX / 1000000
        || to - from > 172800000
    {
        return Err(bad);
    }
    let path = uri.path().to_string();
    if path.ends_with("/links") && q.link_key.as_deref().is_none_or(str::is_empty) {
        return Err(bad);
    }
    if path.ends_with("getScatterData")
        && (q.limit.unwrap_or(0) == 0
            || q.x_group_unit.unwrap_or(0) <= 0
            || q.y_group_unit.unwrap_or(0) <= 0)
    {
        return Err(bad);
    }
    let service_type = q
        .service_type_name
        .as_deref()
        .or_else(|| q.service_type_code.map(kind))
        .ok_or(bad)?;
    let key = format!("{}^{service_type}", q.application_name);
    db.read(move |c| query_range(c, &q, &path, key, from, to))
        .await
        .map(Json)
        .map_err(unavailable)
}

fn query_range(
    c: &rusqlite::Connection,
    q: &Search,
    path: &str,
    key: String,
    from: i64,
    to: i64,
) -> anyhow::Result<Value> {
    let map = path.ends_with("/serverMap") || path.ends_with("/links");
    let target = q.node_key.as_deref().unwrap_or(&key);
    let step = ((to - from + 17999999) / 18000000) * 60000;
    let base = from / step * step;
    let times: Vec<_> = (base..=to).step_by(step as usize).collect();
    let n = times.len();
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut links: BTreeMap<(String, String), Stats> = BTreeMap::new();
    let time_column = if q.trace.is_some() {
        "s.start_ns/1000000"
    } else {
        "s.accepted_ms"
    };
    let trace_filter = if q.trace.is_some() {
        "s.trace_id=?5"
    } else {
        "?5 IS NULL"
    };
    let mut stmt=c.prepare(&format!("SELECT s.application,s.service,coalesce(json_extract(s.payload,'$.application_service_type'),0),
            coalesce(json_extract(s.session,'$[2]'),s.application),{time_column},s.duration_ns/1000000,s.error,s.trace_id,
            p.application,coalesce(json_extract(p.payload,'$.application_service_type'),0)
            FROM web_spans s LEFT JOIN spans p ON ?3 AND p.trace_id=s.trace_id AND p.span_id=s.parent_id
            WHERE {time_column} BETWEEN ?1 AND ?2 AND (?3 OR s.application=?4)
            AND {trace_filter} AND (?6 IS NULL OR s.service=?6) ORDER BY {time_column} DESC"))?;
    let mut rows = stmt.query(params![
        from,
        to,
        map,
        target.rsplit_once('^').map_or(target, |p| p.0),
        q.trace,
        q.service
    ])?;
    let mut dots: Vec<Value> = vec![];
    let mut groups = BTreeMap::new();
    let mut ids = BTreeMap::new();
    let mut metadata = json!({});
    let mut cells = BTreeMap::new();
    let mut success = 0;
    let mut fail = 0;
    let min = q.min_elapsed_time.unwrap_or(0);
    let max = q.max_elapsed_time.unwrap_or(10000);
    let mut complete = true;
    while let Some(r) = rows.next()? {
        let app: String = r.get(0)?;
        let svc: String = r.get(1)?;
        let code: i64 = r.get(2)?;
        let id = format!("{app}^{}", kind(code));
        if !map && id != target {
            continue;
        }
        let agent: String = r.get(3)?;
        if q.agent_id.as_ref().is_some_and(|a| a != &agent) {
            continue;
        }
        let t: i64 = r.get(4)?;
        let ms: i64 = r.get(5)?;
        let error: bool = r.get(6)?;
        let x = ((t - base) / step) as usize;
        if path.ends_with("getScatterData") {
            if dots.len() >= q.limit.unwrap().min(100000) {
                complete = false;
                break;
            }
            let group = (
                (t - from) / q.x_group_unit.unwrap(),
                ms / q.y_group_unit.unwrap(),
                error,
            );
            let count = groups.entry(group).or_insert((dots.len(), 0));
            count.1 += 1;
            let trace: String = r.get(7)?;
            let mut parts = trace.rsplitn(3, '^');
            let seq = parts.next().and_then(|s| s.parse::<i64>().ok());
            let start = parts.next().and_then(|s| s.parse::<i64>().ok());
            if let (Some(seq), Some(start), Some(root)) = (seq, start, parts.next()) {
                let next = ids.len();
                let idx = *ids
                    .entry((agent.clone(), root.to_owned(), start))
                    .or_insert(next);
                metadata[idx.to_string()] = json!([agent, root, start]);
                dots.push(json!([t - from, ms, idx, seq, !error as u8, 0]));
            } else {
                metadata["-1"] = json!([agent, "", 0]);
                dots.push(json!([t - from, ms, -1, trace, !error as u8, 0]));
            }
            continue;
        }
        if path.ends_with("applicationData") {
            if ms >= min && ms < max {
                let y = (ms - min) * 100 / (max - min);
                let cell = cells
                    .entry(x)
                    .or_insert_with(BTreeMap::new)
                    .entry(y)
                    .or_insert([0, 0]);
                cell[error as usize] += 1;
                if error {
                    fail += 1
                } else {
                    success += 1
                }
            }
            continue;
        }
        let node = nodes.entry(id.clone()).or_insert_with(|| Node {
            info: json!({"applicationName":app,"serviceName":svc,
                "serviceType":kind(code),"serviceTypeCode":code,"nodeCategory":"SERVER"}),
            ..Default::default()
        });
        node.stats.add(x, ms, error);
        node.agents.entry(agent).or_default().add(x, ms, error);
        if let Some(parent) = r.get::<_, Option<String>>(8)? {
            let source = format!("{parent}^{}", kind(r.get(9)?));
            links.entry((source, id)).or_default().add(x, ms, error);
        }
    }
    if path.ends_with("getScatterData") {
        for (leader, size) in groups.values() {
            dots[*leader][5] = json!(size);
        }
        let result_from = from + dots.last().and_then(|d| d[0].as_i64()).unwrap_or(0);
        let result_to = from + dots.first().and_then(|d| d[0].as_i64()).unwrap_or(0);
        dots.reverse();
        return Ok(
            json!({"currentServerTime":now(),"from":from,"to":to,"complete":complete,"resultFrom":result_from,"resultTo":result_to,"scatter":{"metadata":metadata,"dotList":dots}}),
        );
    }
    if path.ends_with("applicationData") {
        let columns:Vec<_>=cells.into_iter().map(|(x,rows)|{
                let list:Vec<_>=rows.into_iter().map(|(y,[ok,err])|json!({"row":y,"elapsedTime":min+y*(max-min)/100,"successCount":ok,"failCount":err})).collect();
                json!({"column":x,"timestamp":times[x],"cellDataList":list})
            }).collect();
        return Ok(
            json!({"size":{"width":n,"height":100},"summary":{"totalSuccessCount":success,"totalFailCount":fail},"heatmapData":columns}),
        );
    }
    if map {
        if let Some(link) = &q.link_key {
            let summary = link
                .split_once('~')
                .and_then(|(a, b)| links.get(&(a.into(), b.into())))
                .map(|s| s.view(n))
                .unwrap_or_else(|| Stats::default().view(n));
            return Ok(json!({"key":link,"histogram":summary["histogram"],
                "timeSeriesHistogram":summary["timeSeriesHistogram"],"timestamp":times,
                "responseStatistics":summary["responseStatistics"]}));
        }
        let mut selected = HashSet::from([&key]);
        for (outgoing, depth) in [
            (true, q.callee_range.unwrap_or(1)),
            (false, q.caller_range.unwrap_or(1)),
        ] {
            let mut seen = HashSet::from([&key]);
            for _ in 0..depth {
                let prev = seen.clone();
                for (a, b) in links.keys() {
                    if (outgoing || q.bidirectional == Some(true)) && prev.contains(a) {
                        seen.insert(b);
                    }
                    if (!outgoing || q.bidirectional == Some(true)) && prev.contains(b) {
                        seen.insert(a);
                    }
                }
                if prev == seen {
                    break;
                }
            }
            selected.extend(seen);
        }
        let data: Vec<_> = nodes
            .iter()
            .filter(|(k, _)| selected.contains(k))
            .map(|(k, v)| v.view(k, n))
            .collect();
        let mut edges = vec![];
        for ((a, b), s) in &links {
            let link = format!("{a}~{b}");
            if !selected.contains(a)
                || !selected.contains(b)
                || !nodes.contains_key(a)
                || !nodes.contains_key(b)
            {
                continue;
            }
            let dest = &nodes[b].info;
            let mut edge = s.view(n);
            edge.as_object_mut().unwrap().remove("apdex");
            edge.as_object_mut().unwrap().extend(json!({"key":link,"linkKey":link,"from":a,"to":b,"sourceInfo":nodes[a].info,"targetInfo":dest,
                    "filter":{"serviceName":dest["serviceName"],"applicationName":dest["applicationName"],"serviceTypeCode":dest["serviceTypeCode"],"serviceTypeName":dest["serviceType"]}}).as_object().unwrap().clone());
            for (name, k) in [("fromAgents", a), ("toAgents", b)] {
                edge[name] = json!(nodes[k]
                    .agents
                    .keys()
                    .map(|id| json!({"id":id,"name":id}))
                    .collect::<Vec<_>>());
            }
            edges.push(edge);
        }
        let fmt = |t| DateTime::from_timestamp_millis(t).unwrap().to_rfc3339();
        return Ok(
            json!({"applicationMapData":{"timestamp":times,"nodeDataArray":data,"linkDataArray":edges,"range":{"from":from,"to":to,"fromDateTime":fmt(from),"toDateTime":fmt(to)}}}),
        );
    }
    let node = nodes.remove(target).unwrap_or_default();
    let mut v = node.stats.view(n);
    if path.ends_with("getApdexScore") {
        return Ok(v["apdex"].take());
    }
    for field in ["apdex", "totalCount", "errorCount", "slowCount", "hasAlert"] {
        v.as_object_mut().unwrap().remove(field);
    }
    v["timestamp"] = json!(times);
    v["currentServerTime"] = json!(now());
    v["instanceCount"] = json!(node.agents.len());
    v["instanceErrorCount"] = json!(node.error_count());
    for field in [
        "agentHistogram",
        "agentResponseStatistics",
        "agentTimeSeriesHistogram",
        "serverList",
    ] {
        v[field] = json!({});
    }
    for (id, stats) in node.agents {
        let mut a = stats.view(n);
        v["agentHistogram"][&id] = a["histogram"].take();
        v["agentResponseStatistics"][&id] = a["responseStatistics"].take();
        v["agentTimeSeriesHistogram"][&id] = a["timeSeriesHistogram"].take();
        v["serverList"][&id] = json!({"name":id,"status":null,"linkList":[],"instanceList":{(id.clone()):{"name":id,"agentName":id,"hasInspector":false,"serviceType":node.info["serviceType"],"status":{"code":0,"desc":"UNKNOWN"}}}});
    }
    Ok(v)
}
