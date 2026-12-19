use crate::db::Filter;
use rusqlite::{params, Connection, OptionalExtension, Params};
use serde_json::{json, Value};

fn records(conn: &Connection, sql: &str, args: impl Params) -> anyhow::Result<Vec<Value>> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(args)?;
    let mut result = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let data: String = row.get(0)?;
        bytes += data.len();
        anyhow::ensure!(bytes <= 16 * 1024 * 1024, "query result exceeds 16 MiB");
        result.push(serde_json::from_str(&data)?);
    }
    Ok(result)
}
pub fn traces(c: &Connection, f: Filter, from: i64, to: i64) -> anyhow::Result<Vec<Value>> {
    records(
        c,
        "
        WITH matches AS (
          SELECT trace_id,max(start_ns) AS latest FROM spans
          WHERE start_ns>=?1 AND start_ns<?2 AND (?3 IS NULL OR service=?3)
            AND (?4 IS NULL OR instr(name,?4)>0 OR trace_id=?4)
            AND (?5 IS NULL OR (SELECT max(error) FROM spans x WHERE x.trace_id=spans.trace_id)=?5)
          GROUP BY trace_id ORDER BY latest DESC LIMIT 100
        ), summaries AS (
          SELECT s.trace_id,min(s.start_ns) AS first,max(s.start_ns+s.duration_ns) AS last,
             count(*) AS total,max(s.error) AS failed,m.latest
          FROM matches m JOIN spans s ON s.trace_id=m.trace_id GROUP BY s.trace_id
        )
        SELECT json_object('trace',s.trace_id,'name',s.name,'service',s.service,
          'start',m.first/1e6,'duration',(m.last-m.first)/1e6,'count',m.total,'error',m.failed)
        FROM summaries m JOIN spans s ON s.trace_id=m.trace_id AND s.span_id=(
          SELECT span_id FROM spans x WHERE x.trace_id=m.trace_id
          ORDER BY parent_id IS NULL DESC,start_ns,span_id LIMIT 1)
        ORDER BY m.latest DESC",
        params![from, to, f.service, f.q, f.error],
    )
}
pub fn metrics(c: &Connection, f: Filter, from: i64, to: i64) -> anyhow::Result<Vec<Value>> {
    records(
        c,
        "SELECT json_object('id',rowid,'start',time_ns/1e6,'service',service,
        'name',name,'value',value,'data',json(payload)) FROM metrics
        WHERE time_ns>=?1 AND time_ns<?2 AND (?3 IS NULL OR service=?3)
        AND (?4 IS NULL OR instr(name,?4)>0) AND (?5 IS NULL OR name=?5)
        ORDER BY time_ns DESC LIMIT 100",
        params![from, to, f.service, f.q, f.name],
    )
}
pub fn logs(conn: &Connection, f: &Filter, from: i64, to: i64) -> anyhow::Result<Vec<Value>> {
    records(
        conn,
        "SELECT json_object('id',rowid,'start',time_ns/1e6,'service',service,'trace',trace_id,'span',span_id,
        'name',body,'value',severity,'data',json(payload)) FROM logs
        WHERE time_ns>=?1 AND time_ns<?2 AND (?3 IS NULL OR service=?3)
        AND (?4 IS NULL OR instr(body,?4)>0) AND severity>=?5 AND (?6 IS NULL OR trace_id=?6)
        ORDER BY time_ns DESC LIMIT 100",
        params![
            from,
            to,
            f.service,
            f.q,
            f.severity.unwrap_or(0),
            f.trace_id
        ],
    )
}
pub fn trace(c: &Connection, id: String) -> anyhow::Result<Value> {
    let mut spans = records(
        c,
        "SELECT json_object('id',s.span_id,'parent',s.parent_id,'service',s.service,
           'agent',json_extract(s.session,'$[2]'),'application',s.application,
           'session',s.session,
           'name',CASE WHEN s.name LIKE 'API %' THEN coalesce(json_extract(a.payload,'$.api_info'),s.name) ELSE s.name END,
           'start',s.start_ns/1e6,'duration',s.duration_ns/1e6,'error',s.error,'data',json(s.payload),
           'chunks',(SELECT json_group_array(json(payload) ORDER BY start_ns) FROM chunks
              WHERE trace_id=s.trace_id AND span_id=s.span_id))
           FROM web_spans s LEFT JOIN metadata a ON a.session=s.session AND a.kind='api'
           AND a.id=cast(json_extract(s.payload,'$.api_id') AS TEXT)
           WHERE s.trace_id=? ORDER BY s.start_ns",
        [&id],
    )?;
    // Resolve method names at read time since metadata can arrive after the span.
    let mut api = c.prepare(
        "SELECT payload FROM metadata
         WHERE session=? AND kind='api' AND id=?",
    )?;
    let mut sql = c.prepare(
        "SELECT json_extract(payload,'$.sql') FROM metadata WHERE session=? AND kind=? AND id=?",
    )?;
    const LABELS: &[(i64, &str)] = include!(concat!(env!("OUT_DIR"), "/labels.rs"));
    let mut strings = c.prepare("SELECT json_extract(payload,'$.string_value') FROM metadata WHERE session=? AND kind='string' AND id=?")?;
    for span in &mut spans {
        let Some(session) = span["session"].take().as_str().map(str::to_owned) else {
            continue;
        };
        for part in ["data", "chunks"] {
            let groups = if part == "data" {
                std::slice::from_mut(&mut span[part])
            } else if let Some(chunks) = span[part].as_array_mut() {
                chunks.as_mut_slice()
            } else {
                continue;
            };
            for group in groups {
                let mut resolve = |data: &mut Value| -> anyhow::Result<()> {
                    if let Some(id) = data["api_id"].as_i64() {
                        if let Some(raw) = api
                            .query_row(params![session, id.to_string()], |r| r.get::<_, String>(0))
                            .optional()?
                        {
                            let mut meta: Value = serde_json::from_str(&raw)?;
                            data["method"] = meta["api_info"].take();
                            data["apiMeta"] = meta;
                        }
                    }
                    let mut details = vec![];
                    for item in data["annotation"].as_array().into_iter().flatten() {
                        let Some(key) = item["key"].as_i64() else {
                            continue;
                        };
                        let Some(v) = item["value"]["field"]
                            .as_object()
                            .and_then(|m| m.values().next())
                        else {
                            continue;
                        };
                        if key == 20 || key == 25 {
                            let (kind, id) = if key == 20 {
                                ("sql", v["int_value"].to_string())
                            } else {
                                let Some(bytes) = v["bytes_value"].as_array() else {
                                    continue;
                                };
                                (
                                    "sql_uid",
                                    hex::encode(
                                        bytes
                                            .iter()
                                            .filter_map(|b| b.as_u64().map(|n| n as u8))
                                            .collect::<Vec<_>>(),
                                    ),
                                )
                            };
                            if let Some(text) = sql
                                .query_row(params![session, kind, id], |r| r.get::<_, String>(0))
                                .optional()?
                            {
                                details.push((21, json!(["SQL", text])));
                            }
                            if let Some(bind) =
                                v["string_value2"].as_str().filter(|v| !v.is_empty())
                            {
                                details.push((24, json!(["SQL-BindValue", bind])));
                            }
                        } else if let Some((_, label)) = LABELS.iter().find(|(id, _)| *id == key) {
                            let text = if let Some(text) = v.as_str() {
                                text.to_owned()
                            } else {
                                v.to_string()
                            };
                            details.push((key, json!([label, text])));
                        }
                    }
                    if !details.is_empty() {
                        details.sort_by_key(|d| d.0);
                        data["details"] =
                            Value::Array(details.into_iter().map(|(_, row)| row).collect());
                    }
                    if let Some(id) = data["exception_info"]["int_value"].as_i64() {
                        data["exceptionClass"] = json!(strings
                            .query_row(params![session, id.to_string()], |r| r.get::<_, String>(0))
                            .optional()?);
                    }
                    Ok(())
                };
                resolve(group)?;
                if let Some(events) = group["span_event"].as_array_mut() {
                    for event in events {
                        resolve(event)?;
                    }
                }
            }
        }
    }
    let related = logs(
        c,
        &Filter {
            trace_id: Some(id.clone()),
            ..Default::default()
        },
        0,
        i64::MAX,
    )?;
    Ok(json!({"spans":spans,"trace":id,"logs":related}))
}

pub fn aggregate(c: &Connection, f: Filter, from: i64, to: i64) -> anyhow::Result<Vec<Value>> {
    records(
        c,
        "WITH samples AS (
        SELECT service,name,time_ns/60000000000 AS minute,value,
        json_extract(payload,'$.point.attributes') AS labels,
        json_extract(payload,'$.kind') AS kind
        FROM metrics WHERE time_ns>=?1 AND time_ns<?2 AND value IS NOT NULL
          AND service=?3 AND name=?4
    )
    SELECT json_object('service',service,'name',name,'start',minute*60000,'labels',json(labels),
        'kind',kind,'min',min(value),'max',max(value),'avg',avg(value),'count',count(*))
    FROM samples GROUP BY service,name,kind,labels,minute ORDER BY minute DESC LIMIT 100",
        params![from, to, f.service, f.name],
    )
}
