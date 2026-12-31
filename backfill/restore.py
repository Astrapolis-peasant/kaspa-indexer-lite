"""Validate KIP-20 records, then fill only previously missing bindings."""
import argparse
import json
import os
import re
from pathlib import Path

import psycopg
from psycopg.types.composite import CompositeInfo, register_composite


def digest(value):
    if not isinstance(value, str) or not re.fullmatch(r'[a-fA-F0-9]{64}', value):
        raise ValueError('expected 32-byte hex identifier')
    return bytes.fromhex(value)


def number(value, upper=2**63 - 1):
    if type(value) is not int or not 0 <= value <= upper:
        raise ValueError(f'invalid unsigned integer {value!r}')
    return value


def load_types(conn):
    # Migration 005 appends more input attributes after the covenant ID.
    # Register the entire current layout so _replace() preserves them.
    for name, offset, fields in [('transactions_inputs', 6, ['covenant_id']),
                                 ('transactions_outputs', 4, ['covenant_id', 'authorizing_input'])]:
        info = CompositeInfo.fetch(conn, 'public.' + name)
        if not info or list(info.field_names)[offset:offset + len(fields)] != fields:
            raise ValueError('apply migration 002 before loading covenants')
        register_composite(info, conn)


def merge(row, record, parents):
    txid, acceptance, daa, version, ins, outs, spam = row
    if acceptance != digest(record['accepted_by']) or daa != number(record['accepting_daa']):
        raise ValueError('accepting block or DAA mismatch')
    inputs, outputs = list(ins or []), list(outs or [])
    if not (record['bound_inputs'] or record['bound_outputs']):
        raise ValueError('empty binding record')
    for col, items in [('bound_inputs', inputs), ('bound_outputs', outputs)]:
        seen = set()
        for b in record[col]:
            idx = number(b['index'], 32767)
            cid = digest(b['covenant_id'])
            if idx in seen or idx >= len(items) or items[idx].index != idx:
                raise ValueError(f'invalid or repeated {col} position {idx}')
            seen.add(idx)
            item = items[idx]
            if item.covenant_id not in (None, cid):
                raise ValueError(f'conflicting {col} covenant ID at {idx}')
            if col == 'bound_inputs':
                prev = digest(b['previous_outpoint_hash'])
                pos = number(b['previous_outpoint_index'], 32767)
                if (item.previous_outpoint_hash, item.previous_outpoint_index) != (prev, pos):
                    raise ValueError(f'previous outpoint mismatch at input {idx}')
                if parents.get((prev, pos)) not in (None, cid):
                    raise ValueError(f'conflicting parent ID at input {idx}')
                items[idx] = item._replace(covenant_id=cid)
            else:
                auth = number(b['authorizing_input'], 65535)
                if not version or auth >= len(inputs) or inputs[auth].index != auth:
                    raise ValueError(f'invalid version or authorizing input at output {idx}')
                if item.amount != number(b['amount_sompi']) or item.authorizing_input not in (None, auth):
                    raise ValueError(f'amount or authorization conflict at output {idx}')
                items[idx] = item._replace(covenant_id=cid, authorizing_input=auth)
        if any(x.covenant_id is not None and x.index not in seen for x in items):
            raise ValueError(f'existing binding absent from supplied {col}')
    for item in inputs:
        outpoint = item.previous_outpoint_hash, item.previous_outpoint_index
        if outpoint in parents and parents[outpoint] != item.covenant_id:
            raise ValueError(f'missing or conflicting ID for known parent at input {item.index}')
    if spam or inputs != (ins or []) or outputs != (outs or []):
        return (inputs or None, outputs or None, txid, acceptance)
    return None


def apply_batch(conn, records, apply=False):
    by_id = {}
    parents = {}
    for r in records:
        key = digest(r['transaction_id'])
        if key in by_id and by_id[key] != r:
            raise ValueError(f'inconsistent repeated transaction {key.hex()}')
        by_id[key] = r
        for o in r['bound_outputs']:
            parents[key, number(o['index'])] = digest(o['covenant_id'])
    if not by_id:
        return 0
    # A reorg cannot change acceptance underneath a validated update.
    with conn.transaction(), conn.cursor(binary=True) as cur:
        if not apply:
            cur.execute('SET TRANSACTION READ ONLY')
        cur.execute("SET LOCAL lock_timeout = '3s'")
        cur.execute("SET LOCAL statement_timeout = '30s'")
        cur.execute("""
            SELECT t.transaction_id, t.accepted_by, c.daa_score, t.version,
                   t.inputs, t.outputs, t.is_spam
              FROM public.transactions t
              JOIN public.chain_blocks c ON c.hash = t.accepted_by
             WHERE t.transaction_id = ANY(%s::bytea[])
             ORDER BY t.transaction_id
        """ + (' FOR UPDATE OF t' if apply else ''), (list(by_id),))
        rows = cur.fetchall()
        missing = by_id.keys() - {row[0] for row in rows}
        if missing:
            raise ValueError(f'{len(missing)} missing or unaccepted transactions, first {min(missing).hex()}')
        # Check even the inputs the archive labelled as ordinary against
        # known bound parents, or an omitted spend can become a false UTXO.
        prev_ids = {i.previous_outpoint_hash for row in rows for i in row[4] or []
                    if i.previous_outpoint_hash is not None}
        if prev_ids:
            cur.execute("""
                SELECT t.transaction_id, o.index, o.covenant_id
                  FROM public.transactions t CROSS JOIN LATERAL unnest(t.outputs) o
                 WHERE t.transaction_id = ANY(%s::bytea[]) AND t.accepted_by IS NOT NULL
                   AND o.covenant_id IS NOT NULL
            """, (list(prev_ids),))
            for tid, pos, cid in cur:
                if parents.setdefault((tid, pos), cid) != cid:
                    raise ValueError(f'conflict with stored parent {tid.hex()}:{pos}')
        changes = []
        for row in rows:
            try:
                update = merge(row, by_id[row[0]], parents)
            except (ValueError, KeyError, TypeError) as exc:
                raise ValueError(f'{row[0].hex()}: {exc}') from exc
            if update:
                changes.append(update)
        if apply and changes:
            cur.executemany("""
                UPDATE public.transactions
                   SET inputs = %s::public.transactions_inputs[],
                       outputs = %s::public.transactions_outputs[], is_spam = false
                 WHERE transaction_id = %s AND accepted_by = %s
            """, changes)
            if cur.rowcount != len(changes):
                raise RuntimeError('unexpected number of updates, rolling back')
        return len(changes)


def pages(path, allow_partial=False):
    if path.is_file():
        sample = json.loads(path.read_text())
        if sample['network'] != 'mainnet':
            raise ValueError('expected mainnet sample')
        yield path, sample['transactions']
        return
    manifest = json.loads((path / 'source.json').read_text())
    req, cursor = manifest['request'], manifest['start']
    if req['network'] != 'mainnet' or req['source'] not in ('node', 'archive'):
        raise ValueError('invalid replay manifest')
    files = sorted(path.glob('page-*.json'))
    if not files:
        raise ValueError('no collected pages')
    last = json.loads(files[-1].read_text())['next']
    complete = last.get('done') if req['source'] == 'node' else last['after_daa'] == req['end_daa'] + 1
    if not complete and not allow_partial:
        raise ValueError('incomplete collection, resume collect.py first')
    for n, f in enumerate(files):
        page = json.loads(f.read_text())
        if f.name != f'page-{n:08d}.json' or page['start'] != cursor:
            raise ValueError(f'broken cursor sequence at {f}')
        cursor = page['next']
        for tx in page['transactions']:
            daa = number(tx['accepting_daa'])
            if req['source'] == 'node':
                valid = page['start']['daa'] < daa <= cursor['daa']
            else:
                valid = page['start']['after_daa'] <= daa <= cursor['after_daa']
            if not valid or daa > req['end_daa']:
                raise ValueError(f'invalid transaction DAA at {f}')
        yield f, page['transactions']


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path, help='collection directory or verified sample JSON')
    parser.add_argument('--apply', action='store_true', help='commit checked batches (default is read-only)')
    parser.add_argument('--allow-partial', action='store_true', help='load an incomplete prefix of the collected pages')
    parser.add_argument('--batch-size', type=int, default=250)
    args = parser.parse_args()
    if not 1 <= args.batch_size <= 1000:
        parser.error('invalid batch size')
    checked = changed = 0
    with psycopg.connect(os.environ['DATABASE_URL'], autocommit=True,
                         application_name='kascan-covenant-restore') as conn:
        load_types(conn)
        for path, records in pages(args.path, args.allow_partial):
            for i in range(0, len(records), args.batch_size):
                batch = records[i:i+args.batch_size]
                try:
                    changed += apply_batch(conn, batch, args.apply)
                except Exception as exc:
                    raise RuntimeError(f'{path} at offset {i}, batch not committed: {exc}') from exc
                checked += len(batch)
            if records:
                print(f'{path.name} checked={checked} changes={changed} apply={args.apply}', flush=True)
    print(f'finished checked={checked} changes={changed} apply={args.apply}')


if __name__ == '__main__':
    main()
