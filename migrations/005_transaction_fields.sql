-- Run after 002 with the old writer stopped. SQLx serializes composites
-- positionally. Existing rows and old array elements read as NULL for the
-- appended fields. No table rewrite or historical validation scan is needed.
BEGIN;
SET LOCAL lock_timeout = '5s';

DO $$
DECLARE
    input_type oid := (SELECT typrelid FROM pg_type WHERE oid = 'public.transactions_inputs'::regtype);
    layout text[];
    field record;
BEGIN
    IF (SELECT count(*) FROM pg_attribute WHERE attrelid = input_type AND attnum > 0) = 7 THEN
        ALTER TYPE public.transactions_inputs
            ADD ATTRIBUTE compute_budget integer,
            ADD ATTRIBUTE sequence numeric(20,0),
            ADD ATTRIBUTE signature_script bytea;
    END IF;

    SELECT array_agg(attname || ' ' || format_type(atttypid, atttypmod) ORDER BY attnum)
    INTO layout FROM pg_attribute WHERE attrelid = input_type AND attnum > 0;
    IF layout IS DISTINCT FROM ARRAY[
        'index smallint', 'previous_outpoint_hash bytea', 'previous_outpoint_index smallint',
        'sig_op_count smallint', 'previous_outpoint_script bytea', 'previous_outpoint_amount bigint',
        'covenant_id bytea', 'compute_budget integer', 'sequence numeric(20,0)', 'signature_script bytea'
    ] THEN
        RAISE EXCEPTION 'Incompatible transactions_inputs layout: %', layout;
    END IF;

    ALTER TABLE public.transactions
        ADD COLUMN IF NOT EXISTS storage_mass numeric(20,0),
        ADD COLUMN IF NOT EXISTS lock_time numeric(20,0),
        ADD COLUMN IF NOT EXISTS gas numeric(20,0),
        ADD COLUMN IF NOT EXISTS extra jsonb;

    FOR field IN SELECT * FROM (VALUES
        ('storage_mass', 'numeric(20,0)', 'transactions_storage_mass_u64', 'storage_mass BETWEEN 0 AND 18446744073709551615'),
        ('lock_time',    'numeric(20,0)', 'transactions_lock_time_u64',    'lock_time BETWEEN 0 AND 18446744073709551615'),
        ('gas',          'numeric(20,0)', 'transactions_gas_u64',          'gas BETWEEN 0 AND 18446744073709551615'),
        ('extra',        'jsonb',         'transactions_extra_object',     'jsonb_typeof(extra) = ''object''')
    ) AS fields(col, datatype, constraint_name, predicate)
    LOOP
        IF NOT EXISTS (
            SELECT FROM pg_attribute
            WHERE attrelid = 'public.transactions'::regclass AND attname = field.col
              AND format_type(atttypid, atttypmod) = field.datatype
              AND NOT attisdropped AND NOT attnotnull AND NOT atthasdef
        ) THEN
            RAISE EXCEPTION 'Expected nullable transactions.% (%) without a default', field.col, field.datatype;
        END IF;
        IF NOT EXISTS (
            SELECT FROM pg_constraint WHERE conrelid = 'public.transactions'::regclass
              AND conname = field.constraint_name AND contype = 'c'
        ) THEN
            -- Enforce on inserts and updates immediately, even on a large existing table.
            EXECUTE format('ALTER TABLE public.transactions ADD CONSTRAINT %I CHECK (%s) NOT VALID',
                           field.constraint_name, field.predicate);
        END IF;
    END LOOP;
END
$$;
COMMIT;
