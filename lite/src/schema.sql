PRAGMA journal_mode=WAL;
BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS agent_counts(day INTEGER PRIMARY KEY, agents INTEGER NOT NULL);
PRAGMA application_id=0x50504C54;
CREATE TABLE IF NOT EXISTS spans(
    trace_id TEXT NOT NULL, span_id TEXT NOT NULL, parent_id TEXT,
    service TEXT NOT NULL, application TEXT NOT NULL, name TEXT NOT NULL,
    start_ns INTEGER NOT NULL, duration_ns INTEGER NOT NULL, error INTEGER NOT NULL,
    session TEXT, payload TEXT NOT NULL,
    PRIMARY KEY(trace_id,span_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS span_time ON spans(start_ns);
CREATE INDEX IF NOT EXISTS service_time ON spans(service,start_ns);

-- Older native spans and OTLP records only have the source timestamp.
CREATE VIEW IF NOT EXISTS web_spans AS SELECT *,
    coalesce(json_extract(payload,'$.collector_accept_time'),start_ns/1000000) AS accepted_ms
    FROM spans;
CREATE INDEX IF NOT EXISTS span_accepted ON spans(
    coalesce(json_extract(payload,'$.collector_accept_time'),start_ns/1000000));

-- Chunks may arrive before the owning span. Keep their independent time base.
CREATE TABLE IF NOT EXISTS chunks(
    trace_id TEXT NOT NULL, span_id TEXT NOT NULL, start_ns INTEGER NOT NULL,
    payload TEXT NOT NULL, UNIQUE(trace_id,span_id,start_ns,payload)
);
CREATE INDEX IF NOT EXISTS chunk_time ON chunks(start_ns);

CREATE TABLE IF NOT EXISTS metrics(
    service TEXT NOT NULL, name TEXT NOT NULL, time_ns INTEGER NOT NULL,
    value REAL, payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS metric_time ON metrics(time_ns);
CREATE INDEX IF NOT EXISTS stat_agent_time ON metrics(json_extract(payload,'$.agent'),time_ns) WHERE name='agent.stat';
CREATE INDEX IF NOT EXISTS series_time ON metrics(service,name,time_ns);
CREATE TABLE IF NOT EXISTS logs(
    service TEXT NOT NULL, time_ns INTEGER NOT NULL, trace_id TEXT, span_id TEXT,
    severity INTEGER NOT NULL, body TEXT NOT NULL, payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS log_time ON logs(time_ns);
CREATE INDEX IF NOT EXISTS log_trace ON logs(trace_id,time_ns);
CREATE INDEX IF NOT EXISTS log_service ON logs(service,time_ns);

CREATE TABLE IF NOT EXISTS metadata(
    session TEXT NOT NULL, kind TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL,
    updated INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY(session,kind,id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS services(name TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS settings(
    id INTEGER PRIMARY KEY AUTOINCREMENT, service TEXT NOT NULL, kind TEXT NOT NULL,
    key TEXT NOT NULL, data TEXT NOT NULL CHECK(json_valid(data)), UNIQUE(service,kind,key)
);
CREATE INDEX IF NOT EXISTS app_time ON spans(application,start_ns);
CREATE INDEX IF NOT EXISTS session_time ON spans(session,start_ns);
CREATE INDEX IF NOT EXISTS otlp_names ON metrics(json_extract(payload,'$.application'),name,time_ns) WHERE json_extract(payload,'$.kind') IS NOT NULL;
CREATE TABLE IF NOT EXISTS agent_events(
    session TEXT NOT NULL, time_ns INTEGER NOT NULL, code INTEGER NOT NULL, stream INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS agent_history ON agent_events(session,time_ns);
CREATE INDEX IF NOT EXISTS event_retention ON agent_events(time_ns);
CREATE TABLE IF NOT EXISTS notification_outbox(
    id INTEGER PRIMARY KEY AUTOINCREMENT, service TEXT NOT NULL, rule INTEGER NOT NULL,
    history INTEGER NOT NULL, method TEXT NOT NULL, destination TEXT NOT NULL,
    content TEXT NOT NULL, due INTEGER NOT NULL, attempt INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS delivery_due ON notification_outbox(due);
PRAGMA user_version=1;
COMMIT;
