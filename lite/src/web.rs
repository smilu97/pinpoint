use crate::db::{Db, Filter};
use crate::query;
use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::Html,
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
pub fn router() -> Router<Db> {
    Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../web/index.html")) }),
        )
        .route(
            "/lite.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/dist/lite.js"),
                )
            }),
        )
        .route(
            "/lite.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../web/dist/lite.css"),
                )
            }),
        )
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
}
