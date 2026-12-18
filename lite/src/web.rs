use crate::db::{Db, Filter};
use crate::query;
use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use serde_json::Value;

type Api = Result<Json<Value>, StatusCode>;

fn unavailable(e: anyhow::Error) -> StatusCode {
    eprintln!("query: {e}");
    StatusCode::SERVICE_UNAVAILABLE
}
impl Filter {
    fn range(&self) -> Result<(i64, i64), StatusCode> {
        let from = self
            .from
            .unwrap_or(0)
            .checked_mul(1_000_000)
            .ok_or(StatusCode::BAD_REQUEST)?;
        let to = self
            .to
            .unwrap_or(i64::MAX / 1_000_000)
            .checked_mul(1_000_000)
            .ok_or(StatusCode::BAD_REQUEST)?;
        if from >= to {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok((from, to))
    }
}
async fn traces(State(db): State<Db>, Query(f): Query<Filter>) -> Api {
    let (from, to) = f.range()?;
    let rows = db
        .read(move |c| query::traces(c, f, from, to))
        .await
        .map_err(unavailable)?;
    Ok(Json(Value::Array(rows)))
}
async fn trace(State(db): State<Db>, Path(id): Path<String>) -> Api {
    let data = db
        .read(move |c| query::trace(c, id))
        .await
        .map_err(unavailable)?;
    if data["spans"].as_array().is_some_and(Vec::is_empty) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(data))
}
async fn metrics(State(db): State<Db>, Query(f): Query<Filter>) -> Api {
    let (from, to) = f.range()?;
    let rows = db
        .read(move |c| query::metrics(c, f, from, to))
        .await
        .map_err(unavailable)?;
    Ok(Json(Value::Array(rows)))
}
async fn aggregate(State(db): State<Db>, Query(f): Query<Filter>) -> Api {
    if f.name.is_none() || f.service.is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (from, to) = f.range()?;
    let rows = db
        .read(move |c| query::aggregate(c, f, from, to))
        .await
        .map_err(unavailable)?;
    Ok(Json(Value::Array(rows)))
}
pub(crate) mod login;
mod logs;
mod pinpoint;
pub(crate) use login::configured;

#[derive(Clone)]
struct Problem(&'static str, String);
async fn api_errors(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let korean = req
        .headers()
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("ko"));
    let uri = req.uri().clone();
    let method = req.method().to_string();
    let cross_site = req.headers().get(header::ORIGIN).is_some_and(|origin| {
        let origin = origin.to_str().unwrap_or_default();
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        origin != format!("http://{host}") && origin != format!("https://{host}")
    });
    let mut result = if cross_site
        && (uri.path().starts_with("/api")
            || uri.path().starts_with("/admin/")
            || matches!(uri.path(), "/login" | "/logout"))
    {
        StatusCode::FORBIDDEN.into_response()
    } else {
        next.run(req).await
    };
    let status = result.status();
    if uri.path().starts_with("/api") && (status.is_client_error() || status.is_server_error()) {
        let mut has_password = false;
        let mut parameters = std::collections::BTreeMap::<String, Vec<String>>::new();
        if let Ok(Query(pairs)) = Query::<Vec<(String, String)>>::try_from_uri(&uri) {
            for (key, value) in pairs {
                if key == "password" {
                    has_password = true;
                } else {
                    parameters.entry(key).or_default().push(value);
                }
            }
        }
        let mut title = status.canonical_reason().unwrap_or("Error");
        let dynamic;
        let parts: Vec<_> = uri.path().trim_start_matches("/api/").split('/').collect();
        let detail = match (parts.as_slice(), method.as_str(), status) {
            (["admin", ..], _, StatusCode::FORBIDDEN)
                if !cross_site
                    && std::env::var("PINPOINT_ADMIN_PASSWORD")
                        .unwrap_or_default()
                        .is_empty() =>
            {
                "Admin API is disabled. Set admin.password to enable it"
            }
            (["admin", ..], _, StatusCode::BAD_REQUEST)
                if !has_password
                    && !std::env::var("PINPOINT_ADMIN_PASSWORD")
                        .unwrap_or_default()
                        .is_empty() =>
            {
                "Missing password"
            }
            (["admin", ..], _, StatusCode::FORBIDDEN) if !cross_site && has_password => {
                "Invalid password"
            }
            (["admin", "getInactiveAgents"], _, StatusCode::INTERNAL_SERVER_ERROR)
                if parameters
                    .get("durationDays")
                    .and_then(|v| v.first()?.parse::<u32>().ok())
                    .is_some_and(|d| d < 30) =>
            {
                if korean {
                    "getInactiveAgents.durationDays: 30 이상이어야 합니다"
                } else {
                    "getInactiveAgents.durationDays: must be greater than or equal to 30"
                }
            }
            (["agents"], "GET", StatusCode::BAD_REQUEST)
                if !parameters.contains_key("applicationName") =>
            {
                "Invalid request parameters."
            }
            (["agents"], "GET", StatusCode::BAD_REQUEST) => {
                "Invalid serviceType. ServiceType is required"
            }
            (["getAgentEvent"], "GET", StatusCode::NOT_FOUND) => "agent event not found",
            (["alarm", rest @ ..], "GET", StatusCode::NOT_FOUND) => {
                let mut detail = title;
                if let Some(pair) = rest.windows(2).find(|w| w[1].parse::<u64>().is_ok()) {
                    if let Some(resource) = ["Rule", "Channel", "Template"]
                        .iter()
                        .find(|r| r.eq_ignore_ascii_case(pair[0]))
                    {
                        title = "Alarm resource not found";
                        dynamic = format!("{resource} not found: {}", pair[1]);
                        detail = &dynamic;
                    }
                }
                detail
            }
            (["user"], "GET", StatusCode::INTERNAL_SERVER_ERROR) => {
                "This api need to collect condition for search."
            }
            (["transaction", "traceCallTree"], "GET", StatusCode::NOT_FOUND) => {
                "No static resource api/transaction/traceCallTree."
            }
            _ => title,
        };
        let (title, detail) = result
            .extensions()
            .get::<Problem>()
            .map_or((title, detail), |p| (p.0, p.1.as_str()));
        let body = serde_json::json!({"type":"about:blank","title":title,"status":status.as_u16(),
            "detail":detail,"instance":uri.path(),"method":method,"parameters":parameters,
            "hostname":std::env::var("HOSTNAME").unwrap_or_else(|_|"localhost".to_owned())});
        *result.body_mut() = axum::body::Body::from(body.to_string());
        result.headers_mut().remove(header::CONTENT_LENGTH);
        result.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/problem+json"),
        );
    }
    result
}

fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    include!(concat!(env!("OUT_DIR"), "/assets.rs"))
}
async fn frontend(uri: axum::http::Uri) -> Result<impl IntoResponse, StatusCode> {
    let path = uri.path();
    let (mime, data) = asset(path)
        .or_else(|| {
            if path.starts_with("/api") || path.starts_with("/assets/") || path.starts_with("/img/")
            {
                None
            } else {
                asset("/index.html")
            }
        })
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(([(header::CONTENT_TYPE, mime)], data))
}
// Upstream ErrorMockController exercises client handling of malformed responses.
async fn header_error() -> impl IntoResponse {
    (
        StatusCode::BAD_REQUEST,
        axum::response::Html(
            "<h1>HTTP Status 400 – Bad Request</h1><p>Request header is too large</p>",
        ),
    )
}
async fn incomplete_json() -> impl IntoResponse {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "text/json;charset=UTF-8")],
        r#"[{"index":0,"about":"incomplete"#,
    )
}
pub fn router() -> Router<Db> {
    pinpoint::routes()
        .merge(logs::routes())
        .merge(crate::collector::routes())
        .fallback(get(frontend))
        .route("/api/traces", get(traces))
        .route("/api/traces/:id", get(trace))
        .route("/api/metrics", get(metrics))
        .route("/api/metrics/minutes", get(aggregate))
        .route(
            "/api/logs",
            get(|State(db): State<Db>, Query(f): Query<Filter>| async move {
                let (from, to) = f.range()?;
                db.read(move |c| query::logs(c, &f, from, to))
                    .await
                    .map(Json)
                    .map_err(unavailable)
            }),
        )
        .layer(axum::middleware::from_fn(api_errors))
        .route("/api/errorTest/basicJsonError",get(|| async { (StatusCode::BAD_REQUEST, Json(serde_json::json!({"timestamp":chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).to_rfc3339(),"error":"Bad Request","status":400,"message":"basicJsonError","path":"/api/errorTest/basicJsonError"}))) }))
        .route("/api/errorTest/400requestHeader", get(header_error))
        .route("/api/errorTest/unterminatedJson", get(incomplete_json))
}
pub use pinpoint::start_monitor;

#[cfg(test)]
pub(crate) use pinpoint::check_due;
