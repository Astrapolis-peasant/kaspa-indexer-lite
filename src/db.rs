use kaspa_hashes::Hash;
use sqlx::PgPool;

use crate::models::{DagBlockRow, IndexBatch};
use crate::processor::hash_to_bytes;

const MAX_PARAMS: usize = 60_000; // PostgreSQL limit is 65535

fn bytes_to_hash(bytes: Vec<u8>) -> Option<Hash> {
    if bytes.len() == 32 {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&bytes);
        Some(Hash::from_bytes(arr))
    } else {
        None
    }
}

async fn clear_acceptances(conn: &mut sqlx::PgConnection, removed: &[Vec<u8>]) {
    let ids: Vec<Vec<u8>> = sqlx::query_scalar(
        "UPDATE transactions SET accepted_by = NULL WHERE accepted_by = ANY($1)
         RETURNING transaction_id",
    )
    .bind(removed)
    .fetch_all(&mut *conn)
    .await
    .expect("clear reorged acceptances");

    // Use a fresh READ COMMITTED snapshot after acquiring transaction locks.
    // A concurrent backfill can insert deltas while the UPDATE waits.
    if !ids.is_empty() {
        sqlx::query("DELETE FROM public.kcc20_deltas WHERE transaction_id = ANY($1)")
            .bind(&ids)
            .execute(&mut *conn)
            .await
            .expect("clear reorged token movements");
    }
}

pub async fn handle_reorg(pool: &PgPool, removed_hashes: &[Hash]) {
    let removed_bytes: Vec<Vec<u8>> = removed_hashes.iter().map(|h| hash_to_bytes(*h)).collect();
    let mut db_txn = pool.begin().await.expect("begin reorg transaction");

    clear_acceptances(db_txn.as_mut(), &removed_bytes).await;

    // Drop the reorged hashes from chain_blocks. dag_blocks is untouched —
    // those are still valid DAG blocks, they just aren't on the virtual chain.
    sqlx::query("DELETE FROM chain_blocks WHERE hash = ANY($1)")
        .bind(&removed_bytes)
        .execute(db_txn.as_mut())
        .await
        .expect("delete reorged chain_blocks");

    db_txn.commit().await.expect("commit reorg transaction");
}

/// Max-blue_score block in `dag_blocks` — resume checkpoint for the DAG fetcher.
pub async fn load_dag_tip(pool: &PgPool) -> Option<Hash> {
    let row: Option<(Vec<u8>,)> =
        sqlx::query_as("SELECT hash FROM dag_blocks WHERE blue_score IS NOT NULL ORDER BY blue_score DESC LIMIT 1")
            .fetch_optional(pool)
            .await
            .expect("load dag tip");
    row.and_then(|(bytes,)| bytes_to_hash(bytes))
}

/// Max-blue_score chain block — resume checkpoint for the VCP fetcher and
/// the `last_committed` reset target after a reorg.
pub async fn load_tip_hash(pool: &PgPool) -> Option<Hash> {
    let row: Option<(Vec<u8>,)> =
        sqlx::query_as("SELECT hash FROM chain_blocks WHERE blue_score IS NOT NULL ORDER BY blue_score DESC LIMIT 1")
            .fetch_optional(pool)
            .await
            .expect("load chain tip");
    row.and_then(|(bytes,)| bytes_to_hash(bytes))
}

fn placeholders(rows: usize, cols: usize) -> String {
    (0..rows)
        .map(|r| {
            let params = (0..cols)
                .map(|c| format!("${}", r * cols + c + 1))
                .collect::<Vec<_>>()
                .join(", ");
            format!("({params})")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub async fn commit_index_batch(pool: &PgPool, batch: &IndexBatch) -> (usize, usize) {
    let mut db_txn = pool.begin().await.expect("begin transaction");

    // 1. chain_blocks (15 cols → max ~4000 rows per chunk)
    for chunk in batch.chain_blocks.chunks(MAX_PARAMS / 15) {
        let sql = format!(
            "INSERT INTO chain_blocks
             (hash, selected_parent, parents, tx_count, accepted_id_merkle_root, bits,
              blue_score, blue_work, daa_score, hash_merkle_root, nonce,
              pruning_point, timestamp, utxo_commitment, version)
             VALUES {} ON CONFLICT (hash) DO NOTHING",
            placeholders(chunk.len(), 15)
        );
        let mut query = sqlx::query(&sql);
        for c in chunk {
            query = query
                .bind(&c.hash)
                .bind(&c.selected_parent)
                .bind(&c.parents)
                .bind(c.tx_count)
                .bind(&c.accepted_id_merkle_root)
                .bind(c.bits)
                .bind(c.blue_score)
                .bind(&c.blue_work)
                .bind(c.daa_score)
                .bind(&c.hash_merkle_root)
                .bind(&c.nonce)
                .bind(&c.pruning_point)
                .bind(c.timestamp)
                .bind(&c.utxo_commitment)
                .bind(c.version);
        }
        query.execute(db_txn.as_mut()).await.expect("insert chain_blocks");
    }

    // 2. transactions. A txid can be reaccepted with different witness data.
    // Carry extensions across replays only for the same full transaction hash.
    const TX_COLS: usize = 16;
    for chunk in batch.transactions.chunks(250) {
        let sql = format!(
            "INSERT INTO transactions
             (transaction_id, subnetwork_id, hash, mass, payload, block_time, version,
              block_hash, accepted_by, is_spam, inputs, outputs,
              storage_mass, lock_time, gas, extra)
             VALUES {} ON CONFLICT (transaction_id) DO UPDATE SET
                 accepted_by = EXCLUDED.accepted_by,
                 block_hash  = EXCLUDED.block_hash,
                 block_time  = EXCLUDED.block_time,
                 hash        = EXCLUDED.hash,
                 mass        = EXCLUDED.mass,
                 inputs      = EXCLUDED.inputs,
                 outputs     = EXCLUDED.outputs,
                 storage_mass = EXCLUDED.storage_mass,
                 lock_time    = EXCLUDED.lock_time,
                 gas          = EXCLUDED.gas,
                 extra        = COALESCE(EXCLUDED.extra, CASE WHEN transactions.hash = EXCLUDED.hash
                                                              THEN transactions.extra END),
                 is_spam     = EXCLUDED.is_spam",
            placeholders(chunk.len(), TX_COLS)
        );
        let mut query = sqlx::query(&sql);
        for t in chunk {
            query = query
                .bind(&t.transaction_id)
                .bind(&t.subnetwork_id)
                .bind(&t.hash)
                .bind(t.mass)
                .bind(&t.payload)
                .bind(t.block_time)
                .bind(t.version)
                .bind(&t.block_hash)
                .bind(&t.accepted_by)
                .bind(t.is_spam)
                .bind(&t.inputs)
                .bind(&t.outputs)
                .bind(t.storage_mass)
                .bind(t.lock_time)
                .bind(t.gas)
                .bind(&t.extra);
        }
        query.execute(db_txn.as_mut()).await.expect("insert transactions");
    }

    kaspa_indexer_lite::tokens::insert(db_txn.as_mut(), &batch.token_movements)
        .await.expect("insert KCC-20 movements");

    kaspa_indexer_lite::tokens::sync_states(db_txn.as_mut(), &batch.token_states, true)
        .await.expect("store KCC-20 state proofs");

    // 3. addresses_transactions (3 cols → max 20000 rows)
    for chunk in batch.address_transactions.chunks(MAX_PARAMS / 3) {
        let sql = format!(
            "INSERT INTO addresses_transactions (address, transaction_id, block_time)
             VALUES {}",
            placeholders(chunk.len(), 3)
        );
        let mut query = sqlx::query(&sql);
        for at in chunk {
            query = query.bind(&at.address).bind(&at.transaction_id).bind(at.block_time);
        }
        query.execute(db_txn.as_mut()).await.expect("insert addresses_transactions");
    }

    db_txn.commit().await.expect("commit transaction");

    (batch.transactions.len(), batch.address_transactions.len())
}

/// Insert DAG block rows into `dag_blocks`. Sole writer to that table — no
/// contention with the VCP consumer.
pub async fn commit_dag_blocks(pool: &PgPool, rows: &[DagBlockRow]) -> usize {
    if rows.is_empty() { return 0; }
    let mut db_txn = pool.begin().await.expect("begin dag txn");
    for chunk in rows.chunks(MAX_PARAMS / 15) {
        let sql = format!(
            "INSERT INTO dag_blocks
             (hash, selected_parent, parents, tx_count,
              accepted_id_merkle_root, bits, blue_score, blue_work,
              daa_score, hash_merkle_root, nonce, pruning_point,
              timestamp, utxo_commitment, version)
             VALUES {} ON CONFLICT (hash) DO NOTHING",
            placeholders(chunk.len(), 15)
        );
        let mut query = sqlx::query(&sql);
        for b in chunk {
            query = query
                .bind(&b.hash)
                .bind(&b.selected_parent)
                .bind(&b.parents)
                .bind(b.tx_count)
                .bind(&b.accepted_id_merkle_root)
                .bind(b.bits)
                .bind(b.blue_score)
                .bind(&b.blue_work)
                .bind(b.daa_score)
                .bind(&b.hash_merkle_root)
                .bind(&b.nonce)
                .bind(&b.pruning_point)
                .bind(b.timestamp)
                .bind(&b.utxo_commitment)
                .bind(b.version);
        }
        query.execute(db_txn.as_mut()).await.expect("insert dag_blocks");
    }
    db_txn.commit().await.expect("commit dag txn");
    rows.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_indexer_lite::{kcc20::Delta, tokens::{insert, Movement}};
    use sqlx::{Connection, PgConnection};

    /// Run only on a prepared scratch database. Every change is rolled back.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL with the indexer schema"]
    async fn reorg_and_reacceptance() {
        let url = std::env::var("TEST_DATABASE_URL").unwrap();
        let mut db = PgConnection::connect(&url).await.unwrap();
        let mut tx = db.begin().await.unwrap();
        let block = vec![0x95u8; 32];
        let id = [0x96u8; 32];
        sqlx::query("INSERT INTO transactions (transaction_id, accepted_by) VALUES ($1, $2)")
            .bind(id.as_slice()).bind(&block).execute(&mut *tx).await.unwrap();
        let rows = [-120, 120].map(|amount| Movement {
            transaction: id,
            token: [5; 32],
            change: Delta {
                owner_scheme: 0,
                owner: [u8::from(amount > 0); 32],
                class: [7; 32],
                amount,
            },
        });
        assert_eq!(insert(&mut tx, &rows).await.unwrap(), 2);
        assert_eq!(insert(&mut tx, &rows).await.unwrap(), 0);
        use kaspa_indexer_lite::{kcc20::{Proof,ProofState}, tokens::sync_states};
        let proof = |n, amount: Option<i64>| {
            let mut script = [n;35];
            script[..2].copy_from_slice(&[0xaa,0x20]);
            script[34]=0x87;
            Proof {script,template:[4;32],state:amount.map_or(ProofState::Minter(123), |amount| ProofState::Token(Delta {
                owner_scheme:4, owner:[8;32], amount, class:[0;32]
            }))}
        };
        let proofs = [proof(1,None),proof(2,Some(0)),proof(3,Some(120)),proof(3,Some(120))];
        assert_eq!(sync_states(&mut tx, &proofs, false).await.unwrap(), 4);
        assert_eq!(sync_states(&mut tx, &proofs, true).await.unwrap(), 4);
        assert_eq!(sync_states(&mut tx, &proofs, true).await.unwrap(), 0);
        let issuer = proofs[0].script.as_slice();
        let saved: (String, Option<i64>) = sqlx::query_as(
            "SELECT kind,remaining FROM public.kcc20_issuers WHERE script=$1")
            .bind(issuer).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(saved, ("minter".to_owned(), Some(123)));
        // Replaying the archive upgrades an existing migration-006 script.
        sqlx::query("DELETE FROM public.kcc20_issuers WHERE script=$1")
            .bind(issuer).execute(&mut *tx).await.unwrap();
        assert_eq!(sync_states(&mut tx, &proofs, false).await.unwrap(), 1);
        assert_eq!(sync_states(&mut tx, &proofs, true).await.unwrap(), 1);
        for state in [ProofState::Seed, ProofState::UnknownIssuer, ProofState::Minter(122)] {
            let different = [Proof { state, ..proof(1,None) }];
            assert!(sync_states(&mut tx, &different, false).await.is_err());
            assert!(sync_states(&mut tx, &different, true).await.is_err());
        }
        assert!(sync_states(&mut tx, &[proof(2,None)], true).await.is_err());
        assert!(sync_states(&mut tx, &[proof(3,Some(119))], false).await.is_err());
        clear_acceptances(&mut tx, &[block]).await;
        assert_eq!(sync_states(&mut tx, &proofs, false).await.unwrap(), 0);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM kcc20_deltas WHERE transaction_id=$1")
            .bind(id.as_slice()).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(count, 0);
        let updated = sqlx::query("UPDATE transactions SET accepted_by=$1
                                   WHERE transaction_id=$2 AND accepted_by IS NULL")
            .bind([0x97u8;32].as_slice()).bind(id.as_slice()).execute(&mut *tx).await.unwrap();
        assert_eq!(updated.rows_affected(), 1);
        assert_eq!(insert(&mut tx, &rows).await.unwrap(), 2);
        let totals: (i64,i64) = sqlx::query_as("SELECT count(*),sum(amount)::bigint
            FROM kcc20_transfers WHERE transaction_id=$1 AND extension_commitment=$2")
            .bind(id.as_slice()).bind([7u8;32].as_slice()).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(totals, (2, 0));
        tx.rollback().await.unwrap();
    }
}
