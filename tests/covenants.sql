-- Run on a disposable database with schema.sql or migrations 002, 003 and 005.
\set ON_ERROR_STOP on
BEGIN;
DO $$
DECLARE
    a bytea := decode(repeat('aa', 32), 'hex');
    b bytea := decode(repeat('bb', 32), 'hex');
    parent bytea := decode(repeat('01', 32), 'hex');
    child bytea := decode(repeat('02', 32), 'hex');
    spend bytea := decode(repeat('03', 32), 'hex');
    prior bytea := decode(repeat('04', 32), 'hex');
    block_id bytea := decode(repeat('11', 32), 'hex');
    ordinary public.transactions_inputs :=
        ROW(0, prior, 0, 0, NULL, 200, NULL, 0, 0, '\x')::public.transactions_inputs;
    change_out public.transactions_outputs :=
        ROW(2, 1, NULL, NULL, NULL, NULL)::public.transactions_outputs;
BEGIN
    IF public.covenant_ids(NULL, NULL) IS DISTINCT FROM '{}'::bytea[] OR
       public.covenant_ids(ARRAY[ordinary], ARRAY[change_out]) IS DISTINCT FROM '{}'::bytea[] THEN
        RAISE EXCEPTION 'Ordinary and NULL inputs/outputs should have no covenant IDs';
    END IF;

    INSERT INTO public.transactions(transaction_id, accepted_by, inputs, outputs)
    VALUES
        (parent, block_id, ARRAY[ordinary], ARRAY[
            ROW(0, 120, NULL, NULL, a, 0)::public.transactions_outputs,
            ROW(1, 70, NULL, NULL, b, 0)::public.transactions_outputs,
            change_out
        ]),
        (child, block_id, ARRAY[
            ROW(0, parent, 0, 0, NULL, 120, a, 65535, 18446744073709551615, '\x00ff')::public.transactions_inputs
        ], ARRAY[
            ROW(0, 80, NULL, NULL, a, 0)::public.transactions_outputs,
            ROW(1, 30, NULL, NULL, a, 0)::public.transactions_outputs,
            change_out
        ]),
        (spend, block_id, ARRAY[
            ROW(0, child, 0, 0, NULL, 80, a, NULL, NULL, NULL)::public.transactions_inputs,
            ROW(1, prior, 1, 0, NULL, 5, b, NULL, NULL, NULL)::public.transactions_inputs
        ], ARRAY[ROW(0, 84, NULL, NULL, NULL, NULL)::public.transactions_outputs]);

    UPDATE public.transactions SET storage_mass = 18446744073709551615, lock_time = 0,
        gas = 18446744073709551615, extra = '{"future":{"value":1}}' WHERE transaction_id = child;
    IF NOT EXISTS (
        SELECT FROM public.transactions WHERE transaction_id = parent AND (inputs[1]).compute_budget = 0
          AND (inputs[1]).sequence = 0 AND (inputs[1]).signature_script = '\x'::bytea
          AND storage_mass IS NULL AND lock_time IS NULL AND gas IS NULL AND extra IS NULL
    ) OR NOT EXISTS (
        SELECT FROM public.covenant_history(a) WHERE transaction_id = child
          AND (inputs[1]).compute_budget = 65535 AND (inputs[1]).sequence = 18446744073709551615
          AND (inputs[1]).signature_script = '\x00ff'::bytea AND storage_mass = 18446744073709551615
          AND lock_time = 0 AND gas = 18446744073709551615 AND extra = '{"future":{"value":1}}'::jsonb
    ) THEN
        RAISE EXCEPTION 'Transaction fields did not round-trip';
    END IF;
    BEGIN
        UPDATE public.transactions SET storage_mass = -1 WHERE transaction_id = parent;
        RAISE EXCEPTION 'Negative storage mass accepted';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    BEGIN
        UPDATE public.transactions SET lock_time = 18446744073709551616 WHERE transaction_id = parent;
        RAISE EXCEPTION 'Oversized lock time accepted';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    BEGIN
        UPDATE public.transactions SET gas = -1 WHERE transaction_id = parent;
        RAISE EXCEPTION 'Negative gas accepted';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    BEGIN
        UPDATE public.transactions SET extra = '[]' WHERE transaction_id = parent;
        RAISE EXCEPTION 'Non-object extra accepted';
    EXCEPTION WHEN check_violation THEN NULL;
    END;

    IF (SELECT count(*) FROM public.covenant_history(a)) <> 3 OR
       (SELECT count(*) FROM public.covenant_history(b)) <> 2 OR
       EXISTS (SELECT FROM public.covenant_history(NULL)) THEN
        RAISE EXCEPTION 'Missing spend-only event, missing-parent spend or duplicate transaction';
    END IF;
    IF (SELECT count(*) FROM public.covenant_observed_utxos(a)) <> 1 OR
       NOT EXISTS (SELECT FROM public.covenant_observed_utxos(a)
                   WHERE transaction_id = child AND output_index = 1
                     AND authorizing_input = 0 AND amount = 30) OR
       (SELECT sum(amount) FROM public.covenant_observed_utxos(b)) IS DISTINCT FROM 70::numeric THEN
        RAISE EXCEPTION 'Expected the unspent sibling and the unrelated covenant';
    END IF;

    UPDATE public.transactions SET accepted_by = NULL WHERE transaction_id = spend;
    IF (SELECT sum(amount) FROM public.covenant_observed_utxos(a)) IS DISTINCT FROM 110::numeric OR
       (SELECT count(*) FROM public.covenant_history(b)) <> 1 THEN
        RAISE EXCEPTION 'An orphan spend must not hide an accepted output';
    END IF;
    UPDATE public.transactions SET accepted_by = NULL WHERE transaction_id = child;
    IF (SELECT sum(amount) FROM public.covenant_observed_utxos(a)) IS DISTINCT FROM 120::numeric THEN
        RAISE EXCEPTION 'Orphan creation must disappear and parent must return';
    END IF;
    UPDATE public.transactions SET accepted_by = block_id WHERE transaction_id IN (child, spend);
    IF (SELECT sum(amount) FROM public.covenant_observed_utxos(a)) IS DISTINCT FROM 30::numeric THEN
        RAISE EXCEPTION 'Reacceptance must restore the same result';
    END IF;
END
$$;
ROLLBACK;
