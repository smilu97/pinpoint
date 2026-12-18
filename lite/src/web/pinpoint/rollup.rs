use super::*;
use rusqlite::Connection;

// The two edge minutes need individual samples only if the requested range
// actually cuts through data. This also lets a live window use the current
// minute from the same SQLite snapshot as the boundary checks.
pub(super) fn bounds(c: &Connection, from: i64, to: i64) -> rusqlite::Result<(i64, i64)> {
    let exists = |a: i64, b: i64| -> rusqlite::Result<bool> {
        c.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM map_facts WHERE accepted_ms BETWEEN ? AND ?)",
        )?
        .query_row([a, b], |r| r.get(0))
    };
    let first = from / 60000;
    let last = to / 60000;
    Ok((
        first + i64::from(exists(first * 60000, from - 1)?),
        last - i64::from(exists(to + 1, last * 60000 + 59999)?),
    ))
}

pub(super) fn select(path: &str, q: &Search, map: bool) -> String {
    let time = if q.trace_view || path.ends_with("applicationData") {
        "start_ms"
    } else {
        "accepted_ms"
    };
    let trace = if q.traces.is_some() {
        "trace_id IN (SELECT value FROM json_each(?5))"
    } else {
        "?5 IS NULL"
    };
    if path.ends_with("getScatterData") || path.ends_with("applicationData") {
        return format!(
            "SELECT application,service,code,agent,{time},elapsed,failed,trace_id
            FROM map_facts WHERE role<>2 AND application=?4 AND {time} BETWEEN ?1 AND ?2
            AND {trace} AND (?6 IS NULL OR service=?6) AND (?3 IS NULL OR agent=?3)
            ORDER BY {time} DESC,trace_id DESC,span_id DESC"
        );
    }
    let app = if map {
        "?4 IS NULL"
    } else {
        "application=?4 AND role<>2"
    };
    let filters = format!("{app} AND (?6 IS NULL OR service=?6) AND (?3 IS NULL OR agent=?3)");
    let raw = format!(
        "SELECT application,service,code,agent,{time},elapsed,bin=4,NULL,
        role,peer,peer_code,peer_service,host,bin,1,elapsed FROM map_resolved
        WHERE {trace} AND {filters}"
    );
    if q.traces.is_some() || q.trace_view {
        return format!("{raw} AND {time} BETWEEN ?1 AND ?2 ORDER BY 5 DESC");
    }
    // If both boundaries cut the same minute, read it exactly once.
    format!(
        "SELECT application,service,code,agent,last_ms,total,bin=4,NULL,
        role,peer,peer_code,peer_service,host,bin,samples,peak FROM map_minutes
        WHERE minute BETWEEN ?7 AND ?8 AND {filters}
        UNION ALL {raw} AND accepted_ms BETWEEN ?1 AND min(?2,?7*60000-1)
        UNION ALL {raw} AND accepted_ms BETWEEN max(?1,(?8+1)*60000,?7*60000) AND ?2
        ORDER BY 5 DESC"
    )
}
