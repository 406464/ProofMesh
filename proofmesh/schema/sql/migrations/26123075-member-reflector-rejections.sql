-- #1475. One reconciled job / delivery is one observation. Polls, inline
-- selection retries, and approval rechecks do not add observations. Do not
-- charge an unauthenticated agent alias or an approving reviewer.
-- This is an on-demand operator report over retained evidence, not a penalty.
CREATE OR REPLACE VIEW member_reflector_rejections AS
WITH jobs AS (
    SELECT authenticated_member AS member_id, updated_at,
           CASE WHEN position('"REFLECTOR_' IN result_json) > 0
                  AND pg_input_is_valid(result_json, 'jsonb')
                THEN result_json::jsonb END AS result
    FROM external_verification_jobs
    WHERE operation IN ('submit_skeleton', 'submit_refinement', 'propose_replan', 'replan_node')
      AND NOT pending AND status = 'DONE' AND verifier_target = 'trusted'
      AND authenticated_member = member_id AND authenticated_member <> ''
), rejected AS (
    SELECT member_id, result->>'error_code' AS error_code, updated_at AS settled_at
    FROM jobs
    WHERE result @> '{"trusted":true,"ok":false,"verified":false,"outcome":"failed",
                       "execution_class":"PROOF_REJECTED","retryable":false}'::jsonb
    UNION ALL
    SELECT d.author_id, v.receipt_json->>'detail', extract(epoch FROM v.updated_at)::double precision
    FROM pm_delivery_verifications v
    JOIN pm_deliveries d USING (project_id, delivery_id)
    WHERE v.delivery_kind = 'decomposition' AND d.kind = 'decomposition'
      AND v.capability IN ('lean4:l1-glue', 'lean4:l1')
      AND v.dispatch_state = 'completed' AND v.outcome = 'failed'
      AND v.receipt_json @> '{"outcome":"failed","trusted":true,"failure_class":"proof_rejected"}'::jsonb
)
SELECT member_id, error_code, count(*) AS rejection_count, max(settled_at) AS last_rejected_at
FROM rejected
WHERE error_code IN ('REFLECTOR_EQUIVALENT_TO_PARENT', 'REFLECTOR_DUPLICATE_CHILD',
                     'REFLECTOR_TRIVIAL_CHILD', 'REFLECTOR_UNUSED_CHILD')
GROUP BY member_id, error_code;
