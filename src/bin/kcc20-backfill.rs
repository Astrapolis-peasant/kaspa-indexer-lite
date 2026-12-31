//! Verify a fixed accepted snapshot against PostgreSQL. Feed data supplies
//! candidate preimages only. Every token state must match a local script.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fs;
use std::path::PathBuf;

use clap::Parser;
use kaspa_indexer_lite::kcc20::{self, Delta};
use kaspa_indexer_lite::models::{TransactionInput, TransactionOutput};
use kaspa_indexer_lite::tokens::{self, Movement};
use sqlx::{Connection, PgConnection};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Id = [u8; 32];
type Key = (Id, Id);
type Accepted = (
    Vec<u8>,
    Vec<u8>,
    Vec<TransactionInput>,
    Vec<TransactionOutput>,
);
type Stored = (Vec<u8>, Vec<u8>, i16, Vec<u8>, i64, Option<Vec<u8>>);

#[derive(Parser)]
struct Args {
    /// Archive directory. See backfill/KCC20.md for required TSV files.
    archive: PathBuf,
    /// Write changes atomically. Defaults to a read-only check.
    #[arg(long)]
    apply: bool,
    /// Verify and cache scripts only. No transaction or transfer updates.
    #[arg(long)]
    states_only: bool,
}

fn id(s: &str) -> Result<Id> {
    let mut out = [0; 32];
    hex::decode_to_slice(s, &mut out)?;
    Ok(out)
}

struct Archive {
    states: HashMap<Vec<u8>, (Id, Delta)>,
    issuers: HashMap<Key, Vec<u8>>,
    transactions: BTreeMap<Id, (Id, BTreeSet<Id>)>,
}

fn columns<const N: usize>(s: &str) -> Result<[&str; N]> {
    s.split('\t')
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "invalid TSV row".into())
}

type States = HashMap<Vec<u8>, (Id, Delta)>;

fn load_states(dir: &std::path::Path) -> Result<(States, BTreeSet<Id>)> {
    let mut templates = HashMap::new();
    for line in fs::read_to_string(dir.join("templates.tsv"))?.lines() {
        let [name, bytes] = columns(line)?;
        let redeem = hex::decode(bytes)?;
        let key = id(name)?;
        if redeem.len() < 146 || redeem[2..34] != key || templates.insert(key, redeem).is_some() {
            return Err("invalid template".into());
        }
    }
    let mut states = HashMap::new();
    for line in fs::read_to_string(dir.join("states.tsv"))?.lines() {
        let [script, name, fields] = columns(line)?;
        let key = id(name)?;
        let redeem = templates.get_mut(&key).ok_or("unknown template")?;
        hex::decode_to_slice(fields, &mut redeem[34..146])?;
        let spk = hex::decode(script)?;
        let state = kcc20::state_delta(redeem, &spk)?;
        if states.insert(spk, (key, state)).is_some() {
            return Err("duplicate state".into());
        }
    }
    Ok((states, templates.into_keys().collect()))
}

fn proofs(dir: &std::path::Path) -> Result<Vec<kcc20::Proof>> {
    let mut proofs = Vec::new();
    for (script, (template, state)) in load_states(dir)?.0 {
        proofs.push(kcc20::Proof {
            script: script.as_slice().try_into()?,
            template,
            state: kcc20::ProofState::Token(state),
        });
    }
    let issuers = dir.join("issuers.tsv");
    if issuers.try_exists()? {
        for line in fs::read_to_string(issuers)?.lines() {
            let [script, redeem] = columns(line)?;
            proofs.push(kcc20::issuer_proof(
                &hex::decode(redeem)?,
                &hex::decode(script)?,
            )?);
        }
    }
    if proofs.is_empty() {
        return Err("empty state archive".into());
    }
    Ok(proofs)
}

impl Archive {
    fn load(dir: &std::path::Path) -> Result<Self> {
        let (states, templates) = load_states(dir)?;
        let mut issuers = HashMap::new();
        for line in fs::read_to_string(dir.join("issuance.tsv"))?.lines() {
            let [tx, cid, tag, data] = columns(line)?;
            let redeem = hex::decode(data)?;
            // A single-input issuer cannot be a transfer of a pinned token
            // template. Check its program length and actual P2SH below.
            if !matches!(
                (tag, redeem.len()),
                ("d6ab264c" | "350b1149" | "71c1f960", 8499) | ("e3505180", 1473)
            ) || !redeem.starts_with(&[0x6b, 0x20])
                || !templates.contains(&id(&data[4..68])?)
                || issuers.insert((id(tx)?, id(cid)?), redeem).is_some()
            {
                return Err("invalid issuer proof".into());
            }
        }
        let mut transactions = BTreeMap::new();
        for line in fs::read_to_string(dir.join("manifest.tsv"))?.lines() {
            let [tx, accepted, cid] = columns(line)?;
            let block = id(accepted)?;
            let group = transactions
                .entry(id(tx)?)
                .or_insert((block, BTreeSet::new()));
            if group.0 != block || !group.1.insert(id(cid)?) {
                return Err("conflicting manifest".into());
            }
        }
        if transactions.is_empty() {
            return Err("empty manifest".into());
        }
        Ok(Self {
            states,
            issuers,
            transactions,
        })
    }

    fn verify(
        &self,
        key: Key,
        inputs: &[TransactionInput],
        outputs: &[TransactionOutput],
    ) -> Result<Option<Vec<Delta>>> {
        let (_, token) = key;
        let ins: Vec<_> = inputs
            .iter()
            .filter(|i| i.covenant_id.as_deref() == Some(&token))
            .collect();
        let outs: Vec<_> = outputs
            .iter()
            .filter(|o| o.covenant_id.as_deref() == Some(&token))
            .collect();
        if ins.is_empty() || outs.is_empty() {
            return Err("missing family on one side".into());
        }
        if let Some(redeem) = self.issuers.get(&key) {
            let hash = blake2b_simd::Params::new().hash_length(32).hash(redeem);
            let spk = [&[0xaa, 0x20][..], hash.as_bytes(), &[0x87]].concat();
            if ins.len() != 1
                || ins[0].previous_outpoint_script.as_deref() != Some(&spk)
                || self.states.contains_key(&spk)
            {
                return Err("issuer proof does not match the only spent script".into());
            }
            return Ok(None);
        }
        let leader = outs[0]
            .authorizing_input
            .ok_or("missing authorizing input")?;
        if !ins.iter().any(|i| i32::from(i.index) == leader)
            || outs.iter().any(|o| o.authorizing_input != Some(leader))
        {
            return Err("invalid token authorization".into());
        }
        let spent = ins
            .iter()
            .map(|i| (-1, i.previous_outpoint_script.as_deref()));
        let created = outs.iter().map(|o| (1, o.script_public_key.as_deref()));
        let mut totals = [0i64; 2];
        let mut net = BTreeMap::<(i16, Id), i64>::new();
        let mut family = None;
        for (sign, script) in spent.chain(created) {
            let (program, state) = self
                .states
                .get(script.ok_or("absent local script")?)
                .ok_or("unresolved token state")?;
            let pair = (*program, state.class);
            if *family.get_or_insert(pair) != pair {
                return Err("mixed template or class".into());
            }
            let total = &mut totals[usize::from(sign > 0)];
            *total = total.checked_add(state.amount).ok_or("supply overflow")?;
            *net.entry((state.owner_scheme, state.owner)).or_default() += sign * state.amount;
        }
        if totals[0] != totals[1] {
            return Err("supply changed".into());
        }
        let (_, class) = family.ok_or("empty token group")?;
        Ok(Some(
            net.into_iter()
                .filter(|(_, n)| *n != 0)
                .map(|((owner_scheme, owner), amount)| Delta {
                    owner_scheme,
                    owner,
                    amount,
                    class,
                })
                .collect(),
        ))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let mut db = PgConnection::connect(&std::env::var("DATABASE_URL")?).await?;
    let mut dbtx = db.begin().await?;
    if !args.apply {
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *dbtx)
            .await?;
    }
    sqlx::query("SET LOCAL lock_timeout='5s'")
        .execute(&mut *dbtx)
        .await?;
    if args.states_only {
        let rows = proofs(&args.archive)?;
        let changed = tokens::sync_states(&mut dbtx, &rows, args.apply).await?;
        dbtx.commit().await?;
        println!(
            "verified={} issuers={} new_rows={} apply={}",
            rows.len(),
            rows.iter().filter(|r| r.state.token().is_none()).count(),
            changed,
            args.apply
        );
        return Ok(());
    }
    let archive = Archive::load(&args.archive)?;
    let mut query = "SELECT transaction_id, accepted_by, inputs, outputs FROM public.transactions
        WHERE transaction_id=ANY($1) AND accepted_by IS NOT NULL ORDER BY transaction_id"
        .to_owned();
    if args.apply {
        query.push_str(" FOR UPDATE");
    }
    let mut counts = [0usize; 5];
    let ids: Vec<_> = archive.transactions.keys().map(|k| k.to_vec()).collect();
    for chunk in ids.chunks(500) {
        let rows = sqlx::query_as::<_, Accepted>(&query)
            .bind(chunk)
            .fetch_all(&mut *dbtx)
            .await?;
        if rows.len() != chunk.len() {
            return Err("missing or no longer accepted transaction".into());
        }
        let mut expected = BTreeMap::new();
        for (tx, block, ins, outs) in rows {
            let tx: Id = tx.as_slice().try_into()?;
            let (accepted, tokens) = &archive.transactions[&tx];
            if block != *accepted {
                return Err(format!("acceptance changed for {}", hex::encode(tx)).into());
            }
            for &token in tokens {
                let result = archive
                    .verify((tx, token), &ins, &outs)
                    .map_err(|e| format!("{} {}: {e}", hex::encode(tx), hex::encode(token)))?;
                match result {
                    None => counts[0] += 1,
                    Some(deltas) => {
                        if deltas.is_empty() {
                            counts[1] += 1;
                        } else {
                            counts[2] += 1;
                        }
                        counts[3] += deltas.len();
                        for d in deltas {
                            expected.insert(
                                (tx, token, d.owner_scheme, d.owner),
                                Movement {
                                    transaction: tx,
                                    token,
                                    change: d,
                                },
                            );
                        }
                    }
                }
            }
        }
        let existing = sqlx::query_as::<_, Stored>(
            "SELECT transaction_id,token_id,owner_scheme,owner,amount,extension
            FROM public.kcc20_deltas WHERE transaction_id=ANY($1)",
        )
        .bind(chunk)
        .fetch_all(&mut *dbtx)
        .await?;
        for (tx, token, scheme, owner, amount, class) in existing {
            let tx: Id = tx.as_slice().try_into()?;
            let token: Id = token.as_slice().try_into()?;
            if !archive.transactions[&tx].1.contains(&token) {
                continue;
            }
            let row = expected
                .remove(&(tx, token, scheme, owner.as_slice().try_into()?))
                .ok_or("unexpected existing owner")?;
            if row.change.amount != amount
                || class.as_deref().unwrap_or(&[0; 32]) != row.change.class
            {
                return Err("existing owner delta disagrees with archive".into());
            }
        }
        counts[4] += expected.len();
        if args.apply && !expected.is_empty() {
            let rows: Vec<_> = expected.into_values().collect();
            if tokens::insert(&mut dbtx, &rows).await? != rows.len() as u64 {
                return Err("concurrent writer inserted a conflicting row".into());
            }
        }
    }
    dbtx.commit().await?;
    println!(
        "transactions={} issuers={} unchanged={} movements={} deltas={} new_rows={} apply={}",
        ids.len(),
        counts[0],
        counts[1],
        counts[2],
        counts[3],
        counts[4],
        args.apply
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balance_changes_preserve_multiple_recipients_and_reject_ambiguous_data() {
        let token = [8; 32];
        let mut archive = Archive {
            states: HashMap::new(),
            issuers: HashMap::new(),
            transactions: BTreeMap::new(),
        };
        for (n, owner, amount) in [(1, 1, 100), (2, 1, 35), (3, 2, 40), (4, 3, 25)] {
            archive.states.insert(
                vec![n],
                (
                    [4; 32],
                    Delta {
                        owner_scheme: 0,
                        owner: [owner; 32],
                        class: [0; 32],
                        amount,
                    },
                ),
            );
        }
        let inputs = [TransactionInput {
            index: 1,
            previous_outpoint_hash: None,
            previous_outpoint_index: None,
            sig_op_count: None,
            previous_outpoint_script: Some(vec![1]),
            previous_outpoint_amount: None,
            covenant_id: Some(token.to_vec()),
            compute_budget: None,
            sequence: None,
            signature_script: None,
        }];
        let mut outputs = [2, 3, 4].map(|i| TransactionOutput {
            index: i.into(),
            amount: None,
            script_public_key: Some(vec![i]),
            script_public_key_address: None,
            covenant_id: Some(token.to_vec()),
            authorizing_input: Some(1),
        });
        let key = ([5; 32], token);
        let rows = archive.verify(key, &inputs, &outputs).unwrap().unwrap();
        assert_eq!(
            rows.iter().map(|d| d.amount).collect::<Vec<_>>(),
            [-65, 40, 25]
        );
        outputs[1].authorizing_input = Some(0);
        assert!(archive.verify(key, &inputs, &outputs).is_err());
        outputs[1].authorizing_input = Some(1);
        assert!(archive.verify(key, &inputs, &outputs[..2]).is_err());
        archive.states.get_mut(&vec![4]).unwrap().1.class = [9; 32];
        assert!(archive.verify(key, &inputs, &outputs).is_err());
        archive.states.remove(&vec![4]);
        assert!(archive.verify(key, &inputs, &outputs).is_err());
    }
}
