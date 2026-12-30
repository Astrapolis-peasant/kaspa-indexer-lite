-- Run with autocommit and ON_ERROR_STOP. A concurrent index build scans
-- transactions and can take time. It does not require stopping the writer.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_transactions_covenant_ids
    ON public.transactions USING gin (public.covenant_ids(inputs, outputs))
    WHERE public.covenant_ids(inputs, outputs) <> '{}'::bytea[];

-- IF NOT EXISTS alone would silently accept an interrupted index build.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT FROM pg_index
        WHERE indexrelid = 'public.idx_transactions_covenant_ids'::regclass
          AND indrelid = 'public.transactions'::regclass
          AND indisvalid AND indisready
    ) THEN
        RAISE EXCEPTION 'Invalid idx_transactions_covenant_ids. Inspect it before retrying migration 003.';
    END IF;
END
$$;

-- A partial expression index does not tell the planner how many rows
-- have no IDs. Sample the full distribution to avoid unnecessary parallel
-- scans and JIT compilation for sparse lookups.
CREATE STATISTICS IF NOT EXISTS public.st_transactions_covenant_ids
    ON (public.covenant_ids(inputs, outputs)) FROM public.transactions;
ANALYZE public.transactions;
