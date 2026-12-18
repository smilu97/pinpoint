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
                Json(
                    [PRESETS[1], PRESETS[0]]
                        .map(|p| serde_json::from_str::<Value>(p).expect("upstream preset")),
                )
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
    let catalog: Value =
        serde_json::from_str(include_str!("alarm/catalog.json")).expect("alarm catalog");
    if uri.path().ends_with("metrics") {
        let key = param(&q, "dataSource").ok_or(StatusCode::BAD_REQUEST)?;
        return catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["value"] == key)
            .map(|v| Json(v["metrics"].clone()))
            .ok_or(StatusCode::BAD_REQUEST);
    }
    Ok(Json(catalog))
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
) -> Result<axum::response::Response, StatusCode> {
    let scope = service_header(&headers)?.unwrap_or_default();
    let path = uri.path().trim_start_matches("/api/alarm/").to_owned();
    let data = body.map(|v| v.0).unwrap_or_default();
    if method == Method::GET {
        let result = db
            .read(move |c| read(c, &scope, &path, &q))
            .await
            .map_err(unavailable)?;
        return result
            .map(|v| Json(v).into_response())
            .ok_or(StatusCode::NOT_FOUND);
    }
    let status = match method {
        Method::POST => StatusCode::CREATED,
        Method::DELETE => StatusCode::NO_CONTENT,
        _ => StatusCode::OK,
    };
    let components: Vec<_> = path.split('/').collect();
    if let ["channel", target, id, ch] = components.as_slice() {
        let (target, id, ch) = (target.to_string(), id.to_string(), ch.to_string());
        if id.parse::<u64>().is_err() || ch.parse::<u64>().is_err() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let result = db
            .write(move |c| {
                if target == "rule" {
                    for key in ["applicationName", "applicationType"] {
                        if param(&q, key).is_none() {
                            return Ok(Err((
                                StatusCode::BAD_REQUEST,
                                "Bad Request",
                                format!("Required parameter '{key}' is not present."),
                            )));
                        }
                    }
                }
                let parent = find(c, &scope, &target, &id)?.filter(|v| {
                    target != "rule"
                        || ["applicationName", "applicationType"]
                            .iter()
                            .all(|k| v[*k].as_str() == param(&q, k))
                });
                let Some(parent) = parent else {
                    let label = if target == "rule" { "Rule" } else { "Template" };
                    return Ok(Err((
                        StatusCode::NOT_FOUND,
                        "Not Found",
                        format!("{label} not found: {id}"),
                    )));
                };
                if target == "rule" && !parent["templateId"].is_null() {
                    return Ok(Err((
                        StatusCode::BAD_REQUEST,
                        "Validation failed",
                        format!("Template-linked rule channels cannot be customized: ruleId={id}"),
                    )));
                }
                if find(c, &scope, "channel", &ch)?.is_none() {
                    return Ok(Err((
                        StatusCode::NOT_FOUND,
                        "Not Found",
                        format!("Channel not found: {ch}"),
                    )));
                }
                let key = format!("{target}/{id}/{ch}");
                if method == Method::DELETE {
                    erase(c, &scope, "link", &key)?;
                } else {
                    put(c, &scope, "link", &key, &json!(true))?;
                }
                Ok(Ok(()))
            })
            .await
            .map_err(unavailable)?;
        return Ok(match result {
            Ok(()) => status.into_response(),
            Err((status, title, detail)) => {
                (status, axum::Extension(Problem(title, detail))).into_response()
            }
        });
    }
    let result = db
        .write(move |c| {
            let mut result = change(c, &scope, &path, &q, method, data)?;
            if status == StatusCode::CREATED {
                if let Some(v) = result.as_mut() {
                    if v.is_object() {
                        *v = describe(c, &scope, &path, v.take(), true)?;
                    } else if let Some(rules) = v.as_array_mut() {
                        for rule in rules {
                            for key in [
                                "name",
                                "description",
                                "severity",
                                "templateId",
                                "templateName",
                                "templateItemName",
                                "checkIntervalSec",
                                "actionIntervalSec",
                                "conditions",
                                "filters",
                                "updatedAt",
                            ] {
                                rule[key] = Value::Null;
                            }
                            rule.as_object_mut().unwrap().remove("templateItem");
                            rule.as_object_mut().unwrap().remove("localConfig");
                        }
                    }
                }
            }
            Ok(result)
        })
        .await
        .map_err(unavailable)?;
    let value = result.ok_or(StatusCode::BAD_REQUEST)?;
    if status == StatusCode::CREATED && !value.is_null() {
        Ok((status, Json(value)).into_response())
    } else {
        Ok(status.into_response())
    }
}
fn describe(
    c: &Connection,
    svc: &str,
    kind: &str,
    mut v: Value,
    created: bool,
) -> anyhow::Result<Value> {
    let id = v["id"].to_string();
    let number = |sql: &str| -> anyhow::Result<i64> {
        Ok(c.query_row(sql, params![svc, id], |r| r.get(0))?)
    };
    if created {
        v["updatedAt"] = Value::Null;
    }
    match kind {
        "template" => {
            v.as_object_mut()
                .unwrap()
                .entry("description")
                .or_insert(Value::Null);
            v["channelCount"]=json!(number("SELECT count(*) FROM settings WHERE service=?1 AND kind='link' AND key LIKE 'template/'||?2||'/%'")?);
            let rules: Vec<_> = load(c, svc, "rule")?
                .into_iter()
                .filter(|r| r["templateId"] == v["id"])
                .collect();
            v["usedRuleCount"] = json!(rules.len());
            v["enabledUsedRuleCount"] =
                json!(rules.iter().filter(|r| r["enabled"] == true).count());
            v["usedApplicationCount"] = json!(rules
                .iter()
                .map(|r| (&r["applicationName"], &r["applicationType"]))
                .collect::<HashSet<_>>()
                .len());
            let time = v["updatedAt"].clone();
            for item in v["items"].as_array_mut().into_iter().flatten() {
                let used: Vec<_> = rules
                    .iter()
                    .filter(|r| r["templateItemId"] == item["id"])
                    .collect();
                item["usedRuleCount"] = json!(used.len());
                item["enabledUsedRuleCount"] =
                    json!(used.iter().filter(|r| r["enabled"] == true).count());
                item["updatedAt"] = time.clone();
            }
        }
        "channel" => {
            for field in ["config", "webhookAlias", "webhookUrl"] {
                v.as_object_mut()
                    .unwrap()
                    .entry(field)
                    .or_insert(Value::Null);
            }
            v["templateCount"]=json!(number("SELECT count(*) FROM settings WHERE service=?1 AND kind='link' AND key LIKE 'template/%/'||?2")?);
            let (all,enabled):(i64,i64)=c.query_row("SELECT count(*),coalesce(sum(json_extract(r.data,'$.enabled')),0) FROM settings r WHERE r.service=?1 AND r.kind='rule' AND EXISTS(SELECT 1 FROM settings l WHERE l.service=?1 AND l.kind='link' AND l.key IN ('rule/'||r.key||'/'||?2,'template/'||json_extract(r.data,'$.templateId')||'/'||?2))",params![svc,id],|r|Ok((r.get(0)?,r.get(1)?)))?;
            v["affectedRuleCount"] = json!(all);
            v["enabledAffectedRuleCount"] = json!(enabled);
            if !created && matches!(v["methodType"].as_str(), Some("EMAIL" | "SMS")) {
                v["recipientCount"]=json!(c.query_row("SELECT count(*) FROM settings WHERE service='' AND kind='member' AND json_extract(data,'$.userGroupId')=?", [v["destination"].as_str().unwrap_or("")],|r|r.get::<_,i64>(0))?);
            }
        }
        "rule" => {
            for key in [
                "templateId",
                "templateName",
                "templateItemId",
                "templateItemName",
            ] {
                v.as_object_mut().unwrap().entry(key).or_insert(Value::Null);
            }
            v.as_object_mut()
                .unwrap()
                .entry("overrideKeys")
                .or_insert(json!([]));
            if v["localConfig"].is_null() {
                v.as_object_mut().unwrap().remove("localConfig");
            }
            if let Some(parent) = v["templateId"].as_i64() {
                if let Some(template) = find(c, svc, "template", &parent.to_string())? {
                    if let Some(item) = template["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|it| it["id"] == v["templateItemId"])
                    {
                        // Nested DTOs omit the usage query performed on the template screen.
                        v["templateItem"] = item.clone();
                        v["templateItem"]["updatedAt"] = template["updatedAt"].clone();
                        v["templateItem"]["usedRuleCount"] = json!(0);
                        v["templateItem"]["enabledUsedRuleCount"] = json!(0);
                    }
                }
            } else if !created {
                let mut local = json!({"ruleId":v["id"],"empty":false});
                for k in [
                    "name",
                    "description",
                    "severity",
                    "checkIntervalSec",
                    "actionIntervalSec",
                    "conditions",
                    "filters",
                ] {
                    local[k] = v[k].clone();
                }
                v["localConfig"] = local;
            }
        }
        _ => {}
    }
    Ok(v)
}
fn read(c: &Connection, svc: &str, path: &str, q: &Params) -> anyhow::Result<Option<Value>> {
    let parts: Vec<_> = path.split('/').collect();
    let kind = parts[0];
    match parts.as_slice() {
        ["rule", id, "history"] => {
            if find(c, svc, "rule", id)?.is_none() {
                return Ok(None);
            }
            let mut list = load(c, svc, &format!("history/{id}"))?;
            list.reverse();
            list.truncate(param(q, "limit").and_then(|s| s.parse().ok()).unwrap_or(50));
            Ok(Some(json!(list)))
        }
        ["rule", id, "state"] => find(c, svc, "state", id),
        ["channel", target, id] => {
            if find(c, svc, target, id)?.is_none() {
                return Ok(None);
            }
            let mut channels = vec![];
            for channel in load(c, svc, "channel")? {
                let key = format!("{target}/{id}/{}", channel["id"]);
                if find(c, svc, "link", &key)?.is_some() {
                    channels.push(describe(c, svc, "channel", channel, false)?)
                }
            }
            Ok(Some(json!(channels)))
        }
        [_, id] => find(c, svc, kind, id)?
            .map(|v| describe(c, svc, kind, v, false))
            .transpose(),
        _ => {
            let mut list = load(c, svc, kind)?;
            if kind == "rule" {
                list.retain(|r| {
                    ["applicationName", "applicationType"]
                        .iter()
                        .all(|k| param(q, k).is_none_or(|s| r[*k] == s))
                })
            }
            for item in &mut list {
                *item = describe(c, svc, kind, item.take(), false)?;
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
    if kind == "rule" && method == Method::POST {
        put(
            c,
            svc,
            "state",
            &id.to_string(),
            &json!({"ruleId":id,"status":"NORMAL","lastCheckedAt":null,"lastFiredAt":null,"lastNotificationEnqueuedAt":null,"lastNotifiedAt":null,"nextCheckAt":stamp(now()+1000),"firing":false,"checkFailed":false}),
        )?;
    } else if kind == "rule" {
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
    let outgoing = rule["dataSource"] == "APPLICATION_OUT_CALL";
    let response = outgoing || rule["dataSource"] == "APPLICATION_RESPONSE";
    let agg = match cond["aggregation"].as_str() {
        Some("MAX") => "max",
        Some("MIN") => "min",
        Some("SUM") => "sum",
        _ => "avg",
    };
    let expr=match metric {
        "error_count"=>"coalesce(sum(error),0)",
        "slow_count"=>"coalesce(sum(error=0 and duration_ns>3000000000),0)",
        "file_descriptor_count"=>"json_extract(payload,'$.point.file_descriptor.open_file_descriptor_count')",
        "error_rate"=>"avg(error)*100",
        "slow_rate"=>"avg(error=0 and duration_ns>3000000000)*100",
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
        "error_count"
            | "slow_count"
            | "error_rate"
            | "slow_rate"
            | "apdex_score"
            | "total_count"
            | "response_time"
    );
    if response != span_metric {
        return Ok(None);
    }
    let mut sql = if outgoing {
        format!("SELECT {expr} FROM (SELECT s.service,json_extract(e.value,'$.end_elapsed')*1000000 duration_ns,
            json_extract(e.value,'$.exception_info') IS NOT NULL error,
            json_extract(e.value,'$.next_event.field.MessageEvent.destination_id') callee,
            json_extract(e.value,'$.next_event.field.MessageEvent.end_point') callee_host
            FROM web_spans s,json_each(s.payload,'$.span_event') e
            WHERE s.application=?1 AND s.accepted_ms BETWEEN ?2 AND ?3) WHERE callee IS NOT NULL")
    } else if response {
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
            Some("callee") if outgoing => "callee",
            Some("callee_host") if outgoing => "callee_host",
            _ if outgoing => return Ok(None),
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
    state["nextCheckAt"] = json!(stamp(
        t + rule["checkIntervalSec"]
            .as_i64()
            .unwrap_or(60)
            .clamp(1, 31536000)
            * 1000
    ));
    state["firing"] = json!(status == "FIRING");
    state["checkFailed"] = json!(status == "CHECK_FAILED");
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
    let name = v["checkerName"].as_str()?.replace(' ', "_");
    let base = name.trim_end_matches("_TO_CALLEE");
    let (mut source, metric) = match base {
        "JVM_CPU_USAGE" | "JVM_CPU_USAGE_RATE" => ("AGENT_STAT", "jvm_cpu_usage_rate".into()),
        "SYSTEM_CPU_USAGE" | "SYSTEM_CPU_USAGE_RATE" => {
            ("AGENT_STAT", "system_cpu_usage_rate".into())
        }
        "DEADLOCK_OCCURRENCE" => ("AGENT_EVENT", "deadlock_count".to_string()),
        "HEAP_USAGE_RATE" | "DATASOURCE_CONNECTION_USAGE_RATE" | "FILE_DESCRIPTOR_COUNT" => {
            ("AGENT_STAT", base.to_lowercase())
        }
        "ERROR_COUNT" | "SLOW_COUNT" | "TOTAL_COUNT" | "APDEX_SCORE" | "SLOW_RATE"
        | "ERROR_RATE" => ("APPLICATION_RESPONSE", base.to_lowercase()),
        _ => return None,
    };
    if name != base {
        source = "APPLICATION_OUT_CALL";
    }
    Some(
        json!({"legacy":v,"id":v["ruleId"].as_str()?.parse::<i64>().ok()?,"name":v["checkerName"],
        "applicationName":v["applicationId"],"dataSource":source,"enabled":true,
        "conditions":{"metric":metric,"op":if base=="APDEX_SCORE"{"<="}else{">="},"threshold":v["threshold"].as_f64().or_else(||v["threshold"].as_str()?.parse().ok())?,"windowSec":300}}),
    )
}
pub(crate) fn check_due(c: &Connection, t: i64) -> anyhow::Result<()> {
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
        if last == 0
            && prev["nextCheckAt"]
                .as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .is_some_and(|d| d.timestamp_millis() > t)
        {
            continue;
        }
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
