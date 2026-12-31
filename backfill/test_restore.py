import copy
import json
import os
import tempfile
import unittest
from collections import namedtuple
from pathlib import Path

import psycopg
from restore import apply_batch, load_types, merge, pages

Input = namedtuple('Input', 'index previous_outpoint_hash previous_outpoint_index covenant_id')
Output = namedtuple('Output', 'index amount covenant_id authorizing_input')
TX, BLOCK, PREV, ID = [bytes([n]) * 32 for n in range(1, 5)]


def record():
    return dict(transaction_id=TX.hex(), accepted_by=BLOCK.hex(), accepting_daa=10,
                bound_inputs=[dict(index=0, previous_outpoint_hash=PREV.hex(),
                                   previous_outpoint_index=1, covenant_id=ID.hex())],
                bound_outputs=[dict(index=1, amount_sompi=50, authorizing_input=0,
                                    covenant_id=ID.hex())])


def legacy():
    return (TX, BLOCK, 10, 1, [Input(0, PREV, 1, None)],
            [Output(0, 1, None, None), Output(1, 50, None, None)], True)


class MergeTest(unittest.TestCase):
    def test_preserves_change_zero_and_replay(self):
        old = legacy()
        ins, outs, tid, block = merge(old, record(), {})
        self.assertEqual((tid, block), (TX, BLOCK))
        self.assertEqual(outs[0], old[5][0])
        self.assertEqual(outs[1], Output(1, 50, ID, 0))
        self.assertEqual(ins[0], Input(0, PREV, 1, ID))
        self.assertIsNone(merge((*old[:4], ins, outs, False), record(), {}))

    def test_omitted_parent_or_inconsistent_binding(self):
        for parent, inputs in [(TX, record()['bound_inputs']), (ID, [])]:
            with self.assertRaisesRegex(ValueError, 'parent'):
                merge(legacy(), dict(record(), bound_inputs=inputs), {(PREV, 1): parent})

    def test_conflicts(self):
        for key, value in [('amount_sompi', 0), ('authorizing_input', 1), ('index', -1),
                           ('covenant_id', 'ab'), ('authorizing_input', False)]:
            r = record()
            r['bound_outputs'][0][key] = value
            with self.assertRaises(ValueError):
                merge(legacy(), r, {})
        for r in [dict(record(), accepted_by=TX.hex()), dict(record(), accepting_daa=9),
                  dict(record(), bound_outputs=record()['bound_outputs'] * 2)]:
            with self.assertRaises(ValueError):
                merge(legacy(), r, {})

    def test_incomplete_collections_and_cursor_gaps(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            start = dict(daa=5, hash=PREV.hex())
            req = dict(network='mainnet', source='node', end_daa=15)
            (root / 'source.json').write_text(json.dumps(dict(request=req, start=start)))
            p = dict(start=start, next=dict(daa=11, hash=BLOCK.hex()), transactions=[record()])
            (root / 'page-00000000.json').write_text(json.dumps(p))
            with self.assertRaisesRegex(ValueError, 'incomplete'):
                list(pages(root))
            self.assertEqual(list(pages(root, True))[0][1], [record()])
            p['next'].update(daa=15, done=True)
            (root / 'page-00000002.json').write_text(json.dumps(p))
            with self.assertRaisesRegex(ValueError, 'sequence'):
                list(pages(root))


@unittest.skipUnless(os.getenv('TEST_DATABASE_URL'), 'set TEST_DATABASE_URL for disposable PostgreSQL')
class PostgresTest(unittest.TestCase):
    def test_migration_rejects_incompatible_layouts(self):
        path = Path(__file__).resolve().parents[1] / 'migrations' / '005_transaction_fields.sql'
        # Run the migration body under the test's rollback-only transaction.
        sql = path.read_text().split('BEGIN;', 1)[1].rsplit('COMMIT;', 1)[0]
        with psycopg.connect(os.environ['TEST_DATABASE_URL'], autocommit=True) as conn:
            for ddl, error in [
                ('ALTER TYPE public.transactions_inputs RENAME ATTRIBUTE sequence TO seq',
                 'Incompatible transactions_inputs layout'),
                ('ALTER TABLE public.transactions ALTER COLUMN gas SET DEFAULT 0',
                 'Expected nullable transactions.gas'),
            ]:
                with self.subTest(ddl=ddl), conn.transaction(force_rollback=True):
                    conn.execute(ddl)
                    with self.assertRaisesRegex(psycopg.errors.RaiseException, error), conn.transaction():
                        conn.execute(sql)

    def test_roundtrip(self):
        with psycopg.connect(os.environ['TEST_DATABASE_URL'], autocommit=True) as conn:
            load_types(conn)
            with conn.transaction(force_rollback=True):
                conn.execute('INSERT INTO public.chain_blocks(hash,daa_score) VALUES (%s,10)', (BLOCK,))
                conn.execute("""
                    INSERT INTO public.transactions
                      (transaction_id,version,accepted_by,is_spam,inputs,outputs,
                       storage_mass,lock_time,gas,extra)
                    VALUES (%s,1,%s,true,
                            ARRAY[ROW(0,%s,1,0,'\\x0123',51,NULL,65535,18446744073709551615,
                                      '\\x00ff00')::public.transactions_inputs],
                            ARRAY[ROW(0,1,NULL,'change',NULL,NULL)::public.transactions_outputs,
                                  ROW(1,50,'\\x12','bound',NULL,NULL)::public.transactions_outputs],
                            42,0,18446744073709551615,'{"future":{"enabled":true}}')
                """, (TX, BLOCK, PREV))
                bad = copy.deepcopy(record())
                bad['bound_outputs'][0]['amount_sompi'] = 51
                with self.assertRaises(ValueError):
                    apply_batch(conn, [bad], True)
                self.assertEqual(apply_batch(conn, [record()], True), 1)
                self.assertEqual(apply_batch(conn, [record()], True), 0)
                row = conn.execute("""
                    SELECT is_spam,(inputs[1]).covenant_id,(inputs[1]).previous_outpoint_script,
                           (outputs[1]).script_public_key_address,(outputs[2]).authorizing_input,
                           (inputs[1]).compute_budget,(inputs[1]).sequence,(inputs[1]).signature_script,
                           storage_mass,lock_time,gas,extra
                      FROM public.covenant_history(%s) WHERE transaction_id=%s
                """, (ID, TX)).fetchone()
                self.assertEqual(row, (False, ID, bytes.fromhex('0123'), 'change', 0,
                                       65535, 2**64 - 1, bytes.fromhex('00ff00'),
                                       42, 0, 2**64 - 1, {'future': {'enabled': True}}))
                bad = record()
                bad['bound_inputs'][0]['covenant_id'] = TX.hex()
                with self.assertRaisesRegex(ValueError, 'conflict'):
                    apply_batch(conn, [bad], True)
