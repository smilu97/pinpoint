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
fn tags(a: &Value) -> String {
    a.as_array()
        .into_iter()
        .flatten()
        .filter_map(|kv| {
            let key = kv["key"].as_str()?;
            let v = kv["value"].as_object()?.values().next()?;
            Some(format!(
                "{key}={}",
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            ))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(",")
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
        let mut st = c.prepare("SELECT DISTINCT coalesce(json_extract(payload,'$.scope.name'),''),name,coalesce(json_extract(payload,'$.metric.unit'),''),coalesce(json_extract(payload,'$.point.attributes'),'[]'),json_extract(payload,'$.kind') FROM metrics WHERE json_extract(payload,'$.kind') IS NOT NULL AND coalesce(json_extract(payload,'$.application'),service)=?1 AND (?2 IS NULL OR service=?2) AND (?3 IS NULL OR json_extract(payload,'$.agent')=?3)")?;
        let mut rows = st.query(params![app, svc,param(&q,"agentId")])?;
        let mut by_metric = BTreeMap::new();
        while let Some(r) = rows.next()? {
            let key = (r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(4)?);
            by_metric
                .entry(key)
                .or_insert_with(BTreeSet::new)
                .insert(tags(&serde_json::from_str(&r.get::<_, String>(3)?)?));
        }
        let mut groups = BTreeMap::new();
        for ((scope, name, unit, kind), labels) in by_metric {
            let fields = if matches!(kind.as_str(), "sum" | "gauge") {
                vec!["value"]
            } else {
                vec!["count", "sum", "min", "max"]
            };
            let tags: Vec<_> = labels
                .iter()
                .map(|tag| json!({"tagGroup":tag,"fieldAndUnitList":fields.iter().map(|k|json!({"fieldName":k,"unit":unit})).collect::<Vec<_>>()}))
                .collect();
            let columns: Vec<_> = fields.iter().map(|k| json!({"fieldName":k,"unit":unit,"tagGroupList":labels})).collect();
            groups
                .entry(if scope.is_empty() { "default".into() } else { scope })
                .or_insert_with(Vec::new)
                .push(json!({"metricName":name,"tagClusterList":tags,"fieldClusterList":columns}));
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
        json!({"fields":fields,"timestamp":data["timestamp"],"description":""}),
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
    let mut st = c.prepare("SELECT time_ns/1000000,value,payload FROM metrics WHERE name=?1 AND time_ns BETWEEN ?2 AND ?3
        AND json_extract(payload,'$.kind') IS NOT NULL AND coalesce(json_extract(payload,'$.application'),service)=?4
        AND (?5 IS NULL OR service=?5) AND (?6 IS NULL OR json_extract(payload,'$.agent')=?6) ORDER BY time_ns")?;
    let mut rows = st.query(params![
        q["metricName"],
        from * 1000000,
        to * 1000000,
        q["applicationName"],
        svc,
        param(q, "agentId")
    ])?;
    let fields: Vec<_> = match body["fieldNameList"].as_array() {
        Some(a) if !a.is_empty() => a.iter().filter_map(Value::as_str).collect(),
        Some(_) => vec!["value"],
        _ => param(q, "fieldNameList")
            .unwrap_or("value")
            .split(',')
            .collect(),
    };
    let mut unit = String::new();
    let mut times = BTreeSet::new();
    let mut series = BTreeMap::new();
    while let Some(r) = rows.next()? {
        let v: Value = serde_json::from_str(&r.get::<_, String>(2)?)?;
        if param(q, "metricGroupName").is_some_and(|s| {
            s != v["scope"]["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("default")
        }) {
            continue;
        }
        unit = v["metric"]["unit"].as_str().unwrap_or("").into();
        let tag = tags(&v["point"]["attributes"]);
        if body["tagGroupList"]
            .as_array()
            .is_some_and(|l| !l.is_empty() && !l.iter().any(|x| x == &tag))
            || param(q, "tags").is_some_and(|s| s != tag)
        {
            continue;
        }
        let t = from + (r.get::<_, i64>(0)? - from) / step * step;
        for field in &fields {
            let sample = if *field == "value" {
                r.get::<_, Option<f64>>(1)?
            } else {
                let x = &v["point"][*field];
                x.as_f64().or_else(|| x.as_str()?.parse().ok())
            };
            if let Some(n) = sample {
                times.insert(t);
                let label = format!("{field} {tag}").trim().to_owned();
                series
                    .entry(label)
                    .or_insert_with(BTreeMap::new)
                    .entry(t)
                    .or_insert_with(Vec::new)
                    .push(n);
            }
        }
    }
    if times.is_empty() && param(q, "samplingInterval").is_some() {
        let times: Vec<_> = (from / step * step..=to).step_by(step as usize).collect();
        let mut empty = json!({"unit":unit,"chartType":param(q,"chartType").unwrap_or("line"),"timestamp":times,"metricValues":[]});
        if !c.query_row("SELECT EXISTS(SELECT 1 FROM metrics WHERE name=? AND json_extract(payload,'$.kind') IS NOT NULL AND coalesce(json_extract(payload,'$.application'),service)=? AND (?3 IS NULL OR service=?3) AND coalesce(json_extract(payload,'$.scope.name'),'')=?4)",params![q["metricName"],q["applicationName"],svc,param(q,"metricGroupName").unwrap_or_default()],|r|r.get::<_,bool>(0))?{
            empty["message"]=json!("There is no metadata for the metric query.");
        }
        return Ok(empty);
    }
    let mut results = vec![];
    for (name, points) in series {
        let values: Vec<_> = times
            .iter()
            .map(|t| {
                points.get(t).map(|v| {
                    match param(q, "aggregationFunction")
                        .unwrap_or("AVG")
                        .to_uppercase()
                        .as_str()
                    {
                        "COUNT" => v.len() as f64,
                        "LATEST" => *v.last().unwrap(),
                        "SUM" => v.iter().sum(),
                        "MAX" => v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                        "MIN" => v.iter().copied().fold(f64::INFINITY, f64::min),
                        _ => v.iter().sum::<f64>() / v.len() as f64,
                    }
                })
            })
            .collect();
        results.push(json!({"legendName":name,"values":values}));
    }
    Ok(
        json!({"unit":unit,"chartType":param(q,"chartType").unwrap_or("line"),"timestamp":times,"metricValues":results}),
    )
}
