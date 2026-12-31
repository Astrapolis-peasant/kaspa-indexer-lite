//! Storage shared by the live writer and offline backfill.
use crate::kcc20::{Delta, ProofState};
use sqlx::{PgConnection, Postgres, QueryBuilder};

#[derive(Debug)]
pub struct Movement {
    pub transaction: [u8; 32],
    pub token: [u8; 32],
    pub change: Delta,
}

/// Inserts missing owners. The archive importer compares existing rows first.
pub async fn insert(conn: &mut PgConnection, rows: &[Movement]) -> Result<u64, sqlx::Error> {
    let mut inserted = 0;
    for chunk in rows.chunks(1000) {
        let mut q = QueryBuilder::<Postgres>::new(
            "INSERT INTO public.kcc20_deltas
             (transaction_id,token_id,owner,owner_scheme,amount,extension) ",
        );
        q.push_values(chunk, |mut b, row| {
            let d = &row.change;
            b.push_bind(row.transaction.as_slice())
                .push_bind(row.token.as_slice())
                .push_bind(d.owner.as_slice())
                .push_bind(d.owner_scheme)
                .push_bind(d.amount)
                .push_bind((d.class != [0; 32]).then_some(d.class.as_slice()));
        });
        q.push(" ON CONFLICT DO NOTHING");
        inserted += q.build().execute(&mut *conn).await?.rows_affected();
    }
    Ok(inserted)
}

/// State proofs survive reorgs because a script commits to one immutable
/// program and state. The selected outpoints referencing it can change.
/// A dry run reports how many rows are absent. On collision, verify every
/// field so even a damaged cache cannot silently publish incorrect balances.
pub async fn sync_states(
    conn: &mut PgConnection,
    rows: &[crate::kcc20::Proof],
    apply: bool,
) -> Result<u64, sqlx::Error> {
    use std::collections::BTreeMap;
    let mut unique = BTreeMap::new();
    for row in rows {
        if unique
            .insert(row.script.as_slice(), row)
            .is_some_and(|prior| prior != row)
        {
            return Err(sqlx::Error::Protocol("conflicting KCC-20 proofs".into()));
        }
    }
    let ordered: Vec<_> = unique.into_values().collect();
    let mut changed = 0;
    for chunk in ordered.chunks(1000) {
        if apply {
            let mut q = QueryBuilder::<Postgres>::new(
                "INSERT INTO public.kcc20_states (script,template,owner_scheme,owner,amount,extension) ",
            );
            q.push_values(chunk, |mut b, row| {
                let d = row.state.token();
                b.push_bind(row.script.as_slice())
                    .push_bind(row.template.as_slice())
                    .push_bind(d.map(|s| s.owner_scheme))
                    .push_bind(d.map(|s| s.owner.as_slice()))
                    .push_bind(d.map(|s| s.amount))
                    .push_bind(d.filter(|s| s.class != [0; 32]).map(|s| s.class.as_slice()));
            });
            q.push(" ON CONFLICT (script) DO NOTHING");
            let n = q.build().execute(&mut *conn).await?.rows_affected();
            changed += n;
            if n == chunk.len() as u64 {
                continue;
            }
        }
        let scripts: Vec<_> = chunk.iter().map(|p| p.script.as_slice()).collect();
        type Record = (
            Vec<u8>,
            Vec<u8>,
            Option<i16>,
            Option<Vec<u8>>,
            Option<i64>,
            Option<Vec<u8>>,
        );
        let stored = sqlx::query_as::<_, Record>(
            "SELECT script,template,owner_scheme,owner,amount,extension
             FROM public.kcc20_states WHERE script=ANY($1)",
        )
        .bind(&scripts)
        .fetch_all(&mut *conn)
        .await?;
        if apply && stored.len() != chunk.len() {
            return Err(sqlx::Error::Protocol(
                "KCC-20 proof disappeared during import".into(),
            ));
        }
        if !apply {
            changed += (chunk.len() - stored.len()) as u64;
        }
        for (script, template, scheme, owner, amount, class) in stored {
            let pos = scripts
                .binary_search(&script.as_slice())
                .map_err(|_| sqlx::Error::Protocol("unexpected KCC-20 script".into()))?;
            let row = chunk[pos];
            let state = row.state.token();
            if template != row.template
                || scheme != state.map(|d| d.owner_scheme)
                || owner.as_deref() != state.map(|d| d.owner.as_slice())
                || amount != state.map(|d| d.amount)
                || class.as_deref()
                    != state
                        .filter(|d| d.class != [0; 32])
                        .map(|d| d.class.as_slice())
            {
                return Err(sqlx::Error::Protocol(format!(
                    "conflicting cached state {}",
                    hex::encode(script)
                )));
            }
        }
    }
    // A migration-006 cache can have all base rows and no issuer metadata.
    // Process these separately even when the first insert was a no-op.
    let issuers: Vec<_> = ordered
        .iter()
        .filter_map(|p| {
            let (kind, remaining) = match &p.state {
                ProofState::Token(_) => return None,
                ProofState::Seed => ("seed", None),
                ProofState::UnknownIssuer => ("unknown", None),
                ProofState::Minter(n) => ("minter", Some(*n)),
            };
            Some((p.script.as_slice(), kind, remaining))
        })
        .collect();
    for chunk in issuers.chunks(1000) {
        if apply {
            let mut q = QueryBuilder::<Postgres>::new(
                "INSERT INTO public.kcc20_issuers (script,kind,remaining) ",
            );
            q.push_values(chunk, |mut b, &(script, kind, remaining)| {
                b.push_bind(script).push_bind(kind).push_bind(remaining);
            });
            q.push(" ON CONFLICT (script) DO NOTHING");
            let n = q.build().execute(&mut *conn).await?.rows_affected();
            changed += n;
            if n == chunk.len() as u64 {
                continue;
            }
        }
        let scripts: Vec<_> = chunk.iter().map(|row| row.0).collect();
        let stored = sqlx::query_as::<_, (Vec<u8>, String, Option<i64>)>(
            "SELECT script,kind,remaining FROM public.kcc20_issuers WHERE script=ANY($1)",
        )
        .bind(&scripts)
        .fetch_all(&mut *conn)
        .await?;
        if apply && stored.len() != chunk.len() {
            return Err(sqlx::Error::Protocol(
                "KCC-20 issuer disappeared during import".into(),
            ));
        }
        if !apply {
            changed += (chunk.len() - stored.len()) as u64;
        }
        for (script, kind, remaining) in stored {
            let pos = scripts
                .binary_search(&script.as_slice())
                .map_err(|_| sqlx::Error::Protocol("unexpected KCC-20 issuer".into()))?;
            if kind != chunk[pos].1 || remaining != chunk[pos].2 {
                return Err(sqlx::Error::Protocol(format!(
                    "conflicting cached issuer {}",
                    hex::encode(script)
                )));
            }
        }
    }
    Ok(changed)
}
