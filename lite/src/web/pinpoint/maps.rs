use super::*;
use rusqlite::Connection;
pub(super) fn services(c: &Connection, mut q: Search, from: i64, to: i64) -> anyhow::Result<Value> {
    let service = q.service.take().unwrap_or_else(|| "DEFAULT".into());
    let mut v = query_range(c, &q, "/serviceMap", String::new(), from, to)?;
    let map = &mut v["applicationMapData"];
    let nodes = map["nodeDataArray"].take();
    let links = map["linkDataArray"].take();
    let mut focus = HashSet::new();
    let mut result = vec![];
    for node in nodes.as_array().into_iter().flatten() {
        if node["serviceName"] == service
            && (q.application_name.is_empty() || node["applicationName"] == q.application_name)
        {
            focus.insert(node["key"].as_str().unwrap());
        }
    }
    let mut included = focus.clone();
    for edge in links.as_array().into_iter().flatten() {
        let (a, b) = (edge["from"].as_str().unwrap(), edge["to"].as_str().unwrap());
        if focus.contains(a) || focus.contains(b) {
            included.extend([a, b]);
        }
    }
    let mut groups = BTreeMap::new();
    for node in nodes.as_array().into_iter().flatten() {
        if !included.contains(node["key"].as_str().unwrap()) {
            continue;
        }
        let mut app = node.clone();
        app["type"] = json!("app");
        let svc = node["serviceName"].as_str().unwrap();
        if svc == service {
            result.push(app)
        } else {
            groups.entry(svc).or_insert_with(Vec::new).push(app)
        }
    }
    for (svc, children) in groups {
        result.push(json!({"type":"service","key":svc,"serviceName":svc,"nodes":children}))
    }
    let mut edges = vec![];
    let mut grouped = BTreeMap::new();
    for edge in links.as_array().into_iter().flatten() {
        let (a, b) = (edge["from"].as_str().unwrap(), edge["to"].as_str().unwrap());
        if !focus.contains(a) && !focus.contains(b) {
            continue;
        }
        let mut child = edge.clone();
        child["type"] = json!("app");
        let src = edge["sourceInfo"]["serviceName"].as_str().unwrap();
        let dest = edge["targetInfo"]["serviceName"].as_str().unwrap();
        if src == dest {
            edges.push(child)
        } else {
            let pair = (
                if src == service { a } else { src },
                if dest == service { b } else { dest },
            );
            grouped.entry(pair).or_insert_with(Vec::new).push(child)
        }
    }
    for ((a, b), group) in grouped {
        edges
            .push(json!({"type":"service","from":a,"to":b,"key":format!("{a}~{b}"),"links":group}));
    }
    map["nodeDataArray"] = json!(result);
    map["linkDataArray"] = json!(edges);
    Ok(v)
}

pub(super) fn filtered(
    c: &Connection,
    mut q: Search,
    mut filters: Vec<Value>,
    from: i64,
    to: i64,
) -> anyhow::Result<Value> {
    let limit = q.limit.unwrap_or(5000).clamp(1, 10000);
    for f in &mut filters {
        for k in ["st", "fst", "tst"] {
            if let Some(name) = f[k].as_str() {
                f[k] = json!(TYPES.iter().find(|(_, ty)| *ty == name).map_or(0, |t| t.0));
            }
        }
    }
    let mut st = c.prepare("SELECT DISTINCT s.trace_id,s.accepted_ms FROM web_spans s WHERE s.application=?1 AND s.accepted_ms BETWEEN ?2 AND ?3
        AND (?4 IS NULL OR s.service=?4) AND NOT EXISTS(SELECT 1 FROM json_each(?5) f WHERE NOT EXISTS(
        SELECT 1 FROM web_spans t LEFT JOIN web_spans p ON t.parent_id=p.span_id AND p.trace_id=t.trace_id
        WHERE t.trace_id=s.trace_id
        AND t.application=coalesce(json_extract(f.value,'$.a'),json_extract(f.value,'$.ta'),t.application)
        AND t.service=coalesce(json_extract(f.value,'$.s'),json_extract(f.value,'$.ts'),t.service)
        AND (json_extract(f.value,'$.fa') IS NULL OR p.application=json_extract(f.value,'$.fa'))
        AND (json_extract(f.value,'$.fs') IS NULL OR p.service=json_extract(f.value,'$.fs'))
        AND (json_extract(f.value,'$.fan') IS NULL OR json_extract(p.session,'$[2]')=json_extract(f.value,'$.fan'))
        AND (coalesce(json_extract(f.value,'$.an'),json_extract(f.value,'$.tan')) IS NULL OR json_extract(t.session,'$[2]')=coalesce(json_extract(f.value,'$.an'),json_extract(f.value,'$.tan')))
        AND (coalesce(json_extract(f.value,'$.st'),json_extract(f.value,'$.tst')) IS NULL OR
            coalesce(json_extract(t.payload,'$.application_service_type'),0)=coalesce(json_extract(f.value,'$.st'),json_extract(f.value,'$.tst')))
        AND (json_extract(f.value,'$.fst') IS NULL OR json_extract(p.payload,'$.application_service_type')=json_extract(f.value,'$.fst'))
        AND t.error=coalesce(json_extract(f.value,'$.ie'),t.error)
        AND t.duration_ns/1000000 BETWEEN coalesce(json_extract(f.value,'$.rf'),0) AND cast(coalesce(nullif(json_extract(f.value,'$.rt'),'max'),9223372036854775807) as integer)
        AND t.name GLOB coalesce(nullif(json_extract(f.value,'$.url'),''),'*')
        )) ORDER BY s.accepted_ms DESC LIMIT ?6")?;
    let mut rows = st.query(params![
        q.application_name,
        from,
        to,
        q.service,
        json!(filters).to_string(),
        limit
    ])?;
    let mut ids = vec![];
    let mut last = from;
    while let Some(r) = rows.next()? {
        ids.push(r.get::<_, String>(0)?);
        last = r.get(1)?;
    }
    if ids.len() < limit {
        last = from;
    }
    q.traces = Some(json!(ids).to_string());
    q.limit = Some(100000);
    q.x_group_unit.get_or_insert(1);
    q.y_group_unit.get_or_insert(1);
    let mut v = query_range(c, &q, "/serverMap", String::new(), from, to)?;
    let mut scatter = json!({});
    for node in v["applicationMapData"]["nodeDataArray"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if node["nodeCategory"] != "SERVER" {
            continue;
        }
        let key = node["nodeKey"].as_str().unwrap();
        q.node_key = Some(key.to_owned());
        let mut result = query_range(c, &q, "/getScatterData", key.into(), from, to)?;
        let fields = result.as_object_mut().unwrap();
        fields.remove("currentServerTime");
        fields.remove("complete");
        scatter[key] = result;
    }
    v["applicationScatterData"] = scatter;
    v["lastFetchedTimestamp"] = json!(last);
    Ok(v)
}
