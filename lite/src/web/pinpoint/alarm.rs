mod delivery;
use super::settings::{erase, find, load, next, put};
use super::*;
use axum::{http::Method, routing::post};
use rusqlite::Connection;
const PRESETS: [&str; 2] = [
    include_str!("../../../../alarm/alarm-core/src/main/resources/alarm/presets/application-response-basic.json"),
    include_str!("../../../../alarm/alarm-core/src/main/resources/alarm/presets/agent-health-basic.json"),
];
pub fn routes() -> Router<Db> {
    Router::new()
        .route("/api/alarm/datasources", get(catalog))
        .route("/api/alarm/metrics", get(catalog))
        .route(
            "/api/alarm/template-presets",
            get(|| async {
                Json(PRESETS.map(|p| serde_json::from_str::<Value>(p).expect("upstream preset")))
            }),
        )
        .route("/api/alarm/rule", get(records).post(records))
        .route("/api/alarm/channel", get(records).post(records))
        .route("/api/alarm/template", get(records).post(records))
        .route(
            "/api/alarm/rule/:id",
            get(records).put(records).patch(records).delete(records),
        )
        .route(
            "/api/alarm/template/:id",
            get(records).put(records).delete(records),
        )
        .route(
            "/api/alarm/channel/:id",
            get(records).put(records).delete(records),
        )
        .route("/api/alarm/rule/:id/history", get(records))
        .route("/api/alarm/rule/:id/state", get(records))
        .route("/api/alarm/channel/rule/:id", get(records))
        .route("/api/alarm/channel/template/:id", get(records))
        .route(
            "/api/alarm/channel/rule/:id/:channel",
            post(records).delete(records),
        )
        .route(
            "/api/alarm/channel/template/:id/:channel",
            post(records).delete(records),
        )
        .route(
            "/api/alarm/template/:id/applications",
            post(records).delete(records),
        )
}
async fn catalog(OriginalUri(uri): OriginalUri, Query(q): Query<Params>) -> Api {
    let mut sources = vec![];
    for (key, names) in [
        (
            "APPLICATION_RESPONSE",
            &[
                "error_rate",
                "slow_rate",
                "apdex_score",
                "total_count",
                "response_time",
            ][..],
        ),
        (
            "AGENT_STAT",
            &[
                "heap_usage_rate",
                "jvm_cpu_usage_rate",
                "system_cpu_usage_rate",
                "datasource_connection_usage_rate",
            ][..],
        ),
        ("AGENT_EVENT", &["deadlock_count"][..]),
    ] {
        let metrics: Vec<_> = names
            .iter()
            .map(|k| json!({"value":k,"label":k.replace('_'," "),"allowedAggregations":["AVG","MAX","MIN","SUM"]}))
            .collect();
        if uri.path().ends_with("metrics") && param(&q, "dataSource") == Some(key) {
            return Ok(Json(json!(metrics)));
        }
        let filters = if key == "APPLICATION_RESPONSE" {
            vec!["agentId", "uri"]
        } else {
            vec!["agentId"]
        };
        sources.push(json!({"value":key,"label":key.replace('_'," "),"category":"APPLICATION","filterKeys":filters,"metrics":metrics}));
    }
    if uri.path().ends_with("metrics") {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Json(json!(sources)))
}
fn stamp(t: i64) -> String {
    DateTime::from_timestamp_millis(t).unwrap().to_rfc3339()
}
async fn records(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    method: Method,
    Query(q): Query<Params>,
    body: Option<Json<Value>>,
) -> Api {
    let scope = service_header(&headers)?.unwrap_or_default();
    let path = uri.path().trim_start_matches("/api/alarm/").to_owned();
    let data = body.map(|v| v.0).unwrap_or_default();
    if method == Method::GET {
        let result = db
            .read(move |c| read(c, &scope, &path, &q))
            .await
            .map_err(unavailable)?;
        return result.map(Json).ok_or(StatusCode::NOT_FOUND);
    }
    let result = db
        .write(move |c| change(c, &scope, &path, &q, method, data))
        .await
        .map_err(unavailable)?;
    result.map(Json).ok_or(StatusCode::BAD_REQUEST)
}
fn read(c: &Connection, svc: &str, path: &str, q: &Params) -> anyhow::Result<Option<Value>> {
    let parts: Vec<_> = path.split('/').collect();
    let kind = parts[0];
    match parts.as_slice() {
        ["rule", id, "history"] => {
            let mut list = load(c, svc, &format!("history/{id}"))?;
            list.reverse();
            list.truncate(param(q, "limit").and_then(|s| s.parse().ok()).unwrap_or(50));
            Ok(Some(json!(list)))
        }
        ["rule", id, "state"] => find(c, svc, "state", id),
        ["channel", target, id] => {
            let mut channels = vec![];
            for channel in load(c, svc, "channel")? {
                let key = format!("{target}/{id}/{}", channel["id"]);
                if find(c, svc, "link", &key)?.is_some() {
                    channels.push(channel)
                }
            }
            Ok(Some(json!(channels)))
        }
        [_, id] => find(c, svc, kind, id),
        _ => {
            let mut list = load(c, svc, kind)?;
            if kind == "rule" {
                list.retain(|r| {
                    ["applicationName", "applicationType"]
                        .iter()
                        .all(|k| param(q, k).is_none_or(|s| r[*k] == s))
                })
            }
            Ok(Some(json!(list)))
        }
    }
}
fn change(
    c: &Connection,
    svc: &str,
    path: &str,
    q: &Params,
    method: Method,
    mut v: Value,
) -> anyhow::Result<Option<Value>> {
    let parts: Vec<_> = path.split('/').collect();
    let kind = parts[0];
    if let ["channel", target, id, ch] = parts.as_slice() {
        if find(c, svc, target, id)?.is_none() || find(c, svc, "channel", ch)?.is_none() {
            return Ok(None);
        }
        let key = format!("{target}/{id}/{ch}");
        if method == Method::DELETE {
            erase(c, svc, "link", &key)?;
        } else {
            put(c, svc, "link", &key, &json!(true))?;
        }
        return Ok(Some(Value::Null));
    }
    if let ["template", id, "applications"] = parts.as_slice() {
        let (Some(app), Some(ty), Some(template)) = (
            param(q, "applicationName"),
            param(q, "applicationType"),
            find(c, svc, "template", id)?,
        ) else {
            return Ok(None);
        };
        let mut list = vec![];
        for rule in load(c, svc, "rule")? {
            if rule["templateId"] == template["id"]
                && rule["applicationName"] == app
                && rule["applicationType"] == ty
            {
                if method == Method::DELETE {
                    remove_rule(c, svc, &rule["id"].to_string())?;
                } else {
                    list.push(rule)
                }
            }
        }
        if method == Method::POST && list.is_empty() {
            for item in template["items"].as_array().into_iter().flatten() {
                let mut rule = json!({});
                rule["applicationName"] = json!(app);
                rule["applicationType"] = json!(ty);
                rule["templateId"] = template["id"].clone();
                rule["templateItemId"] = item["id"].clone();
                rule["templateName"] = template["name"].clone();
                rule["enabled"] = json!(true);
                if let Some(stored) = change(c, svc, "rule", q, Method::POST, rule)? {
                    list.push(stored)
                }
            }
        }
        return Ok(Some(json!(list)));
    }
    let id = if let Some(key) = parts.get(1) {
        let Some(old) = find(c, svc, kind, key)? else {
            return Ok(None);
        };
        if method == Method::DELETE {
            if kind == "rule" {
                remove_rule(c, svc, key)?;
            } else {
                if kind == "template"
                    && load(c, svc, "rule")?
                        .iter()
                        .any(|r| r["templateId"] == old["id"])
                {
                    return Ok(None);
                }
                erase(c, svc, kind, key)?;
                let pattern = if kind == "template" {
                    format!("template/{key}/%")
                } else {
                    format!("%/{key}")
                };
                c.execute(
                    "DELETE FROM settings WHERE service=? AND kind='link' AND key LIKE ?",
                    params![svc, pattern],
                )?;
            }
            return Ok(Some(Value::Null));
        }
        if method == Method::PATCH {
            let Some(enabled) = v["enabled"].as_bool() else {
                return Ok(None);
            };
            v = old.clone();
            v["enabled"] = json!(enabled);
        }
        old["id"].as_i64().unwrap()
    } else {
        next(c)?
    };
    if !v.is_object() {
        return Ok(None);
    }
    if kind == "rule" && v["templateItemId"].is_number() {
        let Some((template, item)) = load(c, svc, "template")?.into_iter().find_map(|template| {
            let item = template["items"]
                .as_array()?
                .iter()
                .find(|item| item["id"] == v["templateItemId"])?
                .clone();
            Some((template, item))
        }) else {
            return Ok(None);
        };
        let mut overrides = vec![];
        let mut local = json!({"ruleId":id});
        for k in [
            "severity",
            "checkIntervalSec",
            "actionIntervalSec",
            "conditions",
            "filters",
        ] {
            if !v[k].is_null() && v[k] != item[k] {
                overrides.push(k);
                local[k] = v[k].clone();
            } else {
                v[k] = item[k].clone();
            }
        }
        for k in ["name", "description", "dataSource"] {
            v[k] = item[k].clone();
        }
        v["templateId"] = template["id"].clone();
        v["templateName"] = template["name"].clone();
        v["templateItemName"] = item["name"].clone();
        v["templateItem"] = item;
        v["localConfig"] = if overrides.is_empty() {
            Value::Null
        } else {
            local
        };
        v["overrideKeys"] = json!(overrides);
    }
    if kind == "rule" && v["enabled"].is_null() {
        v["enabled"] = json!(true);
    }
    if kind == "rule" && (!v["applicationName"].is_string() || !v["conditions"].is_object()) {
        return Ok(None);
    }
    if kind == "channel" && (!v["channelName"].is_string() || !v["destination"].is_string()) {
        return Ok(None);
    }
    if kind == "template" {
        let Some(items) = v["items"].as_array_mut() else {
            return Ok(None);
        };
        if items.is_empty() || items.iter().any(|item| !item["conditions"].is_object()) {
            return Ok(None);
        }
        let previous = find(c, svc, "template", &id.to_string())?.unwrap_or_default();
        let mut ids = HashSet::new();
        let mut seq = next(c)?.saturating_mul(100000);
        for item in items {
            let n = if let Some(n) = item["id"].as_i64().filter(|n| {
                previous["items"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x["id"] == *n))
            }) {
                n
            } else {
                seq += 1;
                seq
            };
            if !ids.insert(n) {
                return Ok(None);
            }
            item["id"] = json!(n);
            item["templateId"] = json!(id);
        }
        if load(c, svc, "rule")?.iter().any(|r| {
            r["templateId"] == id && !ids.contains(&r["templateItemId"].as_i64().unwrap_or(-1))
        }) {
            return Ok(None);
        }
    }
    v["id"] = json!(id);
    v["updatedAt"] = json!(stamp(now()));
    v["serviceName"] = json!(if svc.is_empty() { "DEFAULT" } else { svc });
    put(c, svc, kind, &id.to_string(), &v)?;
    if kind == "rule" {
        check(c, svc, &v, now())?;
    } else if kind == "template" && method == Method::PUT {
        for rule in load(c, svc, "rule")?
            .into_iter()
            .filter(|r| r["templateId"] == id)
        {
            let mut update = rule["localConfig"].clone();
            for k in [
                "applicationName",
                "applicationType",
                "templateItemId",
                "enabled",
            ] {
                update[k] = rule[k].clone();
            }
            let path = format!("rule/{}", rule["id"]);
            anyhow::ensure!(
                change(c, svc, &path, q, Method::PUT, update)?.is_some(),
                "invalid template item"
            );
        }
    }
    Ok(Some(v))
}
pub(super) fn remove_rule(c: &Connection, svc: &str, key: &str) -> anyhow::Result<()> {
    c.execute(
        "DELETE FROM notification_outbox WHERE service=? AND rule=?",
        params![svc, key],
    )?;
    erase(c, svc, "rule", key)?;
    erase(c, svc, "state", key)?;
    c.execute(
        "DELETE FROM settings WHERE service=? AND (kind=? OR (kind='link' AND key LIKE ?))",
        params![svc, format!("history/{key}"), format!("rule/{key}/%")],
    )?;
    Ok(())
}
fn evaluate(
    c: &Connection,
    svc: &str,
    rule: &Value,
    cond: &Value,
    t: i64,
    results: &mut Vec<Value>,
) -> anyhow::Result<Option<bool>> {
    if let Some(children) = cond["criteria"].as_array() {
        let and = cond["operator"] == "AND";
        if children.is_empty() {
            return Ok(None);
        }
        for child in children {
            let Some(fired) = evaluate(c, svc, rule, child, t, results)? else {
                return Ok(None);
            };
            if fired != and {
                return Ok(Some(!and));
            }
        }
        return Ok(Some(and));
    }
    let start = t - cond["windowSec"].as_i64().unwrap_or(300).clamp(1, 86400) * 1000;
    let metric = cond["metric"].as_str().unwrap_or("");
    let app = rule["applicationName"].as_str().unwrap_or("");
    let response = rule["dataSource"] == "APPLICATION_RESPONSE";
    let agg = match cond["aggregation"].as_str() {
        Some("MAX") => "max",
        Some("MIN") => "min",
        Some("SUM") => "sum",
        _ => "avg",
    };
    let expr=match metric {
        "error_rate"=>"avg(error)*100",
        "slow_rate"=>"avg(duration_ns>3000000000)*100",
        "apdex_score"=>"avg(case when error then 0 when duration_ns<=1000000000 then 100 when duration_ns<=3000000000 then 50 else 0 end)",
        "total_count"=>"count(*)*1.0",
        "response_time"=>"duration_ns/1e6",
        "heap_usage_rate"=>"100.0*json_extract(payload,'$.point.gc.jvm_memory_heap_used')/nullif(json_extract(payload,'$.point.gc.jvm_memory_heap_max'),0)",
        "jvm_cpu_usage_rate"=>"100.0*json_extract(payload,'$.point.cpu_load.jvm_cpu_load')",
        "system_cpu_usage_rate"=>"100.0*json_extract(payload,'$.point.cpu_load.system_cpu_load')",
        "deadlock_count"=>"coalesce(json_extract(payload,'$.point.deadlock.deadlocked_thread_count'),0)",
        "datasource_connection_usage_rate"=>"(SELECT max(100.0*json_extract(value,'$.active_connection_size')/nullif(json_extract(value,'$.max_connection_size'),0)) FROM json_each(payload,'$.point.data_source_list.data_source'))",
        _=>return Ok(None),
    };
    let span_metric = matches!(
        metric,
        "error_rate" | "slow_rate" | "apdex_score" | "total_count" | "response_time"
    );
    if response != span_metric {
        return Ok(None);
    }
    let mut sql = if response {
        let value = if metric == "response_time" {
            format!("{agg}({expr})")
        } else {
            expr.into()
        };
        format!(
            "SELECT {value} FROM web_spans WHERE application=?1 AND accepted_ms BETWEEN ?2 AND ?3"
        )
    } else {
        format!("SELECT {agg}({expr}) FROM metrics WHERE name='agent.stat' AND json_extract(payload,'$.application')=?1 AND time_ns BETWEEN ?2*1000000 AND ?3*1000000")
    };
    sql.push_str(" AND (?4='' OR service=?4)");
    let mut values: Vec<rusqlite::types::Value> = vec![
        app.to_string().into(),
        start.into(),
        t.into(),
        svc.to_string().into(),
    ];
    for f in rule["filters"].as_array().into_iter().flatten() {
        let col = match f["key"].as_str() {
            Some("agentId") if response => "json_extract(session,'$[2]')",
            Some("agentId") => "json_extract(payload,'$.agent')",
            Some("uri") if response => "name",
            _ => return Ok(None),
        };
        let Some(value) = f["value"].as_str() else {
            return Ok(None);
        };
        values.push(value.to_string().into());
        let predicate = match f["op"].as_str() {
            Some("EQ") => format!("{col}=?"),
            Some("NEQ") => format!("{col}!=?"),
            Some("CONTAINS") => format!("instr({col},?)>0"),
            Some("NOT_CONTAINS") => format!("instr({col},?)=0"),
            _ => return Ok(None),
        };
        sql.push_str(" AND ");
        sql.push_str(&predicate);
    }
    let value = c.query_row(&sql, rusqlite::params_from_iter(values), |row| {
        row.get::<_, Option<f64>>(0)
    })?;
    let Some(n) = value else { return Ok(None) };
    let Some(limit) = cond["threshold"]
        .as_f64()
        .or_else(|| (metric == "deadlock_count").then_some(0.))
    else {
        return Ok(None);
    };
    results.push(json!({"metric":metric,"window_sec":cond["windowSec"],"aggregation":cond["aggregation"],"op":cond["op"],"threshold":limit,"value":n}));
    Ok(Some(match cond["op"].as_str() {
        Some(">=") => n >= limit,
        Some("<") => n < limit,
        Some("<=") => n <= limit,
        Some("=" | "==") => n == limit,
        Some("!=") => n != limit,
        Some(">") => n > limit,
        None if metric == "deadlock_count" => n > 0.,
        _ => return Ok(None),
    }))
}
pub(super) fn check(c: &Connection, svc: &str, rule: &Value, t: i64) -> anyhow::Result<()> {
    let key = rule["id"].to_string();
    let old = find(c, svc, "state", &key)?.unwrap_or_default();
    let mut results = vec![];
    let status = if rule["enabled"] == false {
        "NORMAL"
    } else {
        match evaluate(c, svc, rule, &rule["conditions"], t, &mut results)? {
            Some(true) => "FIRING",
            Some(false) => "NORMAL",
            None => "CHECK_FAILED",
        }
    };
    let time = stamp(t);
    let mut state = json!({"ruleId":rule["id"],"status":status,"lastCheckedAt":time,
        "lastFiredAt":old["lastFiredAt"],"lastNotifiedAt":old["lastNotifiedAt"],"lastNotificationEnqueuedAt":old["lastNotificationEnqueuedAt"]});
    let previous = old["lastNotificationEnqueuedAt"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok());
    let due = previous.is_none_or(|last| {
        t - last.timestamp_millis()
            >= rule["actionIntervalSec"]
                .as_i64()
                .unwrap_or(1800)
                .clamp(1, 31536000)
                * 1000
    });
    if status == "FIRING" {
        state["lastFiredAt"] = json!(time);
    }
    if status == "NORMAL" {
        state["lastNotificationEnqueuedAt"] = Value::Null;
    }
    let record = if status == "FIRING" {
        due || old["status"] == "NORMAL"
    } else {
        old["status"] != status && !(old.is_null() && status == "NORMAL")
    };
    if record {
        let id = next(c)?;
        let name = rule["name"].as_str().unwrap_or("");
        let (event, message, context) = match status {
            "FIRING" => {
                let n = delivery::enqueue(c, svc, rule, id, t, &results)?;
                state["lastNotificationEnqueuedAt"] = json!(time);
                let severity = rule["severity"].as_str().unwrap_or("WARNING");
                let ctx = json!({"results":results,"service_name":rule["serviceName"],"application_name":rule["applicationName"],
                    "data_source":rule["dataSource"],"notification":{"sent":0,"failed":0,"pending":n,"preparation_failed":0},
                    "effective_rule":{"id":rule["id"],"name":name,"description":rule["description"],"severity":severity,
                    "data_source":rule["dataSource"],"application_name":rule["applicationName"],"service_name":rule["serviceName"],
                    "conditions":rule["conditions"],"filters":rule["filters"],"check_interval_sec":rule["checkIntervalSec"],
                    "action_interval_sec":rule["actionIntervalSec"],"enabled":rule["enabled"]}});
                (
                    "FIRED",
                    format!("[{severity}] {name}"),
                    json!(ctx.to_string()),
                )
            }
            "NORMAL" => (
                "RESOLVED",
                format!(
                    "[RESOLVED] {name}{}",
                    if old["status"] == "CHECK_FAILED" {
                        " (check recovered)"
                    } else {
                        ""
                    }
                ),
                Value::Null,
            ),
            _ => (
                "CHECK_FAILED",
                format!("[CHECK_FAILED] {name}"),
                json!(json!({"results":results}).to_string()),
            ),
        };
        put(
            c,
            svc,
            &format!("history/{key}"),
            &id.to_string(),
            &json!({"id":id,"ruleId":rule["id"],"eventType":event,"createdAt":time,"message":message,"context":context}),
        )?;
    }
    put(c, svc, "state", &key, &state)
}
pub(super) fn legacy(v: &Value) -> Option<Value> {
    let (source, metric) = match v["checkerName"].as_str()? {
        "ERROR_RATE" => ("APPLICATION_RESPONSE", "error_rate"),
        "SLOW_RATE" => ("APPLICATION_RESPONSE", "slow_rate"),
        "TOTAL_COUNT" => ("APPLICATION_RESPONSE", "total_count"),
        "JVM_CPU_USAGE" => ("AGENT_STAT", "jvm_cpu_usage_rate"),
        "SYSTEM_CPU_USAGE" => ("AGENT_STAT", "system_cpu_usage_rate"),
        "HEAP_USAGE_RATE" => ("AGENT_STAT", "heap_usage_rate"),
        _ => return None,
    };
    Some(
        json!({"legacy":v,"id":v["ruleId"].as_str()?.parse::<i64>().ok()?,"name":v["checkerName"],
        "applicationName":v["applicationId"],"dataSource":source,"enabled":true,
        "conditions":{"metric":metric,"op":">=","threshold":v["threshold"].as_f64()?,"windowSec":300}}),
    )
}
fn check_due(c: &Connection, t: i64) -> anyhow::Result<()> {
    let mut st = c.prepare("SELECT service,kind,data FROM settings WHERE kind='alarmRule' OR (kind='rule' AND json_extract(data,'$.enabled')=1)")?;
    let mut rows = st.query([])?;
    while let Some(row) = rows.next()? {
        let svc: String = row.get(0)?;
        let mut rule: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
        if row.get::<_, String>(1)? == "alarmRule" {
            let Some(mapped) = legacy(&rule) else {
                continue;
            };
            rule = mapped;
        }
        let prev = find(c, &svc, "state", &rule["id"].to_string())?.unwrap_or_default();
        let last = prev["lastCheckedAt"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map_or(0, |d| d.timestamp_millis());
        let interval = if prev["status"] == "CHECK_FAILED" {
            60
        } else {
            rule["checkIntervalSec"]
                .as_i64()
                .unwrap_or(60)
                .clamp(1, 86400)
        };
        if t - last >= interval * 1000 {
            check(c, &svc, &rule, t)?;
        }
    }
    Ok(())
}
pub fn start_monitor(db: Db) -> anyhow::Result<()> {
    let targets = std::sync::Arc::new(delivery::Targets::from_env()?);
    let worker = db.clone();
    tokio::spawn(async move {
        loop {
            match delivery::dispatch(&worker, targets.clone()).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => eprintln!("notification outbox: {e}"),
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    });
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            if let Err(e) = db.write(|c| check_due(c, now())).await {
                eprintln!("alarm evaluation: {e}");
            }
        }
    });
    Ok(())
}
