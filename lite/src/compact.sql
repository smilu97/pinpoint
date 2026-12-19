DROP VIEW web_spans;
DROP INDEX span_accepted;
ALTER TABLE spans ADD COLUMN accepted INTEGER;
CREATE VIEW web_spans AS
SELECT trace_id,span_id,parent_id,service,application,name,start_ns,duration_ns,error,session,
       lite_span(payload,accepted) AS payload,
       coalesce(accepted,json_extract(payload,'$.collector_accept_time'),start_ns/1000000) AS accepted_ms
FROM spans;
CREATE INDEX span_accepted ON spans(
    coalesce(accepted,json_extract(payload,'$.collector_accept_time'),start_ns/1000000));

-- NULL permits multiple outgoing calls but only one owner for a given span.
DROP INDEX fact_owner;
DROP INDEX fact_server;
CREATE UNIQUE INDEX fact_owner ON map_facts(trace_id,span_id,CASE WHEN role<>2 THEN 1 END);
CREATE TABLE map_retention(frozen_before INTEGER NOT NULL);
INSERT INTO map_retention VALUES (0);
PRAGMA user_version=3;
