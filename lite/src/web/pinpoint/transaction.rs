use super::*;
use axum::{routing::post, Form};
use rusqlite::{Connection, Row};

pub fn routes() -> Router<Db> {
    Router::new()
        .route("/api/heatmap/drag", get(drag))
        .route("/api/transactionmetadata", post(metadata_form))
        .route("/api/transaction/transaction/metadata", get(metadata))
        .route(
            "/api/transaction/transaction/traceServerMap",
            get(trace_map),
        )
        .route(
            "/api/transaction/transaction/traceServerMap/link",
            get(trace_map),
        )
        .route("/api/transaction/metadata", get(metadata))
        .route("/api/transaction/trace", get(detail))
        .route("/api/trace/link", get(detail))
        .route("/api/traceViewerData/link", get(detail))
        .route("/api/trace", get(detail))
        .route("/api/transaction/traceViewerData", get(detail))
        .route("/api/traceViewerData", get(detail))
        .route("/api/transaction/traceServerMap", get(trace_map))
        .route("/api/transaction/traceServerMap/link", get(trace_map))
        .route("/api/transaction/traceViewerData/link", get(detail))
        .route("/api/transaction/trace/link", get(detail))
        // This unused React constant has no controller in v4.0.1.
        .route(
            "/api/transaction/traceCallTree",
            get(|| async { StatusCode::NOT_FOUND }),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Trace {
    link_trace_id: Option<String>,
    link_span_id: Option<String>,
    trace_id: String,
    span_id: Option<String>,
    agent_id: Option<String>,
    focus_timestamp: Option<i64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Drag {
    #[serde(skip)]
    service: Option<String>,
    application: String,
    service_type_name: Option<String>,
    service_type_code: Option<i64>,
    x1: i64,
    x2: i64,
    y1: i64,
    y2: i64,
    agent_id: Option<String>,
    dot_status: Option<bool>,
    limit: Option<usize>,
}

const FIELDS: &str = "SELECT trace_id,span_id,name,application,start_ns/1000000,duration_ns/1000000,error,
    json_extract(session,'$[2]'),json_extract(payload,'$.accept_event.end_point'),
    json_extract(payload,'$.accept_event.remote_addr'),coalesce(json_extract(payload,'$.application_service_type'),0),accepted_ms FROM web_spans ";
fn entry(r: &Row) -> rusqlite::Result<Value> {
    let t: i64 = r.get(4)?;
    Ok(
        json!({"traceId":r.get::<_,String>(0)?,"spanId":r.get::<_,String>(1)?,
        "application":r.get::<_,String>(2)?,"applicationName":r.get::<_,String>(3)?,"startTime":t,
        "collectorAcceptTime":r.get::<_,i64>(11)?,"elapsed":r.get::<_,i64>(5)?,"exception":r.get::<_,i64>(6)?,
        "agentId":r.get::<_,Option<String>>(7)?,"agentName":r.get::<_,Option<String>>(7)?,"endpoint":r.get::<_,Option<String>>(8)?,
        "remoteAddr":r.get::<_,Option<String>>(9)?,"serviceType":kind(r.get(10)?)}),
    )
}
async fn drag(
    State(db): State<Db>,
    headers: axum::http::HeaderMap,
    Query(mut d): Query<Drag>,
) -> Api {
    d.service = service_header(&headers)?;
    let (from, to) = (d.x1.min(d.x2), d.x2.max(d.x1));
    let limit = d.limit.unwrap_or(50).min(10000);
    if from < 0 || to > i64::MAX / 1000000 || limit == 0 || d.application.trim().is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    db.read(move |c| drag_rows(c, &d, from, to, limit))
        .await
        .map(Json)
        .map_err(unavailable)
}
fn drag_rows(c: &Connection, d: &Drag, from: i64, to: i64, limit: usize) -> anyhow::Result<Value> {
    let mut stmt = c.prepare(&format!(
        "{FIELDS} WHERE application=?1 AND accepted_ms BETWEEN ?2 AND ?3
            AND duration_ns/1000000 BETWEEN ?4 AND ?5 AND (?6 IS NULL OR json_extract(session,'$[2]')=?6)
            AND (?7 IS NULL OR error!=?7) AND (?8 IS NULL OR service=?8) ORDER BY accepted_ms DESC"
    ))?;
    let rows = stmt.query_map(
        params![
            d.application,
            from,
            to,
            d.y1.min(d.y2),
            d.y1.max(d.y2),
            d.agent_id,
            d.dot_status,
            d.service
        ],
        entry,
    )?;
    let mut list = vec![];
    let ty = d
        .service_type_name
        .as_deref()
        .or_else(|| d.service_type_code.map(kind));
    for row in rows {
        let mut v = row?;
        if ty.is_some_and(|t| v["serviceType"] != t) {
            continue;
        }
        v.as_object_mut().unwrap().remove("applicationName");
        v.as_object_mut().unwrap().remove("serviceType");
        list.push(v);
        if list.len() == limit {
            break;
        }
    }
    let oldest = list
        .last()
        .and_then(|v| v["collectorAcceptTime"].as_i64())
        .unwrap_or(from);
    Ok(
        json!({"complete":list.len()<limit,"resultFrom":if list.len()<limit {from}else{oldest},"metadata":list}),
    )
}
fn lookup(c: &Connection, id: &str, span: Option<&str>) -> anyhow::Result<Vec<Value>> {
    let mut stmt = c.prepare_cached(&format!(
        "{FIELDS} WHERE trace_id=?1 AND (?2 IS NULL OR span_id=?2) ORDER BY start_ns"
    ))?;
    let rows = stmt.query_map(params![id, span], entry)?;
    Ok(rows.collect::<Result<_, _>>()?)
}
async fn metadata(State(db): State<Db>, Query(q): Query<Trace>) -> Api {
    db.read(move |c| {
        let rows = lookup(c, &q.trace_id, q.span_id.as_deref())?;
        Ok(json!({"metadata":rows,"complete":true,"resultFrom":0}))
    })
    .await
    .map(Json)
    .map_err(unavailable)
}
async fn metadata_form(State(db): State<Db>, Form(f): Form<BTreeMap<String, String>>) -> Api {
    let mut hints = vec![];
    for i in 0..10000 {
        let (Some(id), Some(t), Some(ms)) = (
            f.get(&format!("I{i}")),
            f.get(&format!("T{i}")),
            f.get(&format!("R{i}")),
        ) else {
            break;
        };
        let number = |s: &String| s.parse::<i64>().map_err(|_| StatusCode::BAD_REQUEST);
        // Filtered scatter always composes a Pinpoint ID, even for a raw OTLP trace.
        let id = id
            .strip_prefix("^0^")
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or(id);
        // The stock filter-map client appends ^0^sequence to the full native ID.
        let id = id
            .rsplit_once("^0^")
            .filter(|(trace, seq)| {
                trace.matches('^').count() == 2
                    && trace
                        .rsplit_once('^')
                        .is_some_and(|(_, n)| n == *seq && n.parse::<i64>().is_ok())
            })
            .map_or(id, |(trace, _)| trace);
        hints.push((id.to_owned(), number(t)?, number(ms)?));
    }
    db.read(move |c| {
        let mut rows = vec![];
        for (id, t, ms) in hints {
            let values = lookup(c, &id, None)?;
            if let Some(v) = values.into_iter().find(|v| {
                v["collectorAcceptTime"] == t
                    && v["elapsed"] == ms
                    && f.get("ApplicationName")
                        .is_none_or(|a| v["applicationName"] == *a)
            }) {
                rows.push(v)
            }
        }
        Ok(json!({"metadata":rows}))
    })
    .await
    .map(Json)
    .map_err(unavailable)
}
async fn trace_map(State(db): State<Db>, Query(q): Query<Trace>) -> Api {
    db.read(move |c| {
        let mut rows = lookup(c, &q.trace_id, None)?;
        let mut ids = vec![&q.trace_id];
        if let Some(link) = q.link_trace_id.as_ref().filter(|id| *id != &q.trace_id) {
            ids.push(link);
            rows.extend(lookup(c, link, None)?);
            rows.sort_by_key(|v| v["startTime"].as_i64());
        }
        let Some(first) = rows.first() else {
            return Ok(None);
        };
        let from = first["startTime"].as_i64().unwrap();
        let to = rows.last().unwrap()["startTime"]
            .as_i64()
            .unwrap()
            .saturating_add(1);
        anyhow::ensure!(from >= 0 && to <= i64::MAX / 1_000_000);
        let key = format!(
            "{}^{}",
            first["applicationName"].as_str().unwrap(),
            first["serviceType"].as_str().unwrap()
        );
        let search = Search {
            traces: Some(json!(ids).to_string()),
            trace_view: true,
            bidirectional: Some(true),
            callee_range: Some(255),
            ..Default::default()
        };
        let mut map = query_range(c, &search, "/serverMap", key, from, to)?;
        map["transactionId"] = json!(q.trace_id);
        map["spanId"] = json!(q
            .span_id
            .as_deref()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(-1));
        Ok(Some(map))
    })
    .await
    .map_err(unavailable)?
    .map(Json)
    .ok_or(StatusCode::NOT_FOUND)
}

const COLUMNS:&str="begin end excludeFromTimeline applicationName tab id parentId isMethod hasChild title arguments executeTime gap elapsedTime barWidth executionMilliseconds simpleClassName methodType apiType agent hasException isAuthorized agentName lineNumber location applicationServiceType errorKey serviceName gapNanos elapsedTimeNanos executionNanos beginOffsetNanos endOffsetNanos";
struct Frame<'a> {
    span: &'a Value,
    lane: Option<(i64, i64)>,
    parent: Option<usize>,
    title: String,
    start: i64,
    end: i64,
    class: String,
    data: &'a Value,
}
impl Frame<'_> {
    fn exception(&self) -> Option<&str> {
        (!self.data["exception_info"].is_null())
            .then(|| simple(self.data["exceptionClass"].as_str().unwrap_or("Exception")))
    }
    fn details(&self) -> impl Iterator<Item = (&str, &str)> {
        self.data["details"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| Some((row[0].as_str()?, row[1].as_str()?)))
            .chain(
                [("REMOTE_ADDRESS", "remote_addr"), ("ENDPOINT", "end_point")]
                    .into_iter()
                    .filter_map(|(name, key)| {
                        self.data["accept_event"][key]
                            .as_str()
                            .filter(|v| !v.is_empty())
                            .map(|v| (name, v))
                    }),
            )
    }
    fn api_type(&self) -> String {
        if self.lane.is_some() && self.data["depth"] == 1 {
            return "ASYNC".into();
        }
        let code = millis(&self.data["service_type"]);
        if code == 0 {
            return String::new();
        }
        let name = kind(code).trim_end_matches("_EXECUTE_QUERY");
        if let Some(dest) = self
            .data
            .pointer("/next_event/field/MessageEvent/destination_id")
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())
        {
            format!("{name}({dest})")
        } else {
            name.into()
        }
    }
}
fn record_ids(frames: &[Frame], children: &[Vec<usize>]) -> Vec<usize> {
    let mut ids = vec![0; frames.len()];
    let mut stack = children[0].clone();
    stack.reverse();
    let mut next = 1;
    while let Some(i) = stack.pop() {
        ids[i] = next;
        next += 1 + usize::from(frames[i].exception().is_some()) + frames[i].details().count();
        stack.extend(children[i + 1].iter().rev());
    }
    ids
}
fn millis(v: &Value) -> i64 {
    v.as_f64().unwrap_or(0.) as i64
}
fn simple(qualified: &str) -> &str {
    qualified.rsplit('.').next().unwrap_or_default()
}
fn frames(spans: &[Value]) -> Vec<Frame<'_>> {
    let mut frames = vec![];
    let mut ids = BTreeMap::new();
    let mut calls = BTreeMap::new();
    for s in spans {
        let root = frames.len();
        ids.insert(s["id"].as_str().unwrap(), root);
        let start = millis(&s["start"]);
        frames.push(Frame {
            span: s,
            parent: None,
            lane: None,
            title: s["name"].as_str().unwrap_or("").into(),
            start,
            end: start.saturating_add(millis(&s["duration"])),
            class: String::new(),
            data: &s["data"],
        });
        // Decode time deltas per packet, then align chunks by the agent's sequence.
        let mut events = Vec::new();
        for group in std::iter::once(&s["data"]).chain(s["chunks"].as_array().into_iter().flatten())
        {
            let mut t = group["key_time"]
                .as_i64()
                .filter(|t| *t > 0)
                .unwrap_or(start);
            let lane = group["local_async_id"]["async_id"]
                .as_i64()
                .map(|id| (id, millis(&group["local_async_id"]["sequence"])));
            let mut depth = 0;
            for event in group["span_event"].as_array().into_iter().flatten() {
                t = t.saturating_add(millis(&event["start_elapsed"]));
                if let Some(d) = event["depth"].as_i64().filter(|d| *d != 0) {
                    depth = d;
                }
                events.push((lane, millis(&event["sequence"]), t, depth, event));
            }
        }
        events.sort_by_key(|&(lane, seq, t, _, _)| (lane, seq, t));
        let mut stack: Vec<(i64, usize)> = vec![];
        let mut previous = None;
        let mut origins = BTreeMap::new();
        let mut pending = vec![];
        for (lane, _, t, depth, event) in events {
            if lane != previous {
                stack.clear();
                previous = lane;
            }
            while stack.last().is_some_and(|(d, _)| *d >= depth) {
                stack.pop();
            }
            let parent = stack.last().map_or(root, |x| x.1);
            let index = frames.len();
            if parent == root {
                if let Some((id, _)) = lane {
                    pending.push((index, id));
                }
            }
            if let Some(id) = event["async_event"].as_i64().filter(|id| *id > 0) {
                origins.insert(id, index);
            }
            if let Some(next) = event
                .pointer("/next_event/field/MessageEvent/next_span_id")
                .and_then(Value::as_i64)
                .filter(|id| *id != -1)
            {
                calls.insert((s["id"].as_str().unwrap(), next.to_string()), index);
            }
            stack.push((depth, index));
            let title = event["method"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("API {}", event["api_id"]));
            frames.push(Frame {
                span: s,
                parent: Some(parent),
                lane,
                title,
                start: t,
                end: t.saturating_add(millis(&event["end_elapsed"]).max(0)),
                class: String::new(),
                data: event,
            });
        }
        for (index, id) in pending {
            if let Some(&parent) = origins.get(&id) {
                if frames[parent].lane != frames[index].lane {
                    frames[index].parent = Some(parent);
                }
            }
        }
    }
    for f in &mut frames {
        if f.parent.is_none() {
            f.parent = f.span["parent"].as_str().and_then(|id| {
                calls
                    .get(&(id, f.span["id"].as_str()?.to_owned()))
                    .or_else(|| ids.get(id))
                    .copied()
            });
        }
    }
    for f in &mut frames {
        if let Some(method) = f.data["method"].as_str() {
            f.title = method.into();
            if f.data["apiMeta"]["type"] == 0 {
                if let Some((path, args)) = method.split_once('(') {
                    if let Some((class, name)) = path.rsplit_once('.') {
                        f.class = simple(class).into();
                        let params = args
                            .trim_end_matches(')')
                            .split(',')
                            .map(|v| simple(v.trim()))
                            .collect::<Vec<_>>()
                            .join(", ");
                        f.title = format!("{name}({params})");
                    }
                }
            }
        } else if f.data["api_id"].is_number()
            && (f.title.starts_with("API ") || f.data["accept_event"]["rpc"] == f.title)
        {
            f.title = "API-METADATA-NOT-FOUND".into();
        }
    }
    frames
}
fn children(frames: &[Frame]) -> Vec<Vec<usize>> {
    let mut children = vec![vec![]; frames.len() + 1];
    for (i, f) in frames.iter().enumerate() {
        children[f.parent.map_or(0, |p| p + 1)].push(i);
    }
    for list in &mut children {
        list.sort_by_key(|&i| frames[i].start);
    }
    children
}
fn tree(spans: &[Value], q: &Trace) -> Value {
    let frames = frames(spans);
    let start = frames.iter().map(|f| f.start).min().unwrap();
    let end = frames.iter().map(|f| f.end).max().unwrap();
    let children = children(&frames);
    let ids = record_ids(&frames, &children);
    let mut focus = 0;
    for (i, f) in frames.iter().enumerate() {
        if !std::ptr::eq(f.data, &f.span["data"]) {
            continue;
        }
        if q.span_id.as_ref().is_some_and(|id| f.span["id"] == *id)
            || (q.span_id.is_none()
                && q.agent_id.as_ref().is_some_and(|id| f.span["agent"] == *id)
                && q.focus_timestamp
                    .is_none_or(|t| millis(&f.span["start"]) == t))
        {
            focus = i;
        }
    }
    let mut stack: Vec<_> = children[0].iter().rev().map(|&i| (i, 0usize)).collect();
    let mut rows = vec![];
    let mut index = json!({});
    for (i, k) in COLUMNS.split_whitespace().enumerate() {
        index[k] = json!(i);
    }
    let ns = |ms: i64| ms.saturating_mul(1000000);
    let mut last = start;
    while let Some((i, depth)) = stack.pop() {
        let f = &frames[i];
        let s = f.span;
        let elapsed = f.end.saturating_sub(f.start);
        let mut own = elapsed;
        let mut covered = f.start;
        for &j in &children[i + 1] {
            let child = &frames[j];
            if child.lane != f.lane || !std::ptr::eq(child.span, f.span) {
                continue;
            }
            own -= f
                .end
                .min(child.end)
                .saturating_sub(covered.max(child.start))
                .max(0);
            covered = covered.max(child.end);
        }
        let gap = f.start.saturating_sub(last);
        last = f.start;
        let agent = s["agent"]
            .as_str()
            .unwrap_or_else(|| s["application"].as_str().unwrap_or(""));
        let args = f.data["accept_event"]["rpc"].as_str().unwrap_or("");
        let execute = DateTime::from_timestamp_millis(f.start)
            .map(|dt| dt.format("%H:%M:%S %3f").to_string())
            .unwrap_or_default();
        rows.push(json!([
            f.start,
            f.end,
            false,
            s["application"],
            depth,
            ids[i],
            f.parent.map(|p| ids[p]),
            true,
            !children[i + 1].is_empty(),
            f.title,
            args,
            execute,
            gap,
            elapsed,
            0,
            own,
            f.class,
            millis(&f.data["apiMeta"]["type"]),
            f.api_type(),
            agent,
            false,
            true,
            agent,
            millis(&f.data["apiMeta"]["line"]),
            f.data["apiMeta"]["location"].as_str().unwrap_or(""),
            "",
            null,
            s["service"],
            ns(gap),
            ns(elapsed),
            ns(own),
            ns(f.start.saturating_sub(start)),
            ns(f.end.saturating_sub(start))
        ]));
        let mut detail_id = ids[i] + 1;
        if let Some(name) = f.exception() {
            rows.push(json!([
                f.start,
                f.end,
                false,
                s["application"],
                depth + 1,
                detail_id,
                ids[i],
                false,
                false,
                name,
                f.data["exception_info"]["string_value"]
                    .as_str()
                    .unwrap_or(""),
                "",
                null,
                null,
                null,
                null,
                "",
                0,
                "",
                agent,
                !std::ptr::eq(f.data, &s["data"]),
                true,
                null,
                0,
                "",
                kind(millis(&s["data"]["application_service_type"])),
                null,
                s["service"],
                null,
                null,
                null,
                null,
                null
            ]));
            detail_id += 1;
        }
        for (offset, (name, value)) in f.details().enumerate() {
            rows.push(json!([
                0,
                0,
                false,
                null,
                depth + 1,
                detail_id + offset,
                ids[i],
                false,
                false,
                name,
                value,
                "",
                null,
                null,
                null,
                null,
                "",
                0,
                "",
                null,
                false,
                true,
                null,
                0,
                "",
                "",
                null,
                null,
                null,
                null,
                null,
                null,
                null
            ]));
        }
        stack.extend(children[i + 1].iter().rev().map(|&j| (j, depth + 1)));
    }
    let s = frames[focus].span;
    json!({"transactionId":q.trace_id,"spanId":s["id"].as_str().and_then(|id|id.parse::<i64>().ok()).unwrap_or(-1),
        "agentId":s["agent"],"agentName":s["agent"],"applicationName":s["application"],"serviceName":s["service"],
        "serviceType":kind(millis(&s["data"]["application_service_type"])),"uri":s["name"],
        "completeState":if ids.iter().all(|v|*v!=0) && children[0].len()==1 && frames[children[0][0]].span["parent"].is_null(){"Complete"}else{"Progress"},
        "callStackStart":start,"callStackEnd":end,"callTreeTimelineEnd":end,"callTreeTimelineDurationNanos":ns(end.saturating_sub(start)),
        "focusCallStackId":ids[focus],"callStackIndex":index,"callStack":rows,"loggingTransactionInfo":false,
        "logLinkEnable":false,"logButtonName":"","disableButtonMessage":"","logPageUrl":""})
}
fn flame(spans: &[Value], q: &Trace) -> Value {
    let frames = frames(spans);
    let children = children(&frames);
    let ids = record_ids(&frames, &children);
    let focus = spans
        .iter()
        .find(|s| q.span_id.as_ref().is_some_and(|id| s["id"] == *id))
        .unwrap_or(&spans[0]);
    let blank = frames
        .iter()
        .map(|f| f.end)
        .max()
        .unwrap()
        .saturating_sub(frames.iter().map(|f| f.start).min().unwrap())
        / 100;
    let mut ranges: Vec<(i64, i64)> = vec![];
    let mut stack: Vec<_> = children[0]
        .iter()
        .rev()
        .map(|&i| (i, None::<usize>))
        .collect();
    let mut events: Vec<Value> = vec![];
    let mut previous = "";
    let mut arrow = 0;
    let mut tid = 0;
    while let Some((i, parent)) = stack.pop() {
        let f = &frames[i];
        if f.end <= f.start {
            stack.extend(children[i + 1].iter().rev().map(|&j| (j, parent)));
            continue;
        }
        let app = f.span["application"].as_str().unwrap_or("");
        let split = f
            .parent
            .is_some_and(|p| frames[p].lane != f.lane || frames[p].span["application"] != app);
        if split && parent.is_some() {
            tid = (tid..ranges.len())
                .find(|&t| {
                    f.end.saturating_add(blank) < ranges[t].0
                        || ranges[t].1.saturating_add(blank) < f.start
                })
                .unwrap_or(ranges.len());
        } else if let Some(p) = parent {
            tid = events[p]["tid"].as_u64().unwrap() as usize;
        }
        if tid == ranges.len() {
            ranges.push((f.start, f.end));
        }
        ranges[tid] = (ranges[tid].0.min(f.start), ranges[tid].1.max(f.end));
        let name = if previous != app {
            format!("[{app}] {}", f.title)
        } else {
            f.title.clone()
        };
        previous = app;
        let event = json!({"cat":"Trace","tid":tid,"pid":"","id":"","ph":"X","s":"p",
            "name":name,"cname":if f.span["application"]==focus["application"]{""}else{"grey"},
            "ts":f.start.saturating_mul(1000),"dur":f.end.saturating_sub(f.start).saturating_mul(1000),
            "args":{"id":ids[i].to_string(),"parentId":f.parent.map_or(0,|p|ids[p]).to_string(),"API Type":f.api_type(),"Application Name":app}});
        if let Some(p) = parent.filter(|_| split) {
            for (mut flow, phase) in [(events[p].clone(), "s"), (event.clone(), "f")] {
                flow["name"] = json!("Async Trace");
                flow["cname"] = json!("");
                flow["id"] = json!(arrow.to_string());
                flow["ts"] = event["ts"].clone();
                flow["ph"] = json!(phase);
                events.push(flow);
            }
            arrow += 1;
        }
        stack.extend(
            children[i + 1]
                .iter()
                .rev()
                .map(|&j| (j, Some(events.len()))),
        );
        events.push(event);
        if let Some(name) = f.exception() {
            let mut exception = events.last().unwrap().clone();
            exception["name"] = json!(name);
            exception["args"]["id"] = json!((ids[i] + 1).to_string());
            exception["args"]["parentId"] = json!(ids[i].to_string());
            exception["args"]["API Type"] = json!("");
            events.push(exception);
        }
    }
    json!({"traceEvents":events})
}
async fn detail(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    Query(mut q): Query<Trace>,
) -> Api {
    if q.trace_id.trim().is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let result = db
        .read(move |c| {
            let mut data = query::trace(c, q.trace_id.clone())?;
            if let (Some(link), Some(focus)) = (&q.link_trace_id, &q.link_span_id) {
                if link != &q.trace_id {
                    let downstream = query::trace(c, link.clone())?;
                    let parent = q.span_id.clone();
                    for mut s in downstream["spans"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .cloned()
                    {
                        if s["parent"].is_null() {
                            s["parent"] = json!(parent);
                        }
                        data["spans"].as_array_mut().unwrap().push(s);
                    }
                    q.span_id = Some(focus.clone());
                }
            }
            Ok(data["spans"].as_array().filter(|s| !s.is_empty()).map(|s| {
                if uri.path().contains("/traceViewerData") {
                    flame(s, &q)
                } else {
                    tree(s, &q)
                }
            }))
        })
        .await
        .map_err(unavailable)?;
    result.map(Json).ok_or(StatusCode::NOT_FOUND)
}
