-- Sparse signed net changes. A standard transfer has exactly one class
-- per (transaction, covenant). NULL represents the all-zero extension.
BEGIN;
SET LOCAL lock_timeout = '5s';

CREATE TABLE IF NOT EXISTS public.kcc20_deltas (
    transaction_id BYTEA NOT NULL CHECK (octet_length(transaction_id) = 32),
    token_id BYTEA NOT NULL CHECK (octet_length(token_id) = 32),
    owner BYTEA NOT NULL CHECK (octet_length(owner) = 32),
    owner_scheme SMALLINT NOT NULL CHECK (owner_scheme BETWEEN 0 AND 4),
    amount BIGINT NOT NULL CHECK (amount <> 0),
    extension BYTEA CHECK (octet_length(extension) = 32 AND extension <> decode(repeat('00',32),'hex')),
    PRIMARY KEY (transaction_id, token_id, owner_scheme, owner)
);
CREATE INDEX IF NOT EXISTS idx_kcc20_token ON public.kcc20_deltas (token_id);
CREATE INDEX IF NOT EXISTS idx_kcc20_owner ON public.kcc20_deltas (owner, owner_scheme);

-- Reorgs erase physical rows in the same transaction as the acceptance reset.
-- The join also excludes any missing or unaccepted transaction after a restore.
CREATE OR REPLACE VIEW public.kcc20_transfers AS
SELECT d.transaction_id, d.token_id, d.owner_scheme, d.owner, d.amount,
       COALESCE(d.extension, decode(repeat('00',32),'hex')) AS extension_commitment,
       t.accepted_by, t.block_time
FROM public.kcc20_deltas d JOIN public.transactions t USING(transaction_id)
WHERE t.accepted_by IS NOT NULL;

COMMIT;
