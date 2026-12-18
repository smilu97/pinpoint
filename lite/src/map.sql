-- Project only the fields needed for maps. One owner row per span, plus
-- one row for each remote call. Parent/child arrival order is unrestricted.
CREATE TABLE map_facts(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    trace_id TEXT NOT NULL, span_id TEXT NOT NULL, accepted_ms INTEGER NOT NULL,start_ms INTEGER NOT NULL,
    service TEXT NOT NULL, application TEXT NOT NULL, code INTEGER NOT NULL, agent TEXT NOT NULL,
    role INTEGER NOT NULL, reference TEXT, destination TEXT, destination_code INTEGER, host TEXT,
    elapsed INTEGER NOT NULL, failed INTEGER NOT NULL
);
CREATE INDEX fact_owner ON map_facts(trace_id,span_id);
CREATE UNIQUE INDEX fact_server ON map_facts(trace_id,span_id) WHERE role<>2;
CREATE INDEX fact_reference ON map_facts(trace_id,reference) WHERE reference IS NOT NULL;
CREATE INDEX fact_time ON map_facts(accepted_ms);
CREATE INDEX fact_start ON map_facts(application,start_ms) WHERE role<>2;
CREATE INDEX fact_app_time ON map_facts(application,accepted_ms,trace_id,span_id) WHERE role<>2;

CREATE TABLE map_pending(trace_id TEXT,span_id TEXT,PRIMARY KEY(trace_id,span_id)) WITHOUT ROWID;
CREATE TABLE map_dirty(minute INTEGER PRIMARY KEY);
CREATE TRIGGER span_added AFTER INSERT ON spans BEGIN
    INSERT OR IGNORE INTO map_pending VALUES (new.trace_id,new.span_id);
END;
CREATE TRIGGER span_removed AFTER DELETE ON spans BEGIN
    INSERT OR IGNORE INTO map_pending VALUES (old.trace_id,old.span_id);
END;
CREATE TRIGGER chunk_added AFTER INSERT ON chunks BEGIN
    INSERT OR IGNORE INTO map_pending VALUES (new.trace_id,new.span_id);
END;
CREATE TRIGGER chunk_removed AFTER DELETE ON chunks BEGIN
    INSERT OR IGNORE INTO map_pending VALUES (old.trace_id,old.span_id);
END;

-- role 0 = server, 1 = server with synthetic USER caller, 2 = remote call.
-- Suppress the remote placeholder once its real child span is present.
CREATE VIEW map_resolved AS
SELECT f.seq,f.trace_id,f.span_id,f.start_ms,f.accepted_ms, f.service,f.application,f.code,f.agent,f.role,
    coalesce(p.application,f.destination,'') AS peer,
    coalesce(p.code,f.destination_code,0) AS peer_code,
    coalesce(p.service,'') AS peer_service,coalesce(p.agent,f.host,'') AS host,
    CASE WHEN f.failed THEN 4 WHEN f.elapsed<=1000 THEN 0 WHEN f.elapsed<=3000 THEN 1
         WHEN f.elapsed<=5000 THEN 2 ELSE 3 END AS bin,f.elapsed
FROM map_facts f LEFT JOIN map_facts p ON p.role<>2 AND p.trace_id=f.trace_id AND p.span_id=f.reference
WHERE f.role<>2 OR p.span_id IS NULL;

-- Persistent minute cache. Store sum and count, never averages of averages.
CREATE TABLE map_minutes(
    minute INTEGER,service TEXT,application TEXT,code INTEGER,agent TEXT,role INTEGER,
    peer TEXT,peer_code INTEGER,peer_service TEXT,host TEXT,bin INTEGER,
    samples INTEGER NOT NULL,total INTEGER NOT NULL,peak INTEGER NOT NULL,last_ms INTEGER NOT NULL,
    PRIMARY KEY(minute,service,application,code,agent,role,peer,peer_code,peer_service,host,bin)
) WITHOUT ROWID;
INSERT INTO map_pending SELECT trace_id,span_id FROM spans;
PRAGMA user_version=2;
