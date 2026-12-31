-- Run only in a NEW disposable database using psql -f. The metadata
-- migration commits, and the index must be built outside a transaction.
\set ON_ERROR_STOP on
CREATE TYPE public.transactions_inputs AS (
    index smallint, previous_outpoint_hash bytea, previous_outpoint_index smallint,
    sig_op_count smallint, previous_outpoint_script bytea, previous_outpoint_amount bigint
);
CREATE TYPE public.transactions_outputs AS (
    index smallint, amount bigint, script_public_key bytea, script_public_key_address text
);
CREATE TABLE public.transactions (
    transaction_id bytea PRIMARY KEY, accepted_by bytea,
    inputs public.transactions_inputs[], outputs public.transactions_outputs[]
);
INSERT INTO public.transactions VALUES (
    decode(repeat('cd', 32), 'hex'), decode(repeat('ee', 32), 'hex'),
    ARRAY[ROW(0, NULL, 0, 1, NULL, 42)::public.transactions_inputs],
    ARRAY[ROW(0, 40, NULL, 'legacy')::public.transactions_outputs]
);
CREATE VIEW public.legacy_reader AS SELECT transaction_id, inputs, outputs FROM public.transactions;
CREATE TEMP TABLE original AS SELECT pg_relation_filenode('public.transactions') AS filenode;

\ir ../migrations/002_covenants.sql
\ir ../migrations/003_covenant_index.sql
\ir ../migrations/005_transaction_fields.sql
\ir ../migrations/002_covenants.sql
\ir ../migrations/003_covenant_index.sql
\ir ../migrations/005_transaction_fields.sql

DO $$
BEGIN
    IF (SELECT filenode FROM original) <> pg_relation_filenode('public.transactions') THEN
        RAISE EXCEPTION 'Migration rewrote the transaction heap';
    END IF;
    IF NOT EXISTS (SELECT FROM pg_statistic_ext
                   WHERE stxrelid = 'public.transactions'::regclass
                     AND stxname = 'st_transactions_covenant_ids') THEN
        RAISE EXCEPTION 'Missing statistics for sparse covenant lookups';
    END IF;
    IF NOT EXISTS (
        SELECT FROM public.legacy_reader
        WHERE (inputs[1]).previous_outpoint_amount = 42
          AND (outputs[1]).amount = 40
          AND (outputs[1]).script_public_key_address = 'legacy'
          AND (inputs[1]).covenant_id IS NULL
          AND (inputs[1]).compute_budget IS NULL
          AND (inputs[1]).sequence IS NULL
          AND (inputs[1]).signature_script IS NULL
          AND (outputs[1]).covenant_id IS NULL
          AND (outputs[1]).authorizing_input IS NULL
          AND public.covenant_ids(inputs, outputs) = '{}'::bytea[]
    ) THEN
        RAISE EXCEPTION 'Legacy arrays or dependent view changed unexpectedly';
    END IF;
    IF EXISTS (SELECT FROM public.transactions WHERE storage_mass IS NOT NULL
               OR lock_time IS NOT NULL OR gas IS NOT NULL OR extra IS NOT NULL) THEN
        RAISE EXCEPTION 'Legacy transaction fields must be unknown';
    END IF;
END
$$;
\ir covenants.sql
