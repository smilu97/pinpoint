use super::*;
use rusqlite::{Connection, OptionalExtension};
use std::collections::BTreeSet;
pub fn routes() -> Router<Db> {
    Router::new()
        .route("/api/systemMetric/hostGroup", get(hosts))
        .route("/api/systemMetric/hostGroup/host", get(hosts))
        .route(
            "/api/systemMetric/hostGroup/host/collectedMetricInfoV2",
            get(hosts),
        )
        .route("/api/systemMetric/hostGroup/host/collectedTags", get(hosts))
        .route(
            "/api/systemMetric/hostGroup/host/collectedMetricData",
            get(hosts),
        )
        .route("/api/otlp/metricGroups", get(properties))
        .route("/api/otlp/metrics", get(properties))
        .route("/api/otlp/tags", get(properties))
        .route("/api/otlp/chart", get(old_chart))
        .route("/api/otlp/metricDef/property", get(properties))
        .route(
            "/api/otlp/metricDef/userDefined",
            get(definitions).patch(save),
        )
        .route("/api/otlp/metricData", get(data_get).post(data_post))
}
const HOST_FIELDS: [(&str, &str, &str); 5] = [
    ("System CPU", "/cpu_load/system_cpu_load", "percent"),
    ("Process CPU", "/cpu_load/jvm_cpu_load", "percent"),
    ("Heap", "/gc/jvm_memory_heap_used", "byte"),
    ("Threads", "/total_thread/total_thread_count", "count"),
    (
        "File descriptors",
        "/file_descriptor/open_file_descriptor_count",
        "count",
    ),
];
async fn hosts(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    Query(q): Query<Params>,
) -> Api {
    let path = uri.path().to_owned();
    let range = if path.ends_with("MetricData") {
        Some(period(&q)?)
    } else {
        None
    };
    if !path.ends_with("hostGroup") && param(&q, "hostGroupName").is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    db.read(move |c| {
        let group = param(&q, "hostGroupName");
        let host=param(&q,"hostName");
        let mut st=c.prepare("SELECT DISTINCT service,json_extract(payload,'$.host'),name,json_extract(payload,'$.tags') FROM metrics WHERE json_extract(payload,'$.telegraf')=1 AND (?1 IS NULL OR service=?1) AND (?2 IS NULL OR json_extract(payload,'$.host')=?2)")?;
        let mut rows=st.query(params![group,host])?;
        let mut names=BTreeSet::new();
        let mut fields=BTreeMap::new();
        let mut tags=BTreeSet::new();
        while let Some(row)=rows.next()?{
            names.insert(row.get::<_,String>(if group.is_none(){0}else{1})?);
            let name:String=row.get(2)?;
            let tag:String=row.get(3)?;
            if param(&q,"metricDefinitionId")==Some(&name){tags.insert(tag.clone());}
            fields.insert(name,!tag.is_empty());
        }
        let agents = super::inspector::registry(c, &Params::new(), group)?;
        let field = if path.ends_with("hostGroup") { "serviceName" } else { "hostName" };
        if path.ends_with("/host") || path.ends_with("hostGroup") {
            names.extend(agents.iter().filter_map(|a|a[field].as_str().map(String::from)));
            return Ok(json!(names));
        }
        let ids: BTreeSet<_> = agents
            .iter()
            .filter(|a| a["hostName"].as_str() == param(&q, "hostName"))
            .filter_map(|a| a["agentId"].as_str())
            .collect();
        if path.ends_with("Tags") {
            if !tags.is_empty(){return Ok(json!(tags));}
            return Ok(json!(ids));
        }
        let Some((from, to)) = range else {
            if !ids.is_empty(){fields.extend(HOST_FIELDS.iter().map(|(n,_,_)|(n.to_string(),false)));}
            return Ok(json!(fields.into_iter().map(|(name,tag)|json!({"metricDefinitionId":name,"tagGroup":tag})).collect::<Vec<_>>()));
        };
        if let Some(metric)=param(&q,"metricDefinitionId").filter(|k|fields.contains_key(*k)){
            let mut st=c.prepare("SELECT time_ns/1000000,value,json_extract(payload,'$.tags') FROM metrics WHERE service=?1 AND name=?2 AND time_ns BETWEEN ?3 AND ?4 AND json_extract(payload,'$.host')=?5 AND json_extract(payload,'$.telegraf')=1 AND (?6 IS NULL OR json_extract(payload,'$.tags')=?6) ORDER BY time_ns LIMIT 50000")?;
            let mut rows=st.query(params![group,metric,from*1000000,to*1000000,host,param(&q,"tags")])?;
            let mut times=BTreeSet::new();
            let mut values=BTreeMap::new();
            while let Some(row)=rows.next()?{
                let t=row.get::<_,i64>(0)?;
                times.insert(t);
                values.entry(row.get::<_,String>(2)?).or_insert_with(BTreeMap::new).insert(t,row.get::<_,f64>(1)?);
            }
            let series:Vec<_>=values.iter().map(|(k,v)|json!({"fieldName":if k.is_empty(){metric}else{k},"values":times.iter().map(|t|v.get(t)).collect::<Vec<_>>()})).collect();
            return Ok(json!({"timestamp":times,"title":metric,"metricValueGroups":[{"groupName":metric,"unit":"","chartType":"line","metricValues":series}]}));
        }
        if let Some(metric)=param(&q,"metricDefinitionId").filter(|v|matches!(*v,"cpu"|"mem"|"disk"|"net"|"diskio"|"system"|"swap")) {
            let step=super::inspector::window(to-from,10000);
            let times:Vec<_>=(from/step*step..=to).step_by(step as usize).collect();
            return Ok(json!({"title":metric,"timestamp":times,"metricValueGroups":[]}));
        }
        let (name, key, unit) = HOST_FIELDS
            .iter()
            .find(|(k, _, _)| Some(*k) == param(&q, "metricDefinitionId"))
            .ok_or_else(|| anyhow::anyhow!("unknown host metric"))?;
        let mut st = c.prepare("SELECT time_ns/1000000,json_extract(payload,'$.agent'),json_extract(payload,'$.point') FROM metrics WHERE service=? AND name='agent.stat' AND time_ns BETWEEN ? AND ? ORDER BY time_ns")?;
        let mut rows = st.query(params![group, from * 1000000, to * 1000000])?;
        let mut times = BTreeSet::new();
        let mut data = BTreeMap::new();
        let step = ((to - from) / 600).max(5000);
        while let Some(r) = rows.next()? {
            let id: String = r.get(1)?;
            if !ids.contains(id.as_str()) {
                continue;
            }
            let point: Value = serde_json::from_str(&r.get::<_, String>(2)?)?;
            if let Some(v) = point.pointer(key).and_then(Value::as_f64).filter(|v| *v >= 0.) {
                let t = from + (r.get::<_, i64>(0)? - from) / step * step;
                times.insert(t);
                data.entry(id).or_insert_with(BTreeMap::new).insert(t, if *unit == "percent" { v * 100. } else { v });
            }
        }
        let series: Vec<_> = data
            .iter()
            .map(|(id, d)| json!({"fieldName":id,"values":times.iter().map(|t|d.get(t)).collect::<Vec<_>>()}))
            .collect();
        Ok(json!({"timestamp":times,"title":name,"metricValueGroups":[{"groupName":name,"unit":unit,"chartType":"line","metricValues":series}]}))
    })
    .await
    .map(Json)
    .map_err(unavailable)
}
fn tags(v: &Value) -> String {
    let mut tags = BTreeMap::new();
    for attrs in [&v["resource"]["attributes"], &v["point"]["attributes"]] {
        for kv in attrs.as_array().into_iter().flatten() {
            let Some(key) = kv["key"].as_str() else {
                continue;
            };
            if matches!(
                key,
                "service.name"
                    | "service.namespace"
                    | "pinpoint.agentId"
                    | "pinpoint.metric.version"
            ) {
                continue;
            }
            if let Some(value) = kv["value"].as_object().and_then(|m| m.values().next()) {
                tags.insert(
                    key,
                    value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string()),
                );
            }
        }
    }
    tags.into_iter()
        .map(|(k, v)| format!("{k}:{v}"))
        .collect::<Vec<_>>()
        .join(",")
}

// Mirrors OtlpMetricDataMapper. Keep the original OTLP name in SQLite.
fn dimensions<'a>(name: &'a str, v: &Value) -> (&'a str, &'a str, &'a str) {
    let (path, field) = match name.rsplit_once('.') {
        Some((p, f)) if p.contains('.') && matches!(v["kind"].as_str(), Some("gauge" | "sum")) => {
            (p, f)
        }
        _ => (name, "emptyField"),
    };
    let (group, metric) = path.rsplit_once('.').unwrap_or((path, "emptyMetric"));
    (group, metric, field)
}
fn samples(v: &Value, field: &str, value: Option<f64>) -> BTreeMap<String, f64> {
    let point = &v["point"];
    let number = |x: &Value| {
        x.as_f64()
            .or_else(|| x.as_str()?.parse::<f64>().ok())
            .filter(|n| n.is_finite())
    };
    let mut out = BTreeMap::new();
    if let Some(value) = value {
        out.insert(field.to_owned(), value);
        return out;
    }
    for key in ["sum", "count", "min", "max", "scale", "zeroCount"] {
        if let Some(n) = number(&point[key]) {
            out.insert(key.to_owned(), n);
        }
    }
    if let Some(values) = point["quantileValues"].as_array() {
        out.insert("numQuantiles".into(), values.len() as f64);
        for q in values {
            if let (Some(p), Some(n)) = (number(&q["quantile"]), number(&q["value"])) {
                out.insert(format!("p{}", (100. * p).round() as i64), n);
            }
        }
    }
    if let (Some(counts), Some(bounds)) = (
        point["bucketCounts"].as_array(),
        point["explicitBounds"].as_array(),
    ) {
        if counts.len() == bounds.len() + 1 {
            out.insert("numBuckets".into(), counts.len() as f64);
            let mut lower = "-Inf".to_string();
            for (i, x) in counts.iter().enumerate() {
                let upper = bounds
                    .get(i)
                    .map_or_else(|| "+Inf".into(), Value::to_string);
                if let Some(n) = number(x) {
                    out.insert(format!("({lower}, {upper}]"), n);
                }
                lower = upper;
            }
        }
    }
    for (side, title, sign) in [("positive", "Positive", "+"), ("negative", "Negative", "-")] {
        if let Some(counts) = point[side]["bucketCounts"].as_array() {
            out.insert(format!("num{title}Buckets"), counts.len() as f64);
            out.insert(
                format!("{side}BucketsOffset"),
                number(&point[side]["offset"]).unwrap_or_default(),
            );
            for (i, x) in counts.iter().enumerate() {
                if let Some(n) = number(x) {
                    out.insert(format!("{sign}{i}"), n);
                }
            }
        }
    }
    out
}
async fn properties(
    OriginalUri(uri): OriginalUri,
    State(db): State<Db>,
    headers: axum::http::HeaderMap,
    Query(q): Query<Params>,
) -> Api {
    let svc = service_header(&headers)?;
    let app = q
        .get("applicationName")
        .ok_or(StatusCode::BAD_REQUEST)?
        .clone();
    db.read(move |c| {
        let mut st=c.prepare("SELECT name,value,payload FROM metrics WHERE json_extract(payload,'$.kind') IS NOT NULL AND coalesce(json_extract(payload,'$.application'),service)=?1 AND (?2 IS NULL OR service=?2) AND (?3 IS NULL OR json_extract(payload,'$.agent')=?3)")?;
        let mut rows=st.query(params![app,svc,param(&q,"agentId")])?;
        let mut by_metric=BTreeMap::new();
        while let Some(r)=rows.next()?{
            let v:Value=serde_json::from_str(&r.get::<_,String>(2)?)?;
            let (scope,name,field)=dimensions(r.get_ref(0)?.as_str()?,&v);
            let unit=v["metric"]["unit"].as_str().unwrap_or_default();
            let cluster=by_metric.entry((scope.to_owned(),name.to_owned())).or_insert_with(BTreeMap::new);
            let fields=cluster.entry(tags(&v)).or_insert_with(BTreeMap::new);
            for key in samples(&v,field,r.get(1)?).into_keys(){fields.insert(key,unit.to_owned());}
        }
        let mut groups=BTreeMap::new();
        for ((scope,name),labels) in by_metric {
            let mut columns=BTreeMap::new();
            let mut tags=vec![];
            for (label,fields) in &labels{
                let mut items=vec![];
                for (field,unit) in fields{
                    items.push(json!({"fieldName":field,"unit":unit}));
                    columns.entry((field,unit)).or_insert_with(Vec::new).push(label);
                }
                tags.push(json!({"tagGroup":label,"fieldAndUnitList":items}));
            }
            let columns:Vec<_>=columns.into_iter().map(|((k,u),labels)|json!({"fieldName":k,"unit":u,"tagGroupList":labels})).collect();
            groups.entry(scope).or_insert_with(Vec::new).push(json!({"metricName":name,"tagClusterList":tags,"fieldClusterList":columns}));
        }
        if uri.path().ends_with("/metricGroups"){return Ok(json!(groups.keys().collect::<Vec<_>>()));}
        if uri.path().ends_with("/metrics")||uri.path().ends_with("/tags"){
            let mut items=BTreeSet::new();
            for entry in groups.get(param(&q,"metricGroupName").unwrap_or("")).into_iter().flatten(){
                if uri.path().ends_with("/metrics"){items.insert(entry["metricName"].as_str().unwrap());}
                else if entry["metricName"].as_str()==param(&q,"metricName"){
                    for tag in entry["tagClusterList"].as_array().unwrap(){items.insert(tag["tagGroup"].as_str().unwrap());}
                }
            }
            return Ok(json!(items));
        }
        let list: Vec<_> = groups.iter().map(|(k, v)| json!({"metricGroupName":k,"metricList":v})).collect();
        Ok(json!({"metricGroupList":list,"chartTypeList":["line","area","bar"],"aggregationFunctionList":["avg","sum","min","max","latest"]}))
    })
    .await
    .map(Json)
    .map_err(unavailable)
}
async fn definitions(
    State(db): State<Db>,
    headers: axum::http::HeaderMap,
    Query(q): Query<Params>,
) -> Api {
    let service = service_header(&headers)?.unwrap_or_default();
    let app = q
        .get("applicationName")
        .ok_or(StatusCode::BAD_REQUEST)?
        .clone();
    db.read(move |c| {
        let row = c
            .query_row(
                "SELECT data FROM settings WHERE kind='dashboard' AND service=? AND key=?",
                params![service, app],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        match row {
            Some(data) => Ok(serde_json::from_str(&data)?),
            None => Ok(json!({"applicationName":app,"appMetricDefinitionList":[]})),
        }
    })
    .await
    .map(Json)
    .map_err(unavailable)
}
async fn save(
    State(db): State<Db>,
    headers: axum::http::HeaderMap,
    Json(mut data): Json<Value>,
) -> Api {
    let service = service_header(&headers)?.unwrap_or_default();
    let app = data["applicationName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(StatusCode::BAD_REQUEST)?
        .to_owned();
    let list = data["appMetricDefinitionList"]
        .as_array_mut()
        .ok_or(StatusCode::BAD_REQUEST)?;
    for (i, item) in list.iter_mut().enumerate() {
        if !item["metricName"].is_string() || !item["layout"].is_object() {
            return Err(StatusCode::BAD_REQUEST);
        }
        if item["id"].is_null() {
            item["id"] = json!(format!("{}-{i}", now()));
        }
    }
    db.write(move |c| {
        c.execute("INSERT INTO settings(service,kind,key,data) VALUES (?,'dashboard',?,?) ON CONFLICT(service,kind,key) DO UPDATE SET data=excluded.data", params![service, app, data.to_string()])?;
        Ok(json!({"result":"SUCCESS"}))
    })
    .await
    .map(Json)
    .map_err(unavailable)
}
async fn old_chart(
    state: State<Db>,
    headers: axum::http::HeaderMap,
    Query(mut q): Query<Params>,
) -> Api {
    let tag = q.remove("tag").ok_or(StatusCode::BAD_REQUEST)?;
    q.insert("tags".into(), tag);
    let Json(data) = data_post(state, headers, Json(json!(q))).await?;
    let fields:Vec<_>=data["metricValues"].as_array().unwrap().iter().map(|v|json!({"fieldName":v["legendName"],"values":v["values"],"description":"","unit":data["unit"],"chartType":data["chartType"],"version":"","aggregationTemporality":"","summary":{}})).collect();
    Ok(Json(
        json!({"fields":fields,"timestamp":if fields.is_empty(){json!([])}else{data["timestamp"].clone()},"description":""}),
    ))
}
async fn data_get(
    state: State<Db>,
    headers: axum::http::HeaderMap,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Api {
    let mut body = json!({});
    for (k, v) in pairs {
        if matches!(k.as_str(), "tagGroupList" | "fieldNameList") {
            if body[&k].is_null() {
                body[&k] = json!([]);
            }
            let sep = format!("&{k}=");
            body[&k]
                .as_array_mut()
                .unwrap()
                .extend(v.split(&sep).filter(|v| !v.is_empty()).map(|s| json!(s)));
        } else {
            body[k] = json!(v);
        }
    }
    data_post(state, headers, Json(body)).await
}
async fn data_post(
    State(db): State<Db>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Api {
    let svc = service_header(&headers)?;
    let q: Params = body
        .as_object()
        .ok_or(StatusCode::BAD_REQUEST)?
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string()),
            )
        })
        .collect();
    let (from, to) = period(&q)?;
    if param(&q, "applicationName").is_none() || param(&q, "metricName").is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    db.read(move |c| series(c, &body, &q, svc.as_deref(), from, to))
        .await
        .map(Json)
        .map_err(unavailable)
}
fn series(
    c: &Connection,
    body: &Value,
    q: &Params,
    svc: Option<&str>,
    from: i64,
    to: i64,
) -> anyhow::Result<Value> {
    let step = param(q, "samplingInterval")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(30)
        .clamp(1, 86400)
        * 1000;
    let step = step.max((to - from) / 2000);
    let mut st = c.prepare("SELECT time_ns/1000000,value,payload,name FROM metrics WHERE (name=?1 OR name=?7 OR substr(name,1,length(?7)+1)=?7||'.') AND time_ns BETWEEN ?2 AND ?3
        AND json_extract(payload,'$.kind') IS NOT NULL AND coalesce(json_extract(payload,'$.application'),service)=?4
        AND (?5 IS NULL OR service=?5) AND (?6 IS NULL OR json_extract(payload,'$.agent')=?6) ORDER BY time_ns")?;
    let group = param(q, "metricGroupName").unwrap_or_default();
    let prefix = if q["metricName"] == "emptyMetric" {
        group.to_owned()
    } else {
        format!("{group}.{}", q["metricName"])
    };
    let mut rows = st.query(params![
        q["metricName"],
        from * 1000000,
        to * 1000000,
        q["applicationName"],
        svc,
        param(q, "agentId"),
        prefix
    ])?;
    let mut fields: Vec<_> = match body["fieldNameList"].as_array() {
        Some(a) if !a.is_empty() => a.iter().filter_map(Value::as_str).collect(),
        Some(_) => vec!["value"],
        _ => param(q, "fieldNameList")
            .unwrap_or("value")
            .split(',')
            .collect(),
    };
    let primary = param(q, "primaryForFieldAndTagRelation")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if primary == "field" {
        fields.truncate(1);
    }
    let selected = body["tagGroupList"].as_array().filter(|v| !v.is_empty());
    let mut unit = String::new();
    let aggregation = param(q, "aggregationFunction")
        .unwrap_or("AVG")
        .to_ascii_uppercase();
    let mut series = BTreeMap::new();
    while let Some(r) = rows.next()? {
        let v: Value = serde_json::from_str(&r.get::<_, String>(2)?)?;
        let name = r.get_ref(3)?.as_str()?;
        let (scope, metric, mut field) = dimensions(name, &v);
        if metric != q["metricName"] || scope != group {
            // Previously saved dashboards use scope and the unsplit name.
            if name != q["metricName"]
                || (!group.is_empty() && group != v["scope"]["name"].as_str().unwrap_or("default"))
            {
                continue;
            }
            field = "value";
        }
        let tag = tags(&v);
        if selected.is_some_and(|s| {
            if primary == "tag" {
                s[0] != tag
            } else {
                !s.iter().any(|x| x == &tag)
            }
        }) || param(q, "tags").is_some_and(|s| s != tag)
        {
            continue;
        }
        unit = v["metric"]["unit"].as_str().unwrap_or_default().into();
        let t = r.get::<_, i64>(0)? / step * step;
        let values = samples(&v, field, r.get(1)?);
        for (key, n) in values {
            if !fields.contains(&key.as_str())
                && !(*fields.first().unwrap_or(&"") == "value"
                    && (field == key || !body["fieldNameList"].is_array()))
            {
                continue;
            }

            let label = match primary.as_str() {
                "field" => tag.clone(),
                "tag" => key,
                _ => format!("{key} {tag}").trim().to_owned(),
            };
            let version = v["version"].as_str().unwrap_or_default().to_owned();
            let (value, count) = series
                .entry((label, version))
                .or_insert_with(BTreeMap::new)
                .entry(t)
                .or_insert((0.0_f64, 0u64));
            *value = match aggregation.as_str() {
                "LATEST" => n,
                "MIN" if *count > 0 => value.min(n),
                "MAX" if *count > 0 => value.max(n),
                _ => *value + n,
            };
            *count += 1;
        }
    }
    let times: Vec<_> = (from / step * step..=to).step_by(step as usize).collect();
    let mut results = vec![];
    for ((name, version), points) in series {
        let values: Vec<_> = times
            .iter()
            .map(|t| match points.get(t) {
                None => -1.,
                Some((value, count)) => match aggregation.as_str() {
                    "COUNT" => *count as f64,
                    "SUM" | "LATEST" | "MAX" | "MIN" => *value,
                    _ => *value / *count as f64,
                },
            })
            .collect();
        results.push(json!({"legendName":name,"values":values,"version":version}));
    }
    let message = if results.is_empty() {
        "There is no metadata for the metric query."
    } else {
        ""
    };
    Ok(
        json!({"unit":unit,"chartType":param(q,"chartType").unwrap_or("line"),"timestamp":times,"metricValues":results,"message":message}),
    )
}
