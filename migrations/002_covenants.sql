-- Apply with psql -v ON_ERROR_STOP=1 -f migrations/002_covenants.sql
-- Stop the old SQLx writer first. Existing array elements read as NULL for
-- appended attributes. Run 003 separately once ready to build the index.
BEGIN;
SET LOCAL lock_timeout = '5s';

DO $$
DECLARE
    attr record;
    rel oid;
    existing pg_attribute%ROWTYPE;
BEGIN
    -- SQLx encodes composites positionally. Reject incompatible layouts
    -- rather than appending fields at a different offset on a retry.
    FOR attr IN
        SELECT * FROM (VALUES
            ('public.transactions_inputs'::regtype, 7, 'covenant_id', 'bytea'::regtype),
            ('public.transactions_outputs'::regtype, 5, 'covenant_id', 'bytea'::regtype),
            ('public.transactions_outputs'::regtype, 6, 'authorizing_input', 'integer'::regtype)
        ) AS fields(typ, pos, field, datatype)
    LOOP
        SELECT typrelid INTO rel FROM pg_type WHERE oid = attr.typ;
        SELECT * INTO existing FROM pg_attribute
          WHERE attrelid = rel AND attnum = attr.pos;
        IF FOUND THEN
            IF existing.attisdropped OR existing.attname <> attr.field
               OR existing.atttypid <> attr.datatype THEN
                RAISE EXCEPTION 'Expected %.% (%) at position %',
                    attr.typ, attr.field, attr.datatype, attr.pos;
            END IF;
        ELSIF (SELECT max(attnum) FROM pg_attribute WHERE attrelid = rel) = attr.pos - 1 THEN
            EXECUTE format('ALTER TYPE %s ADD ATTRIBUTE %I %s',
                           attr.typ, attr.field, attr.datatype);
        ELSE
            RAISE EXCEPTION 'Unexpected composite layout for %', attr.typ;
        END IF;
    END LOOP;
END
$$;

\ir covenant_functions.sql
COMMIT;
