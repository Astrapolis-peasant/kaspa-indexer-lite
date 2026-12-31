# KCC-20 transfer indexing

This writer indexes net token movements for three reviewed builds with 112-byte [KCC-20 states](https://docs.kaspa.org/programmability/kccs/kcc20). The pinned program fingerprints and positive/negative fixtures live in [the decoder](../src/kcc20.rs). The three template IDs start with `9703112e`, `3c1a50ad` and `ff3ae732`. Recognition uses the entire non-state program. Neither labels nor a header alone are sufficient. The earlier 46-byte format, custom contracts, new templates and KRC-20 are outside this decoder.

## Use the index

Read `public.kcc20_transfers`. A row is the signed change for one owner in one token family and class within an accepted transaction. Use the full token ID, owner scheme and 32-byte owner. Scheme 0 is a Schnorr public key, 1 and 2 are key hashes, 3 is a script and 4 identifies a covenant. Amounts are integer token base units. Apply declared decimal precision separately. The default class is 32 zero bytes. The physical table stores that value as NULL to save space.

```sql
SELECT encode(token_id, 'hex') AS token,
       encode(extension_commitment, 'hex') AS class,
       owner_scheme, encode(owner, 'hex') AS owner, amount
FROM public.kcc20_transfers
WHERE transaction_id = decode('516103fe18b9c130aa8f7208b8100b8f9175197f84a7825abd19a55f29c9fd0b', 'hex')
ORDER BY amount;
```

Negative amounts are debits. Positive amounts are credits. Netting removes change and self-only rearrangements. The stats runner counts distinct `(transaction_id, token_id)` pairs. Use its published counts. Multiple senders or recipients can occur. Do not infer a particular pairing. This transfer index excludes issuance, burns and initial distributions, so summing the deltas cannot establish a complete holder balance or supply.

## Writer and rollback

Existing installations need migrations 004 through 007 in order. Coordinate [migration 005](../README.md#transaction-fields) with the writer upgrade. It changes the positional input type, so a pre-005 writer cannot be used for rollback after 005. Migration 006 adds the state cache and migration 007 adds issuer evidence. Both preserve existing rows. KCC-20 detection works even with `--signature-scripts none`.

The normal full Borsh VCP feed supplies the spent scripts and signature scripts. The writer groups input and output bindings by covenant ID, verifies the leader and delegators and checks P2SH commitments, class and quantity conservation. It trusts the accepting node for consensus authorization. New IDs using known templates are detected without a network lookup. Unrecognized programs yield no rows. A recognized family that fails validation logs the transaction and reason and yields no movement. Investigate any such warning before claiming coverage.

A new installation uses `schema.sql`. For an upgrade, keep a consistent backup and a rollback executable compatible with the database schema. Set the libpq variables for `psql` and `DATABASE_URL` for the backfill to the same database.

```sh
cargo test --release --locked
cargo build --release --locked
psql -X -v ON_ERROR_STOP=1 -f migrations/004_kcc20.sql
# Skip 005 if already installed. Stop the old writer before changing the input type.
psql -X -v ON_ERROR_STOP=1 -f migrations/005_transaction_fields.sql
psql -X -v ON_ERROR_STOP=1 -f migrations/006_kcc20_states.sql
psql -X -v ON_ERROR_STOP=1 -f migrations/007_kcc20_issuers.sql
```

The new writer commits token rows, chain checkpoint and accepted transactions together. A reorg clears acceptance and deletes corresponding changes in the same database transaction. The view additionally requires a current acceptance. For a rollback, restore a schema-compatible writer and keep the new objects. Record the last good checkpoint. Recheck both transfer and state coverage from that checkpoint before re-enabling token reads.

## Verified output states for holder statistics

`public.kcc20_states` caches the interpretation of each verified P2SH script. The live writer stores these proofs in the same transaction as accepted blocks. The decoder covers transfer inputs and outputs even when the net owner changes cancel, supported mint and admin calls, paired public-mint seed deployments and recognized market launches. It uses the full VCP witness even when the signature retention policy omits that witness from storage. Include `backfill/seed/*.bin` in the Rust build context.

- A token row has a nonnegative base-unit quantity, a scheme and a 32-byte owner. A NULL extension denotes the default class.
- A reviewed issuer contract has NULL owner, scheme, amount and extension. Its controls and mint allowances confer no token balance.
- A missing script remains unresolved. Unsupported contracts and opaque genesis outputs can require new evidence.

The same script can lock multiple outpoints and can reappear after a reorg. The cache survives reorgs. Only the stats runner decides which accepted outpoints are unspent at its checkpoint. Use its published data for holder counts, rankings, outstanding supply and maximum supply. Never derive these figures from transfer deltas or by counting rows in the cache.

### Verified issuance allowances

The [issuer decoder](../src/kcc20/issuance.rs) checks the non-state program fingerprint, state field widths and complete P2SH commitment before classifying an issuer. `public.kcc20_issuers` stores one additional row only for verified issuer scripts.

| Kind | Evidence | Remaining base units |
| --- | --- | --- |
| `minter` | Reviewed 8,499-byte [BridgeMint](https://kaspador.github.io/kusdt-docs/contracts/bridge-mint/) program with a supported default-class state | First eight-byte counter, including zero |
| `seed` | Pinned 1,355-byte or 1,408-byte TokenSeed creating zero-balance outputs | NULL |
| `unknown` | Reviewed 1,473-byte issuer without a proven lifetime allowance, or unsupported BridgeMint fields | NULL |

BridgeMint bytes 35 through 42 hold the remaining lifetime quantity as a little-endian integer. The three following counters govern replenishment of a temporary rate limit. Pausing retains the remaining lifetime quantity. The decoder leaves the allowance unknown for a negative quantity, invalid pause flag, non-default extension class or unsupported optional fields.

The stats runner can publish a maximum from the outstanding balance and remaining allowances only when the full set of live minting rights is proven. It must exclude spent issuers, count each eligible outpoint even if multiple outputs share a script, ignore seeds and withhold the cap if an issuer proof is missing or unknown. A family without a verified minter has no proven allowance-based cap.

### Import a verified state archive

Set `DATABASE_URL` for the indexer database. Supply a directory with the `templates.tsv` and `states.tsv` formats below. An optional `issuers.tsv` contains the 35-byte P2SH script and full issuer redeem script as tab-separated hex. The similarly named `issuance.tsv` belongs to transfer replay. State mode ignores the transfer manifest and never writes transfers.

```sh
target/release/kcc20-backfill --states-only ./verified-states
target/release/kcc20-backfill --states-only ./verified-states --apply
target/release/kcc20-backfill --states-only ./verified-states
```

The default mode checks every supplied token and issuer against its pinned program, field layout and exact script commitment. Applying the archive inserts missing scripts and issuer evidence atomically. After migration 007, rerun this import with `issuers.tsv` to populate missing issuer records even if the scripts already exist in `kcc20_states`. The reported `new_rows` includes rows in both tables. A conflicting stored interpretation aborts the import. The final check should report `new_rows=0`. This verifies the supplied evidence only. After historical repairs, rebuild the explorer stats snapshot and audit coverage of every unspent outpoint before publishing figures.

### Rebuilding proof files from local evidence

If the verified state archive is already available, use the importer above. To regenerate it from a frozen transfer collection, set `snapshot` to the collection root containing `candidates.tsv.gz`, `raw/*.json.gz` and `import/{issuance,states}.tsv`. The local indexer database needs the explorer token directory and a valid checkpoint. An additional directory supplies archived raw market launch witnesses for older transactions whose input scripts were not retained. Use accepted transaction JSON batches in the format written by `kcc20_raw.py`. The preparation commands make no outgoing requests.

```sh
psql -XqAt -v ON_ERROR_STOP=1 "$DATABASE_URL" -f backfill/kcc20_evidence.sql > local.jsonl
python3 backfill/kcc20_issuers.py "$snapshot" issuers.tsv
python3 backfill/kcc20_holders.py "$snapshot/import" local.jsonl "$market_witnesses" issuers.tsv verified-states
```

The evidence export includes accepted genesis transactions and later retained witnesses. The preparer verifies issuer continuations against the old snapshot, checks market allocations against the local output scripts and uses locally retained signatures to cover transfers after the frozen archive. Use the Rust importer on the resulting directory and run the explorer backfill and holder audit. Unknown outputs must stay unresolved until a matching proof is available.

The two compiled TokenSeed templates under `backfill/seed/` come from the Argent reference implementation at [c8a08711](https://github.com/argent-lang/kcc20-reference/blob/c8a087117735a1f87c5c6d115fcddeaf2562c784/fixtures/public-mint/artifact.json) and [b7824660](https://github.com/argent-lang/kcc20-reference/blob/b78246607b8e860286528f98f484dc2813d7b22e/fixtures/public-mint/artifact.json). Use the TokenSeed actor's template prefix, two 32-byte zero pushes and its suffix. The paired genesis recognizer inserts the funding public key in the first push and requires exact equality with the second output's P2SH commitment. These contracts can create receiving outputs with zero tokens. The Rust decoder pins their non-state bytes and validates the state layout independently.

## Verify and import a prepared transfer archive

Use a trusted checksum for the complete directory. The manifest fixes the requested scope. A shortened manifest cannot establish completeness. Each tab-separated file is headerless and encodes bytes as hex.

| File | Columns |
| --- | --- |
| `manifest.tsv` | Transaction ID, accepting block hash, token ID |
| `templates.tsv` | Template ID, sample redeem script |
| `states.tsv` | Committed P2SH script, template ID, serialized 112-byte state |
| `issuance.tsv` | Transaction ID, token ID, issuer dispatch tag, redeem script |

```sh
target/release/kcc20-backfill ./archive
target/release/kcc20-backfill ./archive --apply
target/release/kcc20-backfill ./archive
```

The first command is read-only. Compare its coverage and proposed changes with the expected manifest. The apply command locks the referenced transactions and commits the archive atomically. A different accepting hash, unsupported or missing state, invalid leader, supply or class mismatch, or conflicting stored delta aborts the import. Repeating the check should report `new_rows=0`. A lock timeout rolls back all changes. Retry after confirming the affected transactions are still accepted.

## Build a snapshot

Use a fresh directory for each collection. The Python tools require Python 3.9+ and `psql`. They collect public records from [KasCov](https://kascov.io/) and the [Kaspa archive](https://api.kaspa.org/docs) and rely on an existing local KIP-20 index, including the historical bindings. The directory discovers candidate IDs only. The feed can omit a token, a state, or newer activity. Event labels and external transaction acceptance never override local records.

```sh
work=./kcc20-snapshot
python3 backfill/kcc20_directory.py "$work/directory"
python3 backfill/kcc20_snapshot.py "$work/directory/ids-modern.txt" "$work"
python3 backfill/kcc20_events.py "$work/directory/ids-modern.txt" "$work/events"
python3 backfill/kcc20_states.py "$work"
if test -s "$work/unmatched.txt"; then
    python3 backfill/kcc20_raw.py "$work/unmatched.txt" "$work/raw"
    python3 backfill/kcc20_states.py "$work"
fi
test ! -s "$work/unmatched.txt" && test ! -s "$work/unknown.tsv" &&
    target/release/kcc20-backfill "$work"
```

The snapshot selects all accepted transactions for the requested IDs with the partial GIN index. Its manifest retains families with both inputs and outputs. States are recovered from candidate output fields and revealed redeem scripts. A candidate must reproduce the full local locking script. Historical verification checks these commitments and net changes, without replaying each witness. Non-transfer issuer interactions are separated by the spent program. Collecting events resumes from cached pages. Start a fresh collection for a newer tail. Use `--reuse-snapshot` to regenerate the manifest from an existing `candidates.tsv.gz`. If unresolved rows remain, inspect the missing preimages or unknown programs and keep that snapshot out of the index until resolved.

After switching writers, collect another directory and snapshot. Compare sorted manifest lines with the old snapshot, including the accepting hash. Investigate removed lines, recover any added records, and recheck. Do not treat the directory as an exhaustive inventory of never-revealed or unsupported contracts.

## Tests

Run `python3 -m unittest discover -s backfill` with `backfill/requirements.txt` installed. For the database tests set `TEST_DATABASE_URL` to a disposable database with the current schema. Run the Python suite again and `cargo test --release --locked --bin kaspa-indexer-lite -- --ignored`. Confirm that a live replay and archive restore give identical owner rows and that the following check returns no groups.

```sql
SELECT transaction_id, token_id, extension_commitment
FROM public.kcc20_transfers
GROUP BY 1, 2, 3
HAVING sum(amount) <> 0 OR count(*) < 2;
```
