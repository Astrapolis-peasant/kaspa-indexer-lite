-- Immutable, verified issuer state. Each live outpoint contributes separately
-- to the runner snapshot, even when several outputs use the same script.
BEGIN;
SET LOCAL lock_timeout = '5s';
CREATE TABLE IF NOT EXISTS public.kcc20_issuers (
    script BYTEA PRIMARY KEY REFERENCES public.kcc20_states(script) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('minter', 'seed', 'unknown')),
    remaining BIGINT CHECK (remaining >= 0),
    CHECK ((remaining IS NOT NULL) = (kind = 'minter'))
);
COMMIT;
