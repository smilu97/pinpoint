use crate::db::*;
use anyhow::{ensure, Result};
use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use opentelemetry_proto::tonic::{
    collector::{logs::v1::*, metrics::v1::*, trace::v1::*},
    common::v1::any_value,
    metrics::v1::{metric::Data, number_data_point},
    resource::v1::Resource,
};
use prost::Message;
use rusqlite::Transaction;
use serde::de::DeserializeOwned;
use serde_json::json;
use tonic::{Request, Status};

fn label(r: &Option<Resource>, key: &str) -> Option<String> {
    r.as_ref()?.attributes.iter().find_map(|kv| {
        if kv.key != key {
            return None;
        }
        match kv.value.as_ref()?.value.as_ref()? {
            any_value::Value::StringValue(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        }
    })
}
fn service(r: &Option<Resource>) -> String {
    label(r, "pinpoint.serviceName")
        .or_else(|| label(r, "service.name"))
        .unwrap_or_else(|| "unknown_service".into())
}
fn id(bytes: &[u8], size: usize) -> Result<String> {
    ensure!(
        bytes.len() == size && bytes.iter().any(|b| *b != 0),
        "invalid ID"
    );
    Ok(hex::encode(bytes))
}
fn optional_id(bytes: &[u8], size: usize) -> Result<Option<String>> {
    if bytes.is_empty() {
        Ok(None)
    } else {
        Ok(Some(id(bytes, size)?))
    }
}
fn timestamp(ns: u64) -> Result<i64> {
    if ns == 0 {
        Ok(now_ns())
    } else {
        Ok(i64::try_from(ns)?)
    }
}

fn traces(tx: &Transaction, req: ExportTraceServiceRequest) -> Result<()> {
    for group in req.resource_spans {
        let service = service(&group.resource);
        let app = label(&group.resource, "service.name").unwrap_or_else(|| service.clone());
        for scope in group.scope_spans {
            for s in scope.spans {
                ensure!(
                    s.end_time_unix_nano >= s.start_time_unix_nano,
                    "negative span duration"
                );
                tx.append_span(Span {
                    trace_id: id(&s.trace_id, 16)?,
                    span_id: id(&s.span_id, 8)?,
                    parent_id: optional_id(&s.parent_span_id, 8)?,
                    service: service.clone(),
                    application: app.clone(),
                    name: s.name.clone(),
                    start_ns: timestamp(s.start_time_unix_nano)?,
                    duration_ns: (s.end_time_unix_nano - s.start_time_unix_nano).try_into()?,
                    error: s.status.as_ref().is_some_and(|st| st.code == 2),
                    payload: json!({"span":s,"resource":group.resource,"scope":scope.scope}),
                    session: None,
                })?;
            }
        }
    }
    Ok(())
}
fn logs(tx: &Transaction, req: ExportLogsServiceRequest) -> Result<()> {
    for group in req.resource_logs {
        let service = service(&group.resource);
        for scope in group.scope_logs {
            for l in scope.log_records {
                let body = match l.body.as_ref().and_then(|b| b.value.as_ref()) {
                    Some(any_value::Value::StringValue(s)) => s.clone(),
                    Some(v) => serde_json::to_string(v)?,
                    None => String::new(),
                };
                tx.append_log(Log {
                    service: service.clone(),
                    body,
                    severity: l.severity_number,
                    time_ns: timestamp(if l.time_unix_nano == 0 {
                        l.observed_time_unix_nano
                    } else {
                        l.time_unix_nano
                    })?,
                    trace_id: optional_id(&l.trace_id, 16)?,
                    span_id: optional_id(&l.span_id, 8)?,
                    payload: json!({"record":l,"resource":group.resource,"scope":scope.scope,
                        "host":label(&group.resource,"host.name"),"file":l.attributes.iter().find(|a|matches!(a.key.as_str(),"log.file.name"|"log.file.path")).and_then(|a|a.value.as_ref()?.value.as_ref()).and_then(|v|if let any_value::Value::StringValue(s)=v{Some(s)}else{None})}),
                })?;
            }
        }
    }
    Ok(())
}
fn metrics(tx: &Transaction, req: ExportMetricsServiceRequest) -> Result<()> {
    for group in req.resource_metrics {
        let service = service(&group.resource);
        for scope in group.scope_metrics {
            for mut m in scope.metrics {
                let data = m
                    .data
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("missing metric data"))?;
                let mut info = json!({"metric":m,"resource":group.resource,"scope":scope.scope,
                    "application": label(&group.resource,"service.name").unwrap_or_else(||service.clone()),
                    "agent": label(&group.resource,"pinpoint.agentId").or_else(||label(&group.resource,"service.instance.id")),
                    "version":label(&group.resource,"pinpoint.metric.version").unwrap_or_default(),
                    "host":label(&group.resource,"host.name")});
                let (kind, temporality, monotonic) = match &data {
                    Data::Gauge(_) => ("gauge", 0, false),
                    Data::Sum(s) => ("sum", s.aggregation_temporality, s.is_monotonic),
                    Data::Histogram(h) => ("histogram", h.aggregation_temporality, false),
                    Data::ExponentialHistogram(h) => {
                        ("exponentialHistogram", h.aggregation_temporality, false)
                    }
                    Data::Summary(_) => ("summary", 0, false),
                };
                info["kind"] = json!(kind);
                info["temporality"] = json!(temporality);
                info["monotonic"] = json!(monotonic);
                let mut save = |ns, value, point| -> Result<()> {
                    info["point"] = point;
                    tx.append_metric(Metric {
                        service: service.clone(),
                        name: m.name.clone(),
                        time_ns: timestamp(ns)?,
                        value,
                        payload: info.clone(),
                    })
                };
                match data {
                    Data::Gauge(opentelemetry_proto::tonic::metrics::v1::Gauge { data_points })
                    | Data::Sum(opentelemetry_proto::tonic::metrics::v1::Sum {
                        data_points, ..
                    }) => {
                        for p in data_points {
                            let value = p.value.map(|v| match v {
                                number_data_point::Value::AsInt(i) => i as f64,
                                number_data_point::Value::AsDouble(d) => d,
                            });
                            ensure!(value.is_some() || p.flags & 1 != 0, "missing numeric value");
                            save(p.time_unix_nano, value, json!(p))?;
                        }
                    }
                    Data::Histogram(h) => {
                        for p in h.data_points {
                            save(p.time_unix_nano, None, json!(p))?
                        }
                    }
                    Data::ExponentialHistogram(h) => {
                        for p in h.data_points {
                            save(p.time_unix_nano, None, json!(p))?
                        }
                    }
                    Data::Summary(s) => {
                        for p in s.data_points {
                            save(p.time_unix_nano, None, json!(p))?
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn failure(e: anyhow::Error) -> Status {
    eprintln!("collector: {e}");
    if e.is::<rusqlite::Error>()
        || e.is::<tokio::time::error::Elapsed>()
        || e.is::<tokio::sync::oneshot::error::RecvError>()
        || e.is::<tokio::sync::mpsc::error::SendError<()>>()
        || e.is::<tokio::task::JoinError>()
    {
        Status::unavailable("storage unavailable")
    } else {
        Status::invalid_argument("invalid telemetry")
    }
}

macro_rules! export {
    ($module:ident,$trait:ident,$request:ty,$response:ty,$save:ident) => {
        #[tonic::async_trait]
        impl $module::$trait for Db {
            async fn export(
                &self,
                req: Request<$request>,
            ) -> Result<tonic::Response<$response>, Status> {
                self.ingest(move |tx| $save(tx, req.into_inner()))
                    .await
                    .map_err(failure)?;
                Ok(tonic::Response::new(Default::default()))
            }
        }
    };
}
export!(
    trace_service_server,
    TraceService,
    ExportTraceServiceRequest,
    ExportTraceServiceResponse,
    traces
);
export!(
    logs_service_server,
    LogsService,
    ExportLogsServiceRequest,
    ExportLogsServiceResponse,
    logs
);
export!(
    metrics_service_server,
    MetricsService,
    ExportMetricsServiceRequest,
    ExportMetricsServiceResponse,
    metrics
);

// OTLP JSON encodes 64-bit numbers as decimal strings. The generated
// histogram and numeric oneof fields expect JSON numbers instead.
fn normalize_numbers(v: &mut serde_json::Value, key: &str) -> Result<()> {
    use serde_json::Value;
    match v {
        Value::Object(map) => {
            for (k, item) in map {
                let context =
                    if k == "dataPoints" && matches!(key, "summary" | "exponentialHistogram") {
                        key
                    } else {
                        k
                    };
                normalize_numbers(item, context)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                if matches!(key, "summary" | "exponentialHistogram") {
                    // These generated point types lack serde(default).
                    use opentelemetry_proto::tonic::metrics::v1::{
                        ExponentialHistogramDataPoint, SummaryDataPoint,
                    };
                    let defaults = if key == "summary" {
                        json!(SummaryDataPoint::default())
                    } else {
                        json!(ExponentialHistogramDataPoint::default())
                    };
                    let map = item
                        .as_object_mut()
                        .ok_or_else(|| anyhow::anyhow!("invalid data point"))?;
                    for (k, v) in defaults.as_object().unwrap() {
                        map.entry(k).or_insert_with(|| v.clone());
                    }
                    for side in ["positive", "negative"] {
                        if let Some(bucket) = map.get_mut(side).and_then(Value::as_object_mut) {
                            bucket.entry("offset").or_insert(json!(0));
                            bucket.entry("bucketCounts").or_insert(json!([]));
                        }
                    }
                    for field in ["timeUnixNano", "startTimeUnixNano"] {
                        if let Some(Value::String(ns)) = item.get(field) {
                            item[field] = json!(ns.parse::<u64>()?);
                        }
                    }
                }
                normalize_numbers(item, key)?;
            }
        }
        Value::String(s) if matches!(key, "count" | "zeroCount" | "bucketCounts") => {
            *v = json!(s.parse::<u64>()?)
        }
        Value::String(s) if key == "asInt" => *v = json!(s.parse::<i64>()?),
        _ => {}
    }
    Ok(())
}

async fn receive<T: Message + Default + DeserializeOwned + 'static>(
    db: Db,
    headers: HeaderMap,
    body: Bytes,
    save: fn(&Transaction, T) -> Result<()>,
) -> Response {
    let mime = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    let json = match mime {
        "application/json" => true,
        "application/x-protobuf" => false,
        _ => return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response(),
    };
    let result = db
        .ingest(move |tx| {
            let req = if json {
                let mut data = serde_json::from_slice(&body)?;
                normalize_numbers(&mut data, "")?;
                serde_json::from_value(data)?
            } else {
                T::decode(body)?
            };
            save(tx, req)
        })
        .await;
    match result {
        Ok(()) => (
            [(header::CONTENT_TYPE, mime.to_owned())],
            if json { "{}" } else { "" },
        )
            .into_response(),
        Err(e) => {
            if failure(e).code() == tonic::Code::Unavailable {
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            } else {
                StatusCode::BAD_REQUEST.into_response()
            }
        }
    }
}
async fn telegraf(
    State(db): State<Db>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Result<StatusCode, StatusCode> {
    let bad = StatusCode::BAD_REQUEST;
    let group = headers
        .get("hostGroupName")
        .and_then(|v| v.to_str().ok())
        .filter(|s| {
            s.len() <= 255
                && s.starts_with(|c: char| c.is_ascii_alphanumeric())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .ok_or(bad)?
        .to_owned();
    let mut samples = vec![];
    for metric in body["metrics"].as_array().ok_or(bad)? {
        let host = metric["tags"]["host"]
            .as_str()
            .filter(|s| {
                s.starts_with(|c: char| c.is_ascii_lowercase())
                    && s.len() <= 256
                    && s.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)
                    })
            })
            .ok_or(bad)?;
        let name = metric["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(bad)?;
        let time_ns = metric["timestamp"]
            .as_i64()
            .filter(|t| *t > 0)
            .and_then(|t| t.checked_mul(1000000000))
            .ok_or(bad)?;
        let tags = metric["tags"]
            .as_object()
            .ok_or(bad)?
            .iter()
            .filter(|(k, _)| k.as_str() != "host")
            .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
            .collect::<Vec<_>>()
            .join(",");
        for (field, v) in metric["fields"].as_object().ok_or(bad)? {
            let Some(value) = v.as_f64() else { continue };
            if samples.len() >= 10000 {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            samples.push(Metric {
                service: group.clone(),
                name: format!("{name}.{field}"),
                time_ns,
                value: Some(value),
                payload: json!({"telegraf":true,"host":host,"tags":tags}),
            });
        }
    }
    if samples.is_empty() {
        return Err(bad);
    }
    db.ingest(move |tx| {
        for sample in samples {
            tx.append_metric(sample)?;
        }
        Ok(())
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(StatusCode::OK)
}
pub fn http() -> Router<Db> {
    Router::new()
        .route("/telegraf", post(telegraf))
        .route(
            "/opentelemetry",
            post(|State(db): State<Db>, h: HeaderMap, b: Bytes| receive(db, h, b, metrics)),
        )
        .route(
            "/v1/traces",
            post(|State(db): State<Db>, h: HeaderMap, b: Bytes| receive(db, h, b, traces)),
        )
        .route(
            "/v1/metrics",
            post(|State(db): State<Db>, h: HeaderMap, b: Bytes| receive(db, h, b, metrics)),
        )
        .route(
            "/v1/logs",
            post(|State(db): State<Db>, h: HeaderMap, b: Bytes| receive(db, h, b, logs)),
        )
}
