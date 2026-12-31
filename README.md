# kaspa-indexer-lite

A lightweight Kaspa blockchain indexer that uses the Virtual Chain (VCP) RPC endpoint with borsh encoding to index transactions, blocks, and address mappings into PostgreSQL.

## Architecture

```
kaspad (borsh wRPC :17110)
    │
    ├── VCP fetcher ─▶ mpsc(5) ─▶ VCP consumer ─▶ chain_blocks + transactions + addresses_transactions
    └── DAG fetcher ─▶ mpsc(5) ─▶ DAG consumer ─▶ dag_blocks (headers only)
```

- **VCP fetcher** polls `getVirtualChainFromBlockV2` with full verbosity for chain blocks + tx bodies.
- **DAG fetcher** polls `getBlocks` (headers + verbose_data, no tx bodies) for every DAG block.
- **Pruner** runs hourly, deleting expired `dag_blocks` and spam transactions older than 7 days. Chain blocks and non-spam transactions are kept forever.
- Backpressure: 5-response channel per side (~1,750 chain blocks or ~5,000 DAG blocks buffered).
- Automatic reconnection on kaspad disconnect.

## What gets indexed

| Table | Writer | Description |
|---|---|---|
| `dag_blocks` | DAG consumer | Every DAG block kaspad returns. Full header + `selected_parent`, `parents`, `tx_count`. Pruned after 7 days. |
| `chain_blocks` | VCP consumer | Blocks on the virtual chain with full headers. `tx_count`, `selected_parent` (= previous chain block). Kept forever. |
| `transactions` | VCP consumer | Tx data with inputs/outputs as composite type arrays. Includes `is_spam` flag. Spam txs pruned with their dag_blocks. |
| `kcc20_deltas` | VCP consumer | Signed base-unit changes per token and owner. Reorgs remove affected rows. |
| `kcc20_states` | VCP consumer and state importer | Verified token and issuer script interpretations. Each distinct script is stored once. |
| `kcc20_issuers` | VCP consumer and state importer | Verified issuer kind and any proven remaining lifetime issuance allowance, keyed by script. |
| `addresses_transactions` | VCP consumer | Address → tx lookup (Rust-side deduped). Spam entries pruned with their transactions. |

The VCP and DAG consumers write different tables. Covenant backfill locks only the affected transaction rows in each batch.

Each transaction stores:
- `block_hash` — the DAG block that included the transaction
- `accepted_by` — the chain block that accepted/confirmed it
- `is_spam` — detected at insert time (1-in/1-out, mass=1624, fee=2036, <1 KAS output)
- `inputs` / `outputs` — composite type arrays (not JSONB)

## Transaction fields

The writer keeps the node's `storageMass`, `lockTime` and `gas` in `transactions.storage_mass`, `lock_time` and `gas`. The existing `mass` column still holds `verboseData.computeMass`. Each input stores `compute_budget`, `sequence` and an optional binary `signature_script`. The latter contains the unlocking data. The spent output's locking script is in `previous_outpoint_script`. Numeric zero and an empty script are distinct from SQL NULL. The four unsigned 64-bit fields use exact decimals, including the maximum sequence number.

The nullable `extra` JSONB object reserves space for future transaction attributes. The writer leaves it NULL today. A new RPC field needs a compatible Borsh decoder and an explicit mapping before it can populate this object. Reaccepting the same full hash preserves existing extensions when the writer has none. A changed hash invalidates old extensions.

Choose script retention with `--signature-scripts`. The KCC-20 decoder receives the full node response in every mode.

| Value | Input scripts retained in PostgreSQL |
|---|---|
| `all` (default) | Every available script |
| `covenants` | All inputs of transactions spending or creating a covenant-bound output, including genesis and spend-only transactions |
| `none` | No scripts |

The selection applies to each write, including reacceptance after a reorg. It does not change untouched rows. A pruned node may no longer have omitted scripts. Recovering those requires an archive.

For an existing installation with the covenant and KCC-20 migrations applied, build the updated binaries, stop the old writer and any backfills that use the composite types, then run the following command against the indexer database.

```sh
psql -X -v ON_ERROR_STOP=1 "$DATABASE_URL" -f migrations/005_transaction_fields.sql
psql -X -v ON_ERROR_STOP=1 "$DATABASE_URL" -f migrations/006_kcc20_states.sql
psql -X -v ON_ERROR_STOP=1 "$DATABASE_URL" -f migrations/007_kcc20_issuers.sql
```

Start the matching writer at its saved checkpoint. The migration appends nullable fields without rewriting the transaction table. Historical values remain NULL until independently recovered or reaccepted. Older SQLx binaries cannot write the expanded input type. Keep a compatible rollback build or restore a matching backup. The standalone indexer's `views.sql` exposes the new fields when reapplied. Kascan maintains a separate explorer API projection.

## Covenant indexing

Full VCP responses supply KIP-20 input IDs and output bindings. Ordinary transactions need no new rows. The new columns live inside the existing input and output arrays. A partial GIN index accelerates ID lookups. Spends can be recorded even if the creator predates the database.

For an existing installation, coordinate migration 002 with the binary switch. See [the migration, backfill and verification guide](backfill/README.md) before upgrading. A new installation should apply `schema.sql` with `psql -f` from a complete checkout.

## KCC-20 transfers and output states

Existing installations need migrations 004 through 007 before starting this writer. After 007, replay the [state archive](backfill/KCC20.md#import-a-verified-state-archive) with issuer proofs and rebuild the explorer token snapshot. The live writer verifies token states against spent and created P2SH scripts, caches their owner and quantity and stores signed net changes. Query `public.kcc20_transfers` for accepted movements. The explorer stats runner derives balances and any verifiable maximum supply from accepted unspent outpoints and their verified scripts. A script may be used by many outputs or by none. Never sum the script cache to measure supply. The [KCC-20 guide](backfill/KCC20.md) covers historical recovery and checks.

## Spam detection

The writer always keeps transactions that spend or create covenant outputs. It flags other transactions as spam when all of these conditions apply.
- Not a coinbase transaction
- Exactly 1 input and 1 output
- Compute mass = 1624
- Output amount < 1 KAS (100,000,000 sompi)
- Fee = 2036 sompi (input - output)

Spam transactions are pruned along with their expired dag_blocks by the built-in pruner.

## Pruner

The pruner runs as a background task (every hour) and deletes:
1. `dag_blocks` with `timestamp` older than 7 days (in 1000-row batches)
2. Spam transactions (`is_spam = true`) whose `block_hash` is in the expired dag_blocks
3. Corresponding `addresses_transactions` entries

Chain blocks and non-spam transactions are never pruned.

## Requirements

- Rust 1.96.1 (pinned)
- PostgreSQL 14+ (17 recommended)
- kaspad v2.3.0 with `--rpclisten-borsh` enabled

## Setup

### Database

```bash
createdb kaspa_indexer_lite
psql -U postgres -h localhost kaspa_indexer_lite -f schema.sql
```

### PostgreSQL tuning (recommended for bulk indexing)

```sql
ALTER SYSTEM SET shared_buffers = '4GB';
ALTER SYSTEM SET work_mem = '256MB';
ALTER SYSTEM SET maintenance_work_mem = '2GB';
ALTER SYSTEM SET effective_cache_size = '36GB';
ALTER SYSTEM SET max_wal_size = '8GB';
ALTER SYSTEM SET synchronous_commit = off;
ALTER SYSTEM SET fsync = off;           -- only during initial sync, re-enable after
ALTER SYSTEM SET full_page_writes = off; -- only during initial sync
```

### kaspad

```bash
kaspad --utxoindex --rpclisten-borsh --rpclisten-json --ram-scale=1.0
```

### Build and run

```bash
cargo build --locked --release
./target/release/kaspa-indexer-lite -d postgresql://postgres:postgres@localhost/kaspa_indexer_lite
```

## CLI options

```
-w, --kaspad-ws <URL>          kaspad borsh wRPC URL [default: ws://localhost:17110]
-d, --database-url <URL>       PostgreSQL connection string (required)
-p, --page-size <N>            Blocks per DB transaction [default: 100]
-c, --min-confirmations <N>    Safety buffer behind tip [default: 10]
-i, --poll-interval-ms <MS>    Poll interval when caught up [default: 1000]
-s, --start-hash <HASH>        Override starting block hash
    --db-pool-size <N>         DB connection pool size [default: 4]
    --signature-scripts <MODE> Persist scripts for all, covenants or none [default: all]
    --prune <BOOL>             Enable pruning [default: true]
```

## Reorg handling

On chain reorganization, the VCP response includes `removed_chain_block_hashes`. The VCP consumer:

1. Sets `accepted_by = NULL` on transactions accepted by removed blocks.
2. `DELETE`s the removed hashes from `chain_blocks`.

`dag_blocks` is untouched — the reorged blocks are still valid DAG blocks, they're just not on the virtual chain anymore.

The consumer acknowledges a removals-only page with the surviving tip before fetching again. On reacceptance, the writer refreshes the transaction's acceptance, containing block, hash, mass, input and output arrays, and spam flag.

Deep reorgs beyond the pruning window surface as a VCP error and require a manual reset (truncate the indexer DB and re-sync from pruning point).

## Performance

Tested on WSL2 (12 cores, 48GB RAM) with PostgreSQL 17:

| Batch type | Transactions | Time |
|---|---|---|
| Normal (100 blocks) | ~3-5k tx | 0.07-0.14s |
| Heavy (near pruning point) | ~100-120k tx | 2-3s |

Database growth: ~10 GB/day including indexes at ~78 TPS sustained.

## Schema

See [schema.sql](schema.sql) for the full database schema.
