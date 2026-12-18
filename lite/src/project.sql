-- A late chunk, removal, parent or child can change a previous contribution.
INSERT OR IGNORE INTO map_dirty
SELECT f.accepted_ms/60000 FROM map_pending d CROSS JOIN map_facts f
 WHERE f.trace_id=d.trace_id AND f.span_id=d.span_id;
INSERT OR IGNORE INTO map_dirty
SELECT f.accepted_ms/60000 FROM map_pending d CROSS JOIN map_facts f
 WHERE f.trace_id=d.trace_id AND f.reference=d.span_id;
DELETE FROM map_facts WHERE (trace_id,span_id) IN map_pending;

INSERT INTO map_facts
SELECT NULL,s.trace_id,s.span_id,s.accepted_ms,s.start_ns/1000000,s.service,s.application,
    coalesce(json_extract(s.payload,'$.application_service_type'),0),
    coalesce(json_extract(s.session,'$[2]'),s.application),
    CASE WHEN s.parent_id IS NULL AND json_type(s.payload,'$.accept_event')='object'
         AND json_extract(s.payload,'$.accept_event.parent_info') IS NULL THEN 1 ELSE 0 END,
    s.parent_id,NULL,NULL,NULL,s.duration_ns/1000000,s.error
FROM map_pending d CROSS JOIN web_spans s WHERE s.trace_id=d.trace_id AND s.span_id=d.span_id;

WITH packets AS (
    SELECT s.trace_id,s.span_id,s.payload FROM map_pending d CROSS JOIN spans s
    WHERE s.trace_id=d.trace_id AND s.span_id=d.span_id
    UNION ALL
    SELECT c.trace_id,c.span_id,c.payload FROM map_pending d CROSS JOIN chunks c
    WHERE c.trace_id=d.trace_id AND c.span_id=d.span_id
), calls AS (
    SELECT f.*,e.value AS event,json_extract(e.value,'$.next_event.field.MessageEvent') AS msg
    FROM packets a CROSS JOIN map_facts f CROSS JOIN json_each(a.payload,'$.span_event') e
    WHERE f.trace_id=a.trace_id AND f.span_id=a.span_id AND f.role<>2
)
INSERT INTO map_facts
SELECT NULL,trace_id,span_id,accepted_ms,start_ms,service,application,code,agent,2,
    CASE WHEN json_extract(msg,'$.next_span_id') NOT IN (0,-1) THEN json_extract(msg,'$.next_span_id') END,
    json_extract(msg,'$.destination_id'),json_extract(event,'$.service_type'),json_extract(msg,'$.end_point'),
    max(0,coalesce(json_extract(event,'$.end_elapsed'),0)),json_extract(event,'$.exception_info') IS NOT NULL
FROM calls WHERE json_extract(msg,'$.destination_id')<>'';
DELETE FROM map_pending;
