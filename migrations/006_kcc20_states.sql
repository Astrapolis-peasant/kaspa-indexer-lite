-- Immutable witness cache. One script may lock many outpoints on different
-- branches. The stats runner determines which outpoints are currently live.
BEGIN;
SET LOCAL lock_timeout = '5s';
CREATE TABLE IF NOT EXISTS public.kcc20_states (
    script BYTEA PRIMARY KEY CHECK (
        octet_length(script) = 35 AND substring(script,1,2) = '\xaa20'::bytea
        AND substring(script,35,1) = '\x87'::bytea
    ),
    template BYTEA NOT NULL CHECK (octet_length(template) = 32),
    owner_scheme SMALLINT CHECK (owner_scheme BETWEEN 0 AND 4),
    owner BYTEA CHECK (octet_length(owner) = 32),
    amount BIGINT CHECK (amount >= 0),
    extension BYTEA CHECK (octet_length(extension) = 32 AND extension <> decode(repeat('00',32),'hex')),
    -- A verified issuer has no balance. Unknown scripts have no row at all.
    CHECK ((owner_scheme IS NOT NULL AND owner IS NOT NULL AND amount IS NOT NULL)
        OR (owner_scheme IS NULL AND owner IS NULL AND amount IS NULL AND extension IS NULL))
);
COMMIT;
