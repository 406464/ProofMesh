-- Consecutive LOCAL_STUCK reports for n's current version only. Both scans
-- use cache_lookup(node_id, version, id DESC). Counterexample reports
-- also interrupt a streak, independently of the diversity projection.
(SELECT count(*)
 FROM negative_cache c
 WHERE c.node_id = n.node_id AND c.version = n.version
   AND c.failure_class = 'LOCAL_STUCK'
   AND c.id > COALESCE((
       SELECT prev.id FROM negative_cache prev
       WHERE prev.node_id = n.node_id AND prev.version = n.version
         AND prev.failure_class <> 'LOCAL_STUCK'
       ORDER BY prev.id DESC LIMIT 1
   ), 0))
