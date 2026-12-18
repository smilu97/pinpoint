use super::*;
use axum::{
    extract::{FromRequest, Multipart, Request},
    http::Method,
    routing::{delete, post},
};
use rusqlite::{Connection, OptionalExtension};

pub fn routes() -> Router<Db> {
    Router::new()
        .route("/api/v2/services", get(services).post(services))
        .route("/api/v2/services/service", delete(services))
        .route("/api/user", get(items).post(items).put(items).delete(items))
        .route("/api/userGroup", get(items).post(items).delete(items))
        .route(
            "/api/userGroup/member",
            get(items).post(items).delete(items),
        )
        .route(
            "/api/application/webhook",
            get(items).post(items).put(items).delete(items),
        )
        .route(
            "/api/application/alarmRule",
            get(items).post(items).put(items).delete(items),
        )
        .route(
            "/api/application/alarmRule/includeWebhooks",
            post(items).put(items),
        )
        .route(
            "/api/application/alarmRule/checker",
            get(|| async { Json(CHECKERS) }),
        )
        .route("/api/admin/applications", delete(remove))
        .route("/api/admin/agents", delete(remove))
        .route("/api/isAvailableApplicationName", get(available))
        .route("/api/isAvailableAgentId", get(available))
        .route("/api/getAgentInstallationInfo", get(installation))
        .route("/api/bind", post(bind))
}
const CHECKERS: [&str; 6] = [
    "ERROR_RATE",
    "SLOW_RATE",
    "TOTAL_COUNT",
    "JVM_CPU_USAGE",
    "SYSTEM_CPU_USAGE",
    "HEAP_USAGE_RATE",
];

async fn installation() -> Json<Value> {
    Json(json!({"code":0,"message":{
        "version":"4.0.1",
        "downloadUrl":"https://github.com/pinpoint-apm/pinpoint/releases/download/v4.0.1/pinpoint-agent-4.0.1.tar.gz",
        "installationArgument":"-javaagent:${pinpointPath}/pinpoint-bootstrap-4.0.1.jar"
    }}))
}

async fn services(
    State(db): State<Db>,
    method: Method,
    Query(q): Query<Params>,
    body: Option<Json<Value>>,
) -> Api {
    if method == Method::GET {
        return db
            .read(|c| {
                let mut st =
                    c.prepare("SELECT name FROM services UNION SELECT 'DEFAULT' ORDER BY 1")?;
                let rows = st.query_map([], |r| r.get::<_, String>(0))?;
                Ok(json!(rows.collect::<Result<Vec<_>, _>>()?))
            })
            .await
            .map(Json)
            .map_err(unavailable);
    }
    let name = if method == Method::POST {
        body.as_ref().and_then(|v| v["serviceName"].as_str())
    } else {
        param(&q, "serviceName")
    }
    .filter(|s| valid(s, 64) && *s != "DEFAULT")
    .ok_or(StatusCode::BAD_REQUEST)?
    .to_string();
    let n = db
        .write(move |c| {
            Ok(if method == Method::POST {
                c.execute("INSERT OR IGNORE INTO services VALUES (?)", [name])?
            } else {
                c.execute("DELETE FROM services WHERE name=?1 AND NOT EXISTS(SELECT 1 FROM spans WHERE service=?1) AND NOT EXISTS(SELECT 1 FROM settings WHERE service=?1) AND NOT EXISTS(SELECT 1 FROM metrics WHERE service=?1)", [name])?
            })
        })
        .await
        .map_err(unavailable)?;
    if n == 0 {
        return Err(StatusCode::CONFLICT);
    }
    Ok(Json(json!({"result":"SUCCESS"})))
}
fn valid(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
async fn available(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    Query(q): Query<Params>,
) -> Api {
    let agent = uri.path().ends_with("AgentId");
    let name = param(&q, if agent { "agentId" } else { "applicationName" })
        .filter(|s| valid(s, 24))
        .ok_or(StatusCode::BAD_REQUEST)?
        .to_owned();
    let sql = if agent {
        "SELECT EXISTS(SELECT 1 FROM metadata WHERE kind='agent' AND json_extract(session,'$[2]')=?)"
    } else {
        "SELECT EXISTS(SELECT 1 FROM spans WHERE application=?)"
    };
    let exists: bool = db
        .read(move |c| Ok(c.query_row(sql, [name], |r| r.get(0))?))
        .await
        .map_err(unavailable)?;
    if exists {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Ok(Json(json!({"code":0,"message":"OK"})))
}
async fn remove(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    Query(q): Query<Params>,
) -> Result<&'static str, StatusCode> {
    let secret = std::env::var("PINPOINT_ADMIN_PASSWORD")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or(StatusCode::FORBIDDEN)?;
    if param(&q, "password") != Some(&secret) {
        return Err(StatusCode::FORBIDDEN);
    }
    let service = service_header(&headers)?.unwrap_or_else(|| "DEFAULT".into());
    let app = param(&q, "applicationName")
        .ok_or(StatusCode::BAD_REQUEST)?
        .to_owned();
    let agent = if uri.path().ends_with("/agents") {
        Some(
            param(&q, "agentId")
                .ok_or(StatusCode::BAD_REQUEST)?
                .to_owned(),
        )
    } else {
        None
    };
    let ty = param(&q, "serviceTypeName")
        .or_else(|| param(&q, "serviceTypeCode")?.parse().ok().map(kind))
        .ok_or(StatusCode::BAD_REQUEST)?
        .to_owned();
    db.write(move |tx| {
        let rows = inspector::registry(tx, &q, Some(&service))?;
        for row in rows {
            if row["serviceType"] == ty {
                tx.execute("DELETE FROM metadata WHERE kind='agent' AND json_extract(session,'$[0]')=? AND json_extract(session,'$[1]')=? AND json_extract(session,'$[2]')=?", params![service, app, row["agentId"].as_str()])?;
            }
        }
        if agent.is_none() {
            tx.execute("INSERT OR REPLACE INTO settings(service,kind,key,data) VALUES (?,'removed',?,?)", params![service, app, now().to_string()])?;
        }
        Ok(())
    })
    .await
    .map_err(unavailable)?;
    Ok("OK")
}

pub(super) fn load(c: &Connection, svc: &str, kind: &str) -> anyhow::Result<Vec<Value>> {
    let mut st = c.prepare("SELECT data FROM settings WHERE service=? AND kind=? ORDER BY id")?;
    let mut rows = st.query([svc, kind])?;
    let mut list = vec![];
    while let Some(r) = rows.next()? {
        list.push(serde_json::from_str(&r.get::<_, String>(0)?)?);
    }
    Ok(list)
}
pub(super) fn find(
    c: &Connection,
    svc: &str,
    kind: &str,
    key: &str,
) -> anyhow::Result<Option<Value>> {
    let item = c
        .query_row(
            "SELECT data FROM settings WHERE service=? AND kind=? AND key=?",
            [svc, kind, key],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    Ok(item.map(|s| serde_json::from_str(&s)).transpose()?)
}
pub(super) fn put(
    c: &Connection,
    svc: &str,
    kind: &str,
    key: &str,
    data: &Value,
) -> anyhow::Result<()> {
    c.execute("INSERT INTO settings(service,kind,key,data) VALUES (?,?,?,?) ON CONFLICT(service,kind,key) DO UPDATE SET data=excluded.data", params![svc, kind, key, data.to_string()])?;
    Ok(())
}
pub(super) fn erase(c: &Connection, svc: &str, kind: &str, key: &str) -> anyhow::Result<usize> {
    Ok(c.execute(
        "DELETE FROM settings WHERE service=? AND kind=? AND key=?",
        [svc, kind, key],
    )?)
}
pub(super) fn next(c: &Connection) -> anyhow::Result<i64> {
    Ok(c.query_row(
        "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name='settings'),0)+1",
        [],
        |r| r.get(0),
    )?)
}
fn field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
}
fn valid_user(v: &Value) -> bool {
    let get = |key: &str| v[key].as_str().unwrap_or("");
    let id = get("userId");
    let label = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '가'..='힣' | '.' | '-' | '_'))
    };
    let name = get("name");
    let dept = get("department");
    let phone = get("phoneNumber");
    let email = get("email");
    (4..=24).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        && (1..=30).contains(&name.chars().count())
        && label(name)
        && (dept.is_empty() || (3..=40).contains(&dept.chars().count()) && label(dept))
        && (phone.is_empty()
            || (3..=24).contains(&phone.len()) && phone.bytes().all(|b| b.is_ascii_digit()))
        && (email.is_empty()
            || email.len() <= 60
                && email.split_once('@').is_some_and(|(user, host)| {
                    valid(user, 60)
                        && host.rsplit_once('.').is_some_and(|(d, tld)| {
                            !d.is_empty()
                                && d.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                                && !tld.is_empty()
                                && tld.bytes().all(|b| b.is_ascii_alphabetic())
                        })
                }))
}

async fn items(
    State(db): State<Db>,
    OriginalUri(uri): OriginalUri,
    method: Method,
    headers: axum::http::HeaderMap,
    Query(q): Query<Params>,
    body: Option<Json<Value>>,
) -> Api {
    let kind = uri.path().rsplit('/').next().unwrap();
    let mut svc = service_header(&headers)?.unwrap_or_default();
    if matches!(kind, "user" | "userGroup" | "member") {
        svc.clear()
    }
    let kind = if kind == "includeWebhooks" {
        "alarmRule".to_owned()
    } else {
        kind.to_owned()
    };
    if method == Method::GET {
        return db
            .read(move |c| {
                let mut values = load(c, &svc, &kind)?;
                match kind.as_str() {
                    "user" => {
                        if let Some(id) = param(&q, "userId") {
                            values.retain(|v| v["userId"] == id);
                        }
                        if let Some(k) = param(&q, "searchKey") {
                            values.retain(|v| {
                                ["userId", "name", "department"].iter().any(|f| {
                                    field(v, f).is_some_and(|s| {
                                        s.to_lowercase().contains(&k.to_lowercase())
                                    })
                                })
                            });
                        }
                    }
                    "userGroup" => {
                        if let Some(id) = param(&q, "userGroupId") {
                            values.retain(|v| v["id"] == id);
                        }
                        if let Some(id) = param(&q, "userId") {
                            let members = load(c, &svc, "member")?;
                            values.retain(|v| {
                                members
                                    .iter()
                                    .any(|m| m["userGroupId"] == v["id"] && m["memberId"] == id)
                            });
                        }
                    }
                    "member" => {
                        values.retain(|v| v["userGroupId"].as_str() == param(&q, "userGroupId"));
                        for v in &mut values {
                            if let Some(user) =
                                find(c, &svc, "user", v["memberId"].as_str().unwrap_or(""))?
                            {
                                v["name"] = user["name"].clone();
                                v["department"] = user["department"].clone();
                            }
                        }
                    }
                    _ => {
                        if let Some(app) = param(&q, "applicationId") {
                            values.retain(|v| v["applicationId"] == app);
                        }
                        if let Some(id) = param(&q, "ruleId") {
                            let rule = find(c, &svc, "alarmRule", id)?.unwrap_or_default();
                            values.retain(|v| {
                                rule["webhookIds"]
                                    .as_array()
                                    .is_some_and(|ids| ids.contains(&v["webhookId"]))
                            });
                        }
                    }
                }
                Ok(json!(values))
            })
            .await
            .map(Json)
            .map_err(unavailable);
    }
    let Json(mut v) = body.ok_or(StatusCode::BAD_REQUEST)?;
    if !v.is_object() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if uri.path().ends_with("includeWebhooks") {
        let ids = v["webhookIds"].take();
        v = v["rule"].take();
        if !v.is_object() || !ids.is_array() {
            return Err(StatusCode::BAD_REQUEST);
        }
        v["webhookIds"] = ids;
    }
    let id = match kind.as_str() {
        "user" => "userId",
        "userGroup" => "id",
        "webhook" => "webhookId",
        "alarmRule" => "ruleId",
        _ => "memberId",
    };
    let create = method == Method::POST;
    let key = if create && matches!(id, "webhookId" | "ruleId") {
        String::new()
    } else {
        field(&v, id).ok_or(StatusCode::BAD_REQUEST)?.to_owned()
    };
    if kind == "member" && field(&v, "userGroupId").is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if method != Method::DELETE {
        if kind == "user" && !valid_user(&v) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let required: &[&str] = match kind.as_str() {
            "webhook" => &["url", "alias", "applicationId"],
            "alarmRule" => &["applicationId", "checkerName"],
            "user" => &["name"],
            _ => &[],
        };
        if required.iter().any(|k| field(&v, k).is_none()) {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    let res = db
        .write(move |c| {
            let number = next(c)?.to_string();
            let key = if kind == "member" {
                json!([v["userGroupId"], key]).to_string()
            } else if key.is_empty() {
                number.clone()
            } else {
                key
            };
            let old = find(c, &svc, &kind, &key)?;
            if create && old.is_some() {
                return Ok(Err(StatusCode::CONFLICT));
            }
            if !create && old.is_none() {
                return Ok(Err(StatusCode::NOT_FOUND));
            }
            if method == Method::DELETE {
                erase(c, &svc, &kind, &key)?;
                if kind == "alarmRule" {
                    alarm::remove_rule(c, &svc, &key)?;
                }
                if matches!(kind.as_str(), "user" | "userGroup") {
                    let path = if kind == "user" { "$.memberId" } else { "$.userGroupId" };
                    c.execute("DELETE FROM settings WHERE service=? AND kind='member' AND json_extract(data,?)=?", params![svc, path, key])?;
                }
            } else {
                if kind == "member" {
                    for (kind, k) in [("user", "memberId"), ("userGroup", "userGroupId")] {
                        if find(c, &svc, kind, field(&v, k).unwrap())?.is_none() {
                            return Ok(Err(StatusCode::NOT_FOUND));
                        }
                    }
                }
                if matches!(kind.as_str(), "member" | "userGroup") {
                    v["number"] = json!(number);
                }
                if matches!(id, "webhookId" | "ruleId") {
                    v[id] = json!(key);
                }
                if kind == "alarmRule" {
                    let Some(rule) = alarm::legacy(&v) else { return Ok(Err(StatusCode::BAD_REQUEST)) };
                    alarm::check(c, &svc, &rule, now())?;
                }
                put(c, &svc, &kind, &key, &v)?;
                if kind == "userGroup" {
                    if let Some(user) = field(&v, "userId") {
                        if find(c, &svc, "user", user)?.is_some() {
                            put(
                                c,
                                &svc,
                                "member",
                                &json!([key, user]).to_string(),
                                &json!({"userGroupId":key,"memberId":user,"number":number}),
                            )?;
                        }
                    }
                }
            }
            if kind=="user"{return Ok(Ok(json!({"result":"SUCCESS"})));}
            Ok(Ok(json!({"result":"SUCCESS",(id):v[id]})))
        })
        .await
        .map_err(unavailable)??;
    Ok(Json(res))
}

async fn bind(req: Request) -> Api {
    let args: Params = if req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|s| s.starts_with("application/x-www-form-urlencoded"))
    {
        axum::Form::from_request(req, &())
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?
            .0
    } else {
        let mut form = Multipart::from_request(req, &())
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let mut args = Params::new();
        while let Some(f) = form
            .next_field()
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?
        {
            if let Some(name) = f.name() {
                args.insert(
                    name.into(),
                    f.text().await.map_err(|_| StatusCode::BAD_REQUEST)?,
                );
            }
        }
        args
    };
    let read = |k: &str| {
        args.get(k)
            .map(String::as_str)
            .ok_or(StatusCode::BAD_REQUEST)
    };
    let ty = read("type")?.to_ascii_lowercase();
    if !matches!(ty.as_str(), "sql" | "mongojson") {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Json(
        json!({"bindedQuery":substitute(read("metaData")?,read("bind")?,ty=="mongojson")}),
    ))
}
fn substitute(query: &str, bind: &str, mongo: bool) -> String {
    if bind.is_empty() {
        return query.into();
    }
    let mut args = vec![];
    let mut s = String::new();
    let mut input = bind.chars().peekable();
    while let Some(c) = input.next() {
        if c != ',' {
            s.push(c)
        } else if input.next_if_eq(&',').is_some() {
            s.push(',')
        } else {
            input.next_if_eq(&' ');
            args.push(std::mem::take(&mut s));
        }
    }
    args.push(s);
    let mut values = args.into_iter();
    let mut rest = query;
    let mut out = String::new();
    while !rest.is_empty() {
        if mongo && rest.starts_with("\"?\"") && !rest[3..].trim_start().starts_with(':') {
            out.push_str(&values.next().unwrap_or_else(|| "\"?\"".into()));
            rest = &rest[3..];
            continue;
        }
        if !mongo && (rest.starts_with("--") || rest.starts_with("//") || rest.starts_with("/*")) {
            let end = if rest.starts_with("/*") { "*/" } else { "\n" };
            let len = rest.find(end).map_or(rest.len(), |i| i + end.len());
            out.push_str(&rest[..len]);
            rest = &rest[len..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        rest = &rest[ch.len_utf8()..];
        if ch == '?' && !mongo {
            if let Some(v) = values.next() {
                out.push_str(&format!("'{v}'"));
            } else {
                out.push('?');
            }
            continue;
        }
        out.push(ch);
        if ch == '\'' || ch == '"' {
            while let Some(x) = rest.chars().next() {
                out.push(x);
                rest = &rest[x.len_utf8()..];
                if x == ch {
                    break;
                }
            }
        }
    }
    out
}
