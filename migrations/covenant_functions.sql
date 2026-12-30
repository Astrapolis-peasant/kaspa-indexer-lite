-- Shared by schema.sql and migration 002. NULL arrays are valid (coinbase
-- inputs, legacy transactions). GIN handles duplicate keys within a row.
-- Rebuild idx_transactions_covenant_ids if the extraction semantics change.
CREATE OR REPLACE FUNCTION public.covenant_ids(
    ins public.transactions_inputs[], outs public.transactions_outputs[]
) RETURNS bytea[]
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT ARRAY(
        SELECT i.covenant_id FROM unnest(ins) i WHERE i.covenant_id IS NOT NULL
        UNION ALL
        SELECT o.covenant_id FROM unnest(outs) o WHERE o.covenant_id IS NOT NULL
    )
$$;

-- Each accepted transaction appears once, including spend-only events.
-- Use the exact partial-index predicate so PostgreSQL can use the GIN index.
CREATE OR REPLACE FUNCTION public.covenant_history(id bytea)
RETURNS SETOF public.transactions
LANGUAGE sql STABLE PARALLEL SAFE AS $$
    SELECT t.* FROM public.transactions t
    WHERE octet_length(id) = 32 AND t.accepted_by IS NOT NULL
      AND public.covenant_ids(t.inputs, t.outputs) <> '{}'::bytea[]
      AND public.covenant_ids(t.inputs, t.outputs) @> ARRAY[id]
$$;

-- Only covers indexed bindings. Until historical coverage is complete a
-- missing spend is inconclusive. Query the node to verify current balances.
CREATE OR REPLACE FUNCTION public.covenant_observed_utxos(id bytea)
RETURNS TABLE (
    transaction_id bytea, output_index smallint, amount bigint,
    authorizing_input integer, accepted_by bytea
)
LANGUAGE sql STABLE PARALLEL SAFE AS $$
    WITH candidates AS MATERIALIZED (
        SELECT h.transaction_id, h.inputs, h.outputs, h.accepted_by
        FROM public.covenant_history(id) h
    )
    SELECT t.transaction_id, o.index, o.amount, o.authorizing_input, t.accepted_by
    FROM candidates t CROSS JOIN LATERAL unnest(t.outputs) o
    WHERE o.covenant_id = id
      AND NOT EXISTS (
          SELECT FROM candidates s CROSS JOIN LATERAL unnest(s.inputs) i
          WHERE i.previous_outpoint_hash = t.transaction_id
            AND i.previous_outpoint_index = o.index
      )
$$;
