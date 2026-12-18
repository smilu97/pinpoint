use super::*;
use axum::response::{
    sse::{Event, KeepAlive},
    Sse,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use tokio_stream::wrappers::ReceiverStream;

pub(super) fn routes() -> Router<Db> {
    Router::new()
        .route("/log/hostGroups", get(groups))
        .route("/log/hostGroups/:group", get(hosts))
        .route("/log/hostGroups/:group/tail", get(tail))
}
async fn groups(State(db): State<Db>) -> Api {
    db.read(|c| {
        let mut s = c.prepare("SELECT DISTINCT service FROM logs ORDER BY service")?;
        let rows = s.query_map([], |r| r.get::<_, String>(0))?;
        Ok(json!(rows.collect::<Result<Vec<_>, _>>()?))
    })
    .await
    .map(Json)
    .map_err(unavailable)
}
async fn hosts(State(db): State<Db>, Path(group): Path<String>) -> Api {
    db.read(move|c|{
        let mut s=c.prepare("SELECT DISTINCT coalesce(json_extract(payload,'$.host'),service),coalesce(json_extract(payload,'$.file'),'stdout') FROM logs WHERE service=?")?;
        let mut rows=s.query([group])?;
        let(mut hosts,mut files)=(BTreeSet::new(),BTreeSet::new());
        while let Some(r)=rows.next()?{hosts.insert(r.get::<_,String>(0)?);files.insert(r.get::<_,String>(1)?);}
        Ok(json!({"hosts":hosts,"files":files}))
    }).await.map(Json).map_err(unavailable)
}
async fn tail(
    State(db): State<Db>,
    Path(group): Path<String>,
    Query(filters): Query<Vec<(String, String)>>,
) -> Result<impl IntoResponse, StatusCode> {
    let select = |key: &str| {
        filters
            .iter()
            .filter(|(k, _)| k == key)
            .flat_map(|(_, v)| v.split(',').map(String::from))
            .collect::<BTreeSet<_>>()
    };
    let hosts = select("hostNames");
    let files = select("fileNames");
    let lookup = group.clone();
    let mut cursor = db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT max(rowid) FROM logs WHERE service=?",
                [lookup],
                |r| r.get::<_, Option<i64>>(0),
            )?)
        })
        .await
        .map_err(unavailable)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let (sender, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(4);
    tokio::spawn(async move {
        loop {
            tokio::select! {_=sender.closed()=>break,_=tokio::time::sleep(std::time::Duration::from_millis(200))=>{}}
            let lookup = group.clone();
            let result=db.read(move|c|{
                let mut stmt=c.prepare("SELECT rowid,time_ns/1000000,coalesce(json_extract(payload,'$.host'),service),coalesce(json_extract(payload,'$.file'),'stdout'),body FROM logs WHERE service=? AND rowid>? ORDER BY rowid LIMIT 256")?;
                let mut rows=stmt.query(rusqlite::params![lookup,cursor])?;
                let mut chunk=Vec::new();
                let mut size=0;
                while let Some(r)=rows.next()?{
                    let body:String=r.get(4)?;
                    size+=body.len();
                    chunk.push((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,body));
                    if size>=1048576{break;}
                }
                Ok(chunk)
            }).await;
            let Ok(rows) = result else { break };
            let mut groups = BTreeMap::new();
            for (seq, t, host, file, body) in rows {
                cursor = seq;
                if !hosts.is_empty() && !hosts.contains(&host)
                    || !files.is_empty() && !files.contains(&file)
                {
                    continue;
                }
                groups
                    .entry(format!("{group}:{host}:{file}"))
                    .or_insert_with(Vec::new)
                    .push(json!({"seq":seq,"timestamp":t,"log":body}));
            }
            if groups.is_empty() {
                continue;
            }
            let batches: Vec<_> = groups
                .into_iter()
                .map(|(file, logs)| json!({"fileKey":file,"logs":logs}))
                .collect();
            let event = Event::default()
                .event("tail-batch")
                .json_data(batches)
                .unwrap();
            if sender.send(Ok(event)).await.is_err() {
                break;
            }
        }
    });
    Ok(Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default()))
}
