# KIP-20 capture and replay

The Rust writer uses full Borsh virtual-chain responses. It stores each input's spent UTXO ID and each bound output's ID and zero-based authorizing input. ID lookups use accepted transactions only. A transaction can touch more than one ID, spend without creating another bound output, or split one bound input across outputs.

## Existing installations

Use a staging database first. Preserve a database backup and the matching old binary. The SQLx composite layout changes when migrations 002 and 005 commit. Stop every old writer before applying them. Build the new writer first and record the current checkpoint. A service restart resumes from its database tip.

```sh
cargo build --locked --release
psql -X -v ON_ERROR_STOP=1 "$DATABASE_URL" -f migrations/002_covenants.sql
psql -X -v ON_ERROR_STOP=1 "$DATABASE_URL" -f migrations/004_kcc20.sql
psql -X -v ON_ERROR_STOP=1 "$DATABASE_URL" -f migrations/005_transaction_fields.sql
psql -X -v ON_ERROR_STOP=1 "$DATABASE_URL" -f migrations/006_kcc20_states.sql
psql -X -v ON_ERROR_STOP=1 "$DATABASE_URL" -f migrations/007_kcc20_issuers.sql
```

Start the new binary. Check that chain and DAG checkpoints advance. If legacy spam-flagged rows might expire during replay, start with `--prune false` and restart with pruning enabled after the import. Rows already pruned require recovery from a backup. The node needs Borsh wRPC and v2.3.0 covenant fields. The optional node covenant index is unnecessary for capture. When ready, build the partial index separately in autocommit mode. This can run with the new writer active and scans the existing table.

```sh
psql -X -v ON_ERROR_STOP=1 "$DATABASE_URL" -f migrations/003_covenant_index.sql
```

These scripts accept a repeat run. Migration 003 also collects planner statistics on the ID expression. After a large backfill or initial sync, run `ANALYZE public.transactions;` to refresh those statistics. If an interrupted build leaves an invalid index, inspect it and rebuild before relying on indexed queries. Reload any PostgREST schema cache. Consumers that serialize composite outputs directly will see the two new nullable fields. Consumers serializing inputs directly may also receive large signature scripts, depending on [script retention](../README.md#transaction-fields). A rollback needs a binary compatible with the extended types or a matching database restore. Do not resume the old writer against the extended composites.

Covenant repair preserves the additional attributes but does not recover any of them. For old rows these fields remain NULL.

## Backfill

From the repository root, install `backfill/requirements.txt` in a Python 3.10+ virtual environment on Linux or macOS. Set `DATABASE_URL` to the intended PostgreSQL database only for the restore step. Keep replay directories outside the repository.

**Local node.** Enable JSON wRPC on localhost. Pick a fixed, confirmed accepting DAA at or below the indexed tip. To bridge a binary switch, use the last old-writer checkpoint. The default start is the node's current pruning point, exclusive.

```sh
python backfill/collect.py node "$SPOOL" --end-daa "$END_DAA"
python backfill/restore.py "$SPOOL"
python backfill/restore.py "$SPOOL" --apply
python backfill/restore.py "$SPOOL"
```

Each page is committed to disk by atomic rename. Repeat collection with the same arguments to resume. Use `--after-hash HASH --after-daa SCORE` together for an explicit exclusive starting checkpoint, or to start a new adjacent range. `--max-pages 1` bounds a smoke test. A reorg, a pruned cursor, a missing UTXO or an unconfirmed cutoff stops replay. Resume from a surviving predecessor in a new directory if a saved cursor is no longer on chain. Keep the range manifests so that gaps and overlaps are explicit.

**Archive.** A pruned node cannot recover all historical bindings. Use a KasCov-compatible event feed with a Kaspa REST transaction search endpoint supporting the intended volume. Archive start DAA is inclusive with an initial event offset of zero. For a mainnet history run, start at Toccata activation (474165565) and end at the oldest node replay's exclusive start DAA.

```sh
NODE_START_DAA=$(python -c 'import json,sys; print(json.load(open(sys.argv[1]))["start"]["daa"])' "$SPOOL/source.json")
python backfill/collect.py archive "$ARCHIVE_SPOOL" --events-base "$EVENTS_BASE" \
    --rest-base "$REST_BASE" --after-daa 474165565 --end-daa "$NODE_START_DAA" \
    --page-size 250 --delay 1
python backfill/restore.py "$ARCHIVE_SPOOL"
# After reviewing the dry run and checking archive coverage
python backfill/restore.py "$ARCHIVE_SPOOL" --apply
python backfill/restore.py "$ARCHIVE_SPOOL"
```

The collector pages by DAA and event offset, deduplicates candidate transaction IDs and checks their accepting blocks and covenant IDs against full transaction details. It retains all bound inputs and outputs. A public sample or the end of an event feed cannot prove full historical coverage. Reconcile overlapping ranges with node results and obtain an independent archive before reporting complete history. Use an authorized bulk provider for large runs. The supplied ten-record `tests/covenant-sample.json` contains selected mainnet examples only.

**Validation and writes.** Restore defaults to read-only. It also accepts a JSON object with `network` set to `mainnet` and a `transactions` list in the example format. Each transaction must include all its bindings. For a directory, restore checks page order and requires completed collection unless `--allow-partial` is explicit. Run a dry pass across the complete input first.

With `--apply`, each batch locks transaction rows in ID order, checks canonical acceptance, DAA, previous outpoints, output amounts, input positions and known parent IDs. It fills missing fields, preserves other array values, and clears the spam flag on covenant activity. Missing or conflicting data rolls back that batch. Investigate the reported record and rerun from the same directory. Previous batches stay committed and equal rows are skipped. No block, address or live-tip rows are added. Do not replay the normal writer with `--start-hash` into a populated database. That can duplicate address history.

## Lookup and tests

Pass a 32-byte ID. The observed UTXO function checks the exact previous outpoint against accepted spends. Missing historical data can make this set incomplete or leave a spent output apparently unspent. It is unsuitable for authoritative balances until reconciled. For a known ID the node's optional `--utxoindex --covenant-index` lookup can verify the current set.

```sql
SELECT transaction_id, accepted_by FROM public.covenant_history(decode(:'id', 'hex'));
SELECT * FROM public.covenant_observed_utxos(decode(:'id', 'hex'));
```

Run the following against two newly created, empty disposable databases. The upgrade test commits schema changes. The Python integration test uses a rolled-back transaction.

```sh
cargo test --locked --release
psql -X -v ON_ERROR_STOP=1 "$UPGRADE_TEST_URL" -f tests/covenants_upgrade.sql
psql -X -v ON_ERROR_STOP=1 "$TEST_DATABASE_URL" -f schema.sql -f tests/covenants.sql
export TEST_DATABASE_URL
python -m unittest discover -s backfill
```
