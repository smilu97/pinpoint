use super::*;
mod histograms;
use histograms::date;
use serde_json::json;

fn now() -> i64 {
    crate::db::now_ns() / 1_000_000
}
async fn time() -> Json<Value> {
    Json(json!({"currentServerTime":now()}))
}
async fn config() -> Json<Value> {
    let demo = std::env::var("PINPOINT_DEMO").as_deref() == Ok("true");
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
        // These flags describe the stock UI. Lite has no usage reporting client.
        v[key] = json!(match key {
            "webhookEnable" | "enableServerMapRealTime" | "showApplicationStat" => demo,
            "sendUsage" | "showStackTraceOnError" => !demo,
            _ => true,
        });
    }
    for (key, label) in [
        (
            "enableServerMapRealTime",
            "Enable real-time update in the server-map.",
        ),
        (
            "enableServerSideScanForScatter",
            "Enable server-side scanning to query the data in the scatter chart.",
        ),
        (
            "useStatisticsAgentState",
            "Uses statistics-based agent state in the server map.",
        ),
        ("sampleScatter", "Sample data in the scatter chart."),
        (
            "enableServiceMap",
            "Enable service-based application map grouping.",
        ),
    ] {
        v[format!("experimental.{key}.value")] = json!(key == "sampleScatter");
        v[format!("experimental.{key}.description")] = json!(label);
    }
    for (key, days) in [
        ("inspector", 42),
        ("serverMap", 2),
        ("exceptionTrace", 7),
        ("otlpMetric", 28),
        ("systemMetric", 28),
        ("uriStat", 28),
    ] {
        let mut periods = vec!["5m", "20m", "1h", "3h", "6h", "12h", "1d", "2d"];
        if days >= 7 {
            periods.push("1w");
        }
        if days == 28 {
            periods.extend(["2w", "4w"]);
        }
        if days == 42 {
            periods.extend(["3w", "6w"]);
        }
        v[format!("periodMax.{key}")] = json!(days);
        v[format!("periodInterval.{key}")] = json!(periods);
    }
    v["experimental.enableServiceMap.value"] =
        json!(std::env::var("PINPOINT_SERVICE_MAP").map_or(!demo, |v| v == "true"));
    v["experimental.enableServerMapRealTime.value"] = json!(true);
    Json(v)
}
const TYPES: &[(i64, &str)] = &[
    (1000, "STAND_ALONE"),
    (1001, "JAVA"),
    (1010, "TOMCAT"),
    (1030, "JETTY"),
    (1040, "JBOSS"),
    (1060, "WEBSPHERE"),
    (1070, "WEBLOGIC"),
    (1100, "THRIFT_SERVER"),
    (1120, "UNDERTOW"),
    (1220, "OPENTELEMETRY_SERVER"),
    (1310, "AKKA_HTTP_SERVER"),
    (1312, "PEKKO_HTTP_SERVER"),
    (1400, "NODE"),
    (1500, "PHP"),
    (1700, "PYTHON"),
    (1800, "GO"),
    (1999, "APACHE_DUBBO_PROVIDER"),
];
fn kind(code: i64) -> &'static str {
    const REGISTERED: &[(i64, &str)] = include!(concat!(env!("OUT_DIR"), "/types.rs"));
    TYPES
        .iter()
        .chain(REGISTERED)
        .find(|(n, _)| *n == code)
        .map_or("UNKNOWN", |t| t.1)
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
    let applications = db
        .read(move |c| {
            let mut stmt = c.prepare("SELECT DISTINCT application,coalesce(json_extract(payload,'$.application_service_type'),0)
             FROM spans WHERE (?1 IS NULL OR service=?1) AND NOT EXISTS(
                SELECT 1 FROM settings x WHERE x.kind='removed' AND x.key=spans.application AND x.service=spans.service AND CAST(x.data AS INTEGER)>=spans.start_ns/1000000)
             UNION SELECT json_extract(session,'$[1]'),coalesce(json_extract(payload,'$.service_type'),0)
             FROM metadata WHERE kind='agent' AND (?1 IS NULL OR json_extract(session,'$[0]')=?1)
             UNION SELECT DISTINCT json_extract(payload,'$.application'),0 FROM metrics m
             WHERE ?2 AND json_extract(payload,'$.kind') IS NOT NULL AND json_extract(payload,'$.application') IS NOT NULL AND (?1 IS NULL OR m.service=?1)
             AND NOT EXISTS(SELECT 1 FROM spans s WHERE s.application=json_extract(m.payload,'$.application') AND (?1 IS NULL OR s.service=?1))
             AND NOT EXISTS(SELECT 1 FROM metadata a WHERE a.kind='agent' AND json_extract(a.session,'$[1]')=json_extract(m.payload,'$.application')
               AND (?1 IS NULL OR json_extract(a.session,'$[0]')=?1)) ORDER BY 1,2")?;
            let rows = stmt.query_map(rusqlite::params![service,std::env::var("PINPOINT_DEMO").as_deref()==Ok("true")], |r| {
                let code: i64 = r.get(1)?;
                Ok(json!({"applicationName":r.get::<_,String>(0)?,"code":code,"serviceType":kind(code)}))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(unavailable)?;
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
mod alarm;
mod analytics;
mod inspector;
mod maps;
mod metrics;
mod realtime;
mod settings;
mod transaction;
type Params = BTreeMap<String, String>;
fn param<'a>(q: &'a Params, k: &str) -> Option<&'a str> {
    q.get(k).map(String::as_str).filter(|s| !s.is_empty())
}
fn period(q: &Params) -> Result<(i64, i64), StatusCode> {
    let parse = |k| {
        param(q, k)
            .and_then(timestamp)
            .ok_or(StatusCode::BAD_REQUEST)
    };
    let (from, to) = (parse("from")?, parse("to")?);
    if from < 0 || to <= from || to > i64::MAX / 1000000 || to - from > 42 * 86400000 {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok((from, to))
}
pub fn routes() -> Router<Db> {
    transaction::routes()
        .merge(inspector::routes())
        .merge(realtime::routes())
        .merge(metrics::routes())
        .merge(analytics::routes())
        .merge(settings::routes())
        .merge(alarm::routes())
        .route("/serverTime", get(time))
        .route("/api/filterServerMap", get(search))
        .route("/api/serverTime", get(time))
        .route("/api-public/serverTime", get(time))
        .route("/api/configuration", get(config))
        .route("/api/applications", get(applications))
        .route("/api/servermap/serverMap", get(search))
        .route("/api/servermap/serviceMap", get(search))
        .route("/api/serviceMap", get(search))
        .route("/api/servermap/filterServerMap", get(search))
        .route("/api/serverMap", get(search))
        .route("/api/histogram/statistics", get(search))
        .route("/api/statistics", get(search))
        .route("/api/histogram/statistics/links", get(search))
        .route("/api/statistics/links", get(search))
        .route("/api/getScatterData", get(search))
        .route("/api/heatmap/applicationData", get(search))
        .route("/api/getWas/histogram", get(search))
        .route("/api/getWas/histogramData", get(search))
        .route("/api/getWas/responseStatistics", get(search))
        .route("/api/getWas/serverHistogramData", get(search))
        .route("/api/getWas/:type/chart", get(search))
        .route("/api/getLink/histogramData", get(search))
        .route("/api/getLink/:type/chart", get(search))
        .route("/api/getLinkTimeHistogramData", get(search))
        .route("/api/servermap/getLinkTimeHistogramData", get(search))
        .route("/api/getResponseTimeHistogramData", get(search))
        .route("/api/servermap/getResponseTimeHistogramData", get(search))
        .route("/api/getApplicationStat/apdexScore/chart", get(search))
        .route("/api/getAgentStat/apdexScore/chart", get(search))
        .route(
            "/api/getResponseTimeHistogramDataV2",
            get(search).post(legacy_post),
        )
        .route(
            "/api/servermap/getResponseTimeHistogramDataV2",
            get(search).post(legacy_post),
        )
        .route(
            "/api/getNode/histogramData",
            axum::routing::post(legacy_post),
        )
        .route(
            "/api/getNode/serverHistogramData",
            axum::routing::post(legacy_post),
        )
        .route("/api/getNode/:type/chart", axum::routing::post(legacy_post))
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
    traces: Option<String>,
    #[serde(skip)]
    trace_view: bool,
    filter: Option<String>,
    #[serde(skip)]
    service: Option<String>,
    #[serde(default)]
    application_name: String,
    application: Option<String>,
    service_type_name: Option<String>,
    service_type_code: Option<i64>,
    from_application_name: Option<String>,
    from_service_type_code: Option<i64>,
    to_application_name: Option<String>,
    to_service_type_code: Option<i64>,
    agent_id: Option<String>,
    node_key: Option<String>,
    link_key: Option<String>,
    caller_range: Option<u8>,
    callee_range: Option<u8>,
    bidirectional: Option<bool>,
    use_statistics_agent_state: Option<bool>,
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
#[derive(Default)]
struct LinkStats {
    total: Stats,
    source: BTreeMap<String, Stats>,
    target: BTreeMap<String, Stats>,
}
impl LinkStats {
    fn view(&self, n: usize) -> Value {
        let mut result = self.total.view(n);
        for (prefix, agents) in [("source", &self.source), ("target", &self.target)] {
            for (id, stats) in agents {
                let mut view = stats.view(n);
                for (suffix, key) in [
                    ("Histogram", "histogram"),
                    ("TimeSeriesHistogram", "timeSeriesHistogram"),
                    ("ResponseStatistics", "responseStatistics"),
                ] {
                    result[format!("{prefix}{suffix}")][id] = view[key].take();
                }
            }
        }
        result
    }
}
impl Stats {
    fn slots(&self, n: usize) -> Vec<f64> {
        (0..n)
            .map(|i| {
                self.series
                    .get(&i)
                    .filter(|a| a[8] > 0)
                    .map_or(-1., |a| ((a[0] + a[1] / 2) * 1000 / a[8]) as f64 / 1000.)
            })
            .collect()
    }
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
        json!({"totalCount":total,"slowCount":slow,"errorCount":error,"hasAlert":error>0 && error as f64 / total as f64 >= 0.1,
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
    fn node_key(&self, key: &str) -> String {
        let code = self.info["serviceTypeCode"].as_i64().unwrap_or_default();
        if self.info["nodeCategory"] == "DATABASE" {
            format!(
                "{}^{}",
                self.info["applicationName"].as_str().unwrap(),
                kind(code)
            )
        } else {
            key.split_once('^')
                .map(|(_, tail)| tail)
                .filter(|tail| tail.contains('^'))
                .unwrap_or(key)
                .into()
        }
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
        v["nodeKey"] = json!(self.node_key(key));
        if self.info["nodeCategory"] != "SERVER" {
            for a in v["agents"].as_array_mut().unwrap() {
                a["name"] = Value::Null;
            }
        }
        v["apdexSlot"] = json!(self.stats.slots(n));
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

async fn legacy_post(
    state: State<Db>,
    uri: OriginalUri,
    headers: axum::http::HeaderMap,
    Query(params): Query<Params>,
    Json(mut body): Json<Value>,
) -> Api {
    if let Some(o) = body.as_object_mut() {
        for (key, value) in params {
            o.insert(key, json!(value));
        }
        for k in ["from", "to"] {
            if o.get(k).is_some_and(Value::is_number) {
                o[k] = json!(o[k].to_string());
            }
        }
    }
    let q = serde_json::from_value(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    search(state, uri, headers, Query(q)).await
}
async fn search(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    Query(mut q): Query<Search>,
) -> Api {
    if q.application_name.is_empty() {
        q.application_name = q.application.take().unwrap_or_default();
    }
    let bad = StatusCode::BAD_REQUEST;
    q.service = service_header(&headers)?;
    if uri.path().contains("/getLink") {
        if let (Some(src), Some(dst), Some(a), Some(b)) = (
            &q.from_application_name,
            &q.to_application_name,
            q.from_service_type_code,
            q.to_service_type_code,
        ) {
            q.link_key = Some(format!(
                "{src}^{}~{dst}^{}",
                kind(a),
                kind(b).trim_end_matches("_EXECUTE_QUERY")
            ));
        }
        let (source, _) = q
            .link_key
            .as_deref()
            .and_then(|k| k.split_once('~'))
            .ok_or(bad)?;
        let (app, ty) = source.rsplit_once('^').ok_or(bad)?;
        q.application_name = app.into();
        q.service_type_name = Some(ty.into());
    }
    let from = timestamp(&q.from).ok_or(bad)?;
    let to = timestamp(&q.to).ok_or(bad)?;
    if q.min_elapsed_time.unwrap_or(0) < 0
        || q.max_elapsed_time.unwrap_or(10000) > i32::MAX as i64
        || q.min_elapsed_time.unwrap_or(0) >= q.max_elapsed_time.unwrap_or(10000)
        || (q.application_name.trim().is_empty()
            && !(uri.path().ends_with("/serviceMap")
                && q.service.as_deref().is_some_and(|s| s != "DEFAULT")))
        || from < 0
        || to <= from
        || to > i64::MAX / 1000000
        || to - from > 172800000
    {
        return Err(bad);
    }
    let path = uri.path().to_string();
    if !path.ends_with("/links") && !path.contains("/getLink") {
        q.link_key = None;
    }
    if path.ends_with("/links") {
        if let Some(link) = &mut q.link_key {
            if link.ends_with("_EXECUTE_QUERY") {
                link.truncate(link.len() - "_EXECUTE_QUERY".len());
            }
        }
    }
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
    if path.ends_with("/filterServerMap") {
        let filters: Vec<Value> =
            serde_json::from_str(q.filter.as_deref().ok_or(bad)?).map_err(|_| bad)?;
        if filters.is_empty()
            || filters.len() > 16
            || !filters.iter().all(Value::is_object)
            || q.x_group_unit.unwrap_or(1) < 1
            || q.y_group_unit.unwrap_or(1) < 1
        {
            return Err(bad);
        }
        return db
            .read(move |c| maps::filtered(c, q, filters, from, to))
            .await
            .map(Json)
            .map_err(unavailable);
    }
    if path.ends_with("/serviceMap") {
        return db
            .read(move |c| maps::services(c, q, from, to))
            .await
            .map(Json)
            .map_err(unavailable);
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
    let details = q.trace_view || (q.filter.is_some() && path.ends_with("/serverMap"));
    let services = details || path.ends_with("/serviceMap");
    let link_query = path.contains("/getLink");
    let map = link_query || services || path.ends_with("/serverMap") || path.ends_with("/links");
    let target = q.node_key.as_deref().unwrap_or(&key);
    // TimeWindowDownSampler uses fixed minute bands.
    let step = 60000
        * match to - from {
            ..=3600000 => 1,
            3600001..=21600000 => 5,
            21600001..=43200000 => 10,
            43200001..=86400000 => 20,
            _ => 30,
        };
    let step = if path.ends_with("applicationData") {
        inspector::window(to - from, 10000)
    } else {
        step
    };
    let base = from / step * step;
    let times: Vec<_> = (base..=to).step_by(step as usize).collect();
    let n = times.len();
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut links: BTreeMap<(String, String), LinkStats> = BTreeMap::new();
    let time_column = if q.trace_view || path.ends_with("applicationData") {
        "s.start_ns/1000000"
    } else {
        "s.accepted_ms"
    };
    let trace_filter = if q.traces.is_some() {
        "s.trace_id IN (SELECT value FROM json_each(?5))"
    } else {
        "?5 IS NULL"
    };
    let mut stmt = c.prepare(&format!("SELECT s.application,s.service,coalesce(json_extract(s.payload,'$.application_service_type'),0),
            coalesce(json_extract(s.session,'$[2]'),s.application),{time_column},s.duration_ns/1000000,s.error,s.trace_id,
            p.application,coalesce(json_extract(p.payload,'$.application_service_type'),0),p.service,coalesce(json_extract(p.session,'$[2]'),p.application),
            CASE WHEN ?3 THEN s.payload END,s.parent_id,
            CASE WHEN ?3 THEN (SELECT json_group_array(json(payload)) FROM chunks WHERE trace_id=s.trace_id AND span_id=s.span_id) END
            FROM web_spans s LEFT JOIN spans p ON ?3 AND p.trace_id=s.trace_id AND p.span_id=s.parent_id
            WHERE {time_column} BETWEEN ?1 AND ?2 AND (?3 OR s.application=?4)
            AND {trace_filter} AND (?6 IS NULL OR s.service=?6) ORDER BY {time_column} DESC"))?;
    let mut rows = stmt.query(params![
        from,
        to,
        map,
        target.rsplit_once('^').map_or(target, |p| p.0),
        q.traces,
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
    let interval = ((max - min) / if min == 0 { 50 } else { 49 }).max(200);
    let mut complete = true;
    while let Some(r) = rows.next()? {
        let app: String = r.get(0)?;
        let svc: String = r.get(1)?;
        let code: i64 = r.get(2)?;
        let id = if services {
            format!("{svc}^{app}^{}", kind(code))
        } else {
            format!("{app}^{}", kind(code))
        };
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
            // The ordinary index has no trace IDs. Filtered dots carry the complete ID.
            let trace = if q.traces.is_some() {
                trace
            } else {
                "EMPTY^0^0".to_owned()
            };
            if let Some(seq) = trace
                .rsplit_once('^')
                .and_then(|(_, s)| s.parse::<i64>().ok())
            {
                let next = ids.len() + 1;
                let idx = *ids.entry((agent.clone(), trace.clone())).or_insert(next);
                metadata[idx.to_string()] = json!([agent, trace, 0]);
                dots.push(json!([t - from, ms, idx, seq, !error as u8, 0]));
            } else {
                let next = ids.len() + 1;
                let idx = *ids.entry((agent.clone(), String::new())).or_insert(next);
                metadata[idx.to_string()] = json!([agent, "", 0]);
                dots.push(json!([t - from, ms, idx, trace, !error as u8, 0]));
            }
            continue;
        }
        if path.ends_with("applicationData") {
            if ms >= min && ms < max {
                let y = ((ms - min) / interval) + i64::from(min > 0 && ms > min);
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
        node.agents
            .entry(agent.clone())
            .or_default()
            .add(x, ms, error);
        if map {
            let data: Value = serde_json::from_str(&r.get::<_, String>(12)?)?;
            let chunks: Vec<Value> = serde_json::from_str(&r.get::<_, String>(14)?)?;
            if r.get::<_, Option<String>>(13)?.is_none()
                && data["accept_event"].is_object()
                && data["accept_event"]["parent_info"].is_null()
            {
                let user = format!(
                    "{}_{}^USER",
                    id.trim_end_matches(&format!("^{}", kind(code))),
                    kind(code)
                );
                let node=nodes.entry(user.clone()).or_insert_with(||Node{info:json!({"applicationName":"USER","serviceName":svc,"serviceType":"USER","serviceTypeCode":2,"nodeCategory":"UNDEFINED"}),..Default::default()});
                node.stats.add(x, ms, error);
                let edge = links.entry((user, id.clone())).or_default();
                edge.total.add(x, ms, error);
                if details {
                    edge.source
                        .entry(agent.clone())
                        .or_default()
                        .add(x, ms, error);
                    edge.target
                        .entry(agent.clone())
                        .or_default()
                        .add(x, ms, error);
                }
            }
            for event in std::iter::once(&data)
                .chain(&chunks)
                .flat_map(|g| g["span_event"].as_array().into_iter().flatten())
            {
                let Some(msg) = event.pointer("/next_event/field/MessageEvent") else {
                    continue;
                };
                let Some(name) = msg["destination_id"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let ty = event["service_type"].as_i64().unwrap_or_default();
                if msg["next_span_id"]
                    .as_i64()
                    .is_some_and(|v| v != 0 && v != -1)
                    && c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM spans WHERE trace_id=? AND span_id=?)",
                        params![r.get::<_, String>(7)?, msg["next_span_id"].to_string()],
                        |row| row.get::<_, bool>(0),
                    )?
                {
                    continue;
                }
                let label = kind(ty).trim_end_matches("_EXECUTE_QUERY");
                let dest = if services {
                    format!("{svc}^{name}^{label}")
                } else {
                    format!("{name}^{label}")
                };
                let category = match ty {
                    2000..=2999 => "DATABASE",
                    8000..=8999 => "CACHE",
                    _ => "UNKNOWN",
                };
                let node=nodes.entry(dest.clone()).or_insert_with(||Node{info:json!({"applicationName":name,"serviceName":svc,"serviceType":label,"serviceTypeCode":ty,"nodeCategory":category}),..Default::default()});
                let elapsed = if details {
                    0
                } else {
                    event["end_elapsed"].as_i64().unwrap_or_default().max(0)
                };
                let failed = !event["exception_info"].is_null();
                node.stats.add(x, elapsed, failed);
                if let Some(host) = msg["end_point"].as_str().filter(|v| !v.is_empty()) {
                    node.agents
                        .entry(host.into())
                        .or_default()
                        .add(x, elapsed, failed);
                }
                let edge = links.entry((id.clone(), dest)).or_default();
                edge.total.add(x, elapsed, failed);
                if details {
                    if let Some(host) = msg["end_point"].as_str().filter(|v| !v.is_empty()) {
                        edge.target
                            .entry(host.into())
                            .or_default()
                            .add(x, elapsed, failed);
                    }
                }
                if q.link_key.is_some() || details {
                    edge.source
                        .entry(agent.clone())
                        .or_default()
                        .add(x, elapsed, failed);
                }
            }
        }
        if let Some(parent) = r.get::<_, Option<String>>(8)? {
            let source = if services {
                format!("{}^{parent}^{}", r.get::<_, String>(10)?, kind(r.get(9)?))
            } else {
                format!("{parent}^{}", kind(r.get(9)?))
            };
            let link = links.entry((source, id)).or_default();
            link.total.add(x, ms, error);
            if details || q.filter.is_some() || q.link_key.is_some() {
                link.source.entry(r.get(11)?).or_default().add(x, ms, error);
                link.target.entry(agent).or_default().add(x, ms, error);
            }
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
        let low = if min == 0 { interval } else { min };
        let buckets: Vec<_> = (low..max).step_by(interval as usize).chain([max]).collect();
        let columns: Vec<_> = times
            .iter()
            .enumerate()
            .map(|(x, t)| {
                let list: Vec<_> = buckets
                    .iter()
                    .enumerate()
                    .map(|(y, bound)| {
                        let [ok, err] = cells
                            .get(&x)
                            .and_then(|r| r.get(&(y as i64)))
                            .copied()
                            .unwrap_or_default();
                        json!({"row":y,"elapsedTime":bound,"successCount":ok,"failCount":err})
                    })
                    .collect();
                json!({"column":n-x-1,"timestamp":t,"cellDataList":list})
            })
            .collect();
        return Ok(
            json!({"size":{"width":n,"height":buckets.len()},"summary":{"totalSuccessCount":success,"totalFailCount":fail},"heatmapData":columns}),
        );
    }
    if map {
        if let Some(link) = &q.link_key {
            let mut summary = link
                .split_once('~')
                .and_then(|(a, b)| links.get(&(a.into(), b.into())))
                .map(|s| s.view(n))
                .unwrap_or_else(|| Stats::default().view(n));
            if link_query {
                if let Some(result) =
                    histograms::view(path, link, &Node::default(), &mut summary, &times, step)
                {
                    return Ok(result);
                }
            }
            summary.as_object_mut().unwrap().retain(|k, _| {
                matches!(
                    k.as_str(),
                    "histogram" | "responseStatistics" | "timeSeriesHistogram"
                )
            });
            if link_query {
                histograms::pairs(&mut summary["timeSeriesHistogram"], &times, false);
            }
            summary["key"] = json!(link);
            summary["timestamp"] = json!(times);
            return Ok(summary);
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
        if services || q.traces.is_some() {
            selected.extend(nodes.keys());
        }
        let data: Vec<_> = nodes
            .iter()
            .filter(|(k, _)| selected.contains(k))
            .map(|(k, v)| {
                let mut view = v.view(k, n);
                if q.filter.is_none() && !details {
                    view.as_object_mut().unwrap().remove("timeSeriesHistogram");
                    if view["nodeCategory"] == "SERVER" {
                        view["instanceErrorCount"] = json!(0);
                    }
                }
                if q.filter.is_some() || details {
                    add_agents(c, &mut view, v, n, q.service.as_deref())?;
                }
                if services {
                    view["serviceKey"] = view["key"].clone();
                    view["type"] = json!("app");
                }
                if details {
                    if q.trace_view || v.info["nodeCategory"] != "SERVER" {
                        host_groups(&mut view, c, q.service.as_deref())?;
                    } else if v.info["nodeCategory"] == "SERVER" {
                        statistics_state(&mut view);
                        for agent in view["agents"].as_array_mut().unwrap() {
                            agent["name"] = json!("");
                        }
                    }
                    if q.trace_view {
                        series_pairs(&mut view, &times);
                    }
                }
                Ok(view)
            })
            .collect::<anyhow::Result<_>>()?;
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
            let dest = if nodes[b].info["nodeCategory"] == "SERVER" {
                &nodes[b].info
            } else {
                &nodes[a].info
            };
            let mut edge = s.view(n);
            edge.as_object_mut().unwrap().remove("apdex");
            edge.as_object_mut().unwrap().extend(json!({"key":link,"linkKey":format!("{}~{}",nodes[a].node_key(a),nodes[b].node_key(b)),"serviceKey":format!("{}^{}~{}^{}",nodes[a].info["serviceName"].as_str().unwrap(),a,nodes[b].info["serviceName"].as_str().unwrap(),b),"from":a,"to":b,"sourceInfo":nodes[a].info,"targetInfo":nodes[b].info,
                    "filter":{"serviceName":dest["serviceName"],"applicationName":dest["applicationName"],"serviceTypeCode":dest["serviceTypeCode"],"serviceTypeName":dest["serviceType"]}}).as_object().unwrap().clone());
            for (name, k) in [("fromAgents", a), ("toAgents", b)] {
                if nodes[k].info["nodeCategory"] != "SERVER" {
                    continue;
                }
                edge[name] = json!(nodes[k]
                    .agents
                    .keys()
                    .map(|id| json!({"id":id,"name":if details && !q.trace_view {""}else{id}}))
                    .collect::<Vec<_>>());
            }
            if q.filter.is_none() && !details {
                edge.as_object_mut().unwrap().remove("timeSeriesHistogram");
            }
            if nodes[a].info["serviceType"] == "USER" {
                edge["sourceInfo"]["applicationName"] = json!(a.rsplit('^').nth(1).unwrap_or(a));
            }
            if services {
                edge["serviceKey"] = json!(link);
                edge["type"] = json!("app");
            }
            if details {
                if q.trace_view {
                    series_pairs(&mut edge, &times);
                }
                edge.as_object_mut()
                    .unwrap()
                    .remove("targetTimeSeriesHistogram");
            }
            edges.push(edge);
        }
        edges.sort_by_key(|e| e["sourceInfo"]["serviceType"] != "USER");
        let from = base;
        let to = *times.last().unwrap();
        let fmt = date;
        let mut data = json!({"applicationMapData":{"nodeDataArray":data,"linkDataArray":edges,"range":{"from":from,"to":to,"fromDateTime":fmt(from),"toDateTime":fmt(to)}}});
        if !q.trace_view {
            data["applicationMapData"]["timestamp"] = json!(times);
        }
        return Ok(data);
    }
    let node = nodes.remove(target).unwrap_or_default();
    let mut v = node.stats.view(n);
    if path.ends_with("getApdexScore") {
        return Ok(v["apdex"].take());
    }
    add_agents(c, &mut v, &node, n, q.service.as_deref())?;
    if path.ends_with("/getResponseTimeHistogramDataV2")
        && q.use_statistics_agent_state.unwrap_or(true)
    {
        statistics_state(&mut v);
    }
    if path.ends_with("/serverHistogramData") {
        host_groups(&mut v, c, q.service.as_deref())?;
    }
    if let Some(view) = histograms::view(path, target, &node, &mut v, &times, step) {
        return Ok(view);
    }
    for field in ["apdex", "totalCount", "errorCount", "slowCount", "hasAlert"] {
        v.as_object_mut().unwrap().remove(field);
    }
    if !path.ends_with("getResponseTimeHistogramDataV2") {
        host_groups(&mut v, c, q.service.as_deref())?;
    }
    v["timestamp"] = json!(times);
    v["currentServerTime"] = json!(now());
    v["instanceCount"] = json!(node.agents.len());
    v["instanceErrorCount"] = json!(node.error_count());
    Ok(v)
}
fn statistics_state(v: &mut Value) {
    for (id, server) in v["serverList"].as_object_mut().unwrap() {
        let instance = &mut server["instanceList"][id.as_str()];
        instance["agentName"] = json!("");
        instance["status"] = json!({"code":-1,"desc":"Unknown"});
    }
}
fn series_pairs(v: &mut Value, times: &[i64]) {
    histograms::pairs(&mut v["timeSeriesHistogram"], times, false);
    for field in [
        "agentTimeSeriesHistogram",
        "sourceTimeSeriesHistogram",
        "targetTimeSeriesHistogram",
    ] {
        if let Some(groups) = v.get_mut(field).and_then(Value::as_object_mut) {
            for series in groups.values_mut() {
                histograms::pairs(series, times, false);
            }
        }
    }
}
fn host_groups(
    v: &mut Value,
    c: &rusqlite::Connection,
    service: Option<&str>,
) -> anyhow::Result<()> {
    let agents = inspector::registry(c, &Params::new(), service)?;
    let mut hosts = json!({});
    if let Some(entries) = v["serverList"].as_object() {
        for (key, value) in entries {
            let host = agents
                .iter()
                .find(|a| a["agentId"] == *key)
                .and_then(|a| a["hostName"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| key.rsplit_once(':').map_or(key.as_str(), |p| p.0));
            if hosts[host].is_null() {
                hosts[host] = value.clone();
                hosts[host]["name"] = json!(host);
            }
            hosts[host]["instanceList"][key] = value["instanceList"][key].clone();
        }
    }
    v["serverList"] = hosts;
    Ok(())
}
fn add_agents(
    c: &rusqlite::Connection,
    v: &mut Value,
    node: &Node,
    n: usize,
    service: Option<&str>,
) -> anyhow::Result<()> {
    let mut params = Params::new();
    if let Some(app) = node.info["applicationName"].as_str() {
        params.insert("applicationName".into(), app.into());
    }
    let registry = inspector::registry(c, &params, service)?;
    for field in [
        "agentHistogram",
        "agentResponseStatistics",
        "agentTimeSeriesHistogram",
        "serverList",
    ] {
        v[field] = json!({});
    }
    for (id, stats) in &node.agents {
        let mut a = stats.view(n);
        v["agentHistogram"][id] = a["histogram"].take();
        v["agentResponseStatistics"][id] = a["responseStatistics"].take();
        v["agentTimeSeriesHistogram"][id] = a["timeSeriesHistogram"].take();
        let agent = registry.iter().find(|a| a["agentId"] == *id);
        let status = agent
            .map(|a| a["state"].clone())
            .unwrap_or_else(|| json!({"code":-1,"desc":"Unknown"}));
        v["serverList"][id] = json!({"name":id,"status":null,"linkList":[],
            "instanceList":{(id.clone()):{"name":id,"agentName":agent.map(|a| &a["agentName"]),"hasInspector":agent.is_some(),
                "serviceType":kind(node.info["serviceTypeCode"].as_i64().unwrap_or_default()),"status":status}}});
    }
    Ok(())
}
pub use alarm::start_monitor;

#[cfg(test)]
pub(crate) use alarm::check_due;
