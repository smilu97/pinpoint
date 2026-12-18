INSERT INTO map_minutes
SELECT accepted_ms/60000,service,application,code,agent,role,peer,peer_code,peer_service,host,bin,
       count(*),sum(elapsed),max(elapsed),max(accepted_ms)
FROM map_resolved WHERE /* range */
GROUP BY 1,2,3,4,5,6,7,8,9,10,11
ON CONFLICT DO UPDATE SET samples=samples+excluded.samples,total=total+excluded.total,
    peak=max(peak,excluded.peak),last_ms=max(last_ms,excluded.last_ms)
