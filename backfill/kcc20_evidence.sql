-- Read only. Export local genesis bindings and all retained token witnesses.
-- Run with psql -XqAt -v ON_ERROR_STOP=1 after building the token directory.
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL jit=off;
SET LOCAL statement_timeout='5min';
WITH active AS MATERIALIZED (
  SELECT t.transaction_id,t.inputs,t.outputs,t.accepted_by
  FROM public.transactions t
  CROSS JOIN LATERAL (SELECT blue_score FROM public.chain_blocks WHERE hash=t.accepted_by OFFSET 0) b
  WHERE t.accepted_by IS NOT NULL AND b.blue_score <= (SELECT blue_score FROM stats.kcc20_snapshot())
    AND public.covenant_ids(t.inputs,t.outputs)<>'{}'::bytea[]
    AND public.covenant_ids(t.inputs,t.outputs) && ARRAY(SELECT token_id FROM stats.kcc20_tokens)
)
SELECT json_build_object('tx',encode(t.transaction_id,'hex'),'accept',encode(t.accepted_by,'hex'),
  'inputs',(SELECT json_agg(json_build_array(i.index,encode(i.covenant_id,'hex'),
      encode(i.previous_outpoint_hash,'hex'),i.previous_outpoint_index,
      encode(i.previous_outpoint_script,'hex'),encode(i.signature_script,'hex')) ORDER BY i.index)
      FROM unnest(t.inputs) i),
  'outputs',(SELECT json_agg(json_build_array(o.index,encode(o.covenant_id,'hex'),
      o.authorizing_input,encode(o.script_public_key,'hex')) ORDER BY o.index) FROM unnest(t.outputs) o))
FROM active t
WHERE EXISTS (SELECT FROM unnest(t.inputs) i WHERE i.covenant_id IS NOT NULL AND i.signature_script IS NOT NULL)
  OR EXISTS (SELECT FROM unnest(t.outputs) o JOIN unnest(t.inputs) i ON i.index=o.authorizing_input
             WHERE o.covenant_id IS NOT NULL AND i.covenant_id IS DISTINCT FROM o.covenant_id)
ORDER BY t.transaction_id;
ROLLBACK;
