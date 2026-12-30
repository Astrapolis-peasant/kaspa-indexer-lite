import io
import json
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit

import archive


TX, BLOCK, CID, OTHER, PARENT = [value * 64 for value in "abcde"]


def event(cid=CID, daa=20, txid=TX):
    return dict(txid=txid, accepting_daa=daa, accepting_block=BLOCK, covenant_id=cid)


def page(*events, seq=1):
    return dict(network="mainnet", tip_daa=100, events=list(events),
                next_after_daa=events[-1]["accepting_daa"] if events else 0, next_after_seq=seq)


def tx(txid=TX):
    return dict(transaction_id=txid, accepting_block_hash=BLOCK, version=1,
                inputs=[dict(index=0, previous_outpoint_hash=PARENT,
                             previous_outpoint_index="1", covenant_id=CID)],
                outputs=[dict(index=0, amount=123, covenant_authorizing_input=0, covenant_id=OTHER),
                         dict(index=1, amount=7, covenant_authorizing_input=None, covenant_id=None)])


def records(end=20, seq=0):
    return archive.archive_pages("https://example.test/data/mainnet", "https://rest.test",
                                 dict(after_daa=20, after_seq=seq), end, 50, 0)


class ArchiveTest(unittest.TestCase):
    @patch("archive._request")
    def test_boundary_split_and_multicovenant(self, request):
        request.side_effect = [page(event(), seq=3), [tx()], page(event(OTHER), event(daa=21))]
        pages = list(records(seq=2))
        row = pages[0][0][0]
        self.assertEqual(row["bound_inputs"], [dict(index=0, covenant_id=CID, previous_outpoint_hash=PARENT,
                                                   previous_outpoint_index=1)])
        self.assertEqual(row["bound_outputs"], [dict(index=0, covenant_id=OTHER, amount_sompi=123,
                                                    authorizing_input=0)])
        self.assertEqual(pages[0][1], dict(after_daa=20, after_seq=3))
        self.assertEqual(pages[1], ([], dict(after_daa=21, after_seq=0)))
        self.assertEqual(request.call_count, 3)
        self.assertIn("/data/mainnet/events?after_daa=20&after_seq=3", request.call_args.args[0])

    @patch("archive._request")
    def test_spend_only_and_reverse_order_search(self, request):
        terminal = dict(tx(PARENT), version=0, outputs=[])
        request.side_effect = [page(event(), event(OTHER), event(txid=PARENT), seq=3),
                               [terminal, tx()], page()]
        pages = list(records())
        rows = {r["transaction_id"]: r for r in pages[0][0]}
        self.assertEqual(rows[PARENT]["bound_outputs"], [])
        self.assertEqual(rows[PARENT]["bound_inputs"][0]["covenant_id"], CID)
        self.assertEqual(request.call_args_list[1].args[2], {"transactionIds": [TX, PARENT]})
        self.assertEqual(pages[-1][1]["after_daa"], 21)

    @patch("archive._request")
    def test_invalid_or_incomplete_results_cannot_advance(self, request):
        for case in [[], [tx(), tx()], [tx(PARENT)], [dict(tx(), accepting_block_hash=TX)],
                     [dict(tx(), inputs=[{"index": 0}])], [dict(tx(), inputs=[])],
                     [dict(tx(), outputs=[dict(index=0, covenant_id=CID)])],
                     [dict(tx(), outputs=[dict(index=0, covenant_id=CID, covenant_authorizing_input=1)])],
                     [dict(tx(), outputs=[dict(index=0, covenant_id=None, covenant_authorizing_input=0)])]]:
            with self.subTest(case=case), self.assertRaises(archive.ArchiveError):
                request.side_effect = [page(event()), case]
                next(records())
        request.side_effect = [page(event(PARENT)), [tx()]]
        with self.assertRaisesRegex(archive.ArchiveError, "Missing event covenant"):
            next(records())

    @patch("archive._request")
    def test_cursor_stall_inconsistent_order_and_lag(self, request):
        for case in [page(event(), seq=0), page(event(daa=19)), page(event(), event(daa=19)),
                     page(event(daa=21), event(daa=20)),
                     dict(page(), processed_daa=19), dict(page(), network="testnet-10")]:
            with self.subTest(case=case), self.assertRaises(archive.ArchiveError):
                request.side_effect = [case]
                next(records())

    @patch("archive._request")
    def test_large_event_pages_use_bounded_search_batches(self, request):
        ids = [f"{n:064x}" for n in range(51)]
        request.side_effect = [page(*(event(txid=tid) for tid in ids), seq=51),
                               [tx(tid) for tid in reversed(ids[:50])], [tx(ids[-1])], page()]
        pages = list(records())
        self.assertEqual({r["transaction_id"] for r in pages[0][0]}, set(ids))
        batches = [call.args[2]["transactionIds"] for call in request.call_args_list if len(call.args) == 3]
        self.assertEqual(batches, [ids[:50], ids[50:]])

    @patch("archive.time.sleep")
    @patch("archive.urlopen")
    def test_retry_and_request_fields(self, open_url, sleep):
        def body(obj):
            return io.BytesIO(json.dumps(obj).encode())

        open_url.side_effect = [HTTPError("https://example.test", 429, "slow", {"Retry-After": "12"}, None),
                                body(page(event(), event(daa=21))), body([tx()])]
        self.assertEqual(len(list(records())), 1)
        sleep.assert_any_call(12)
        req = open_url.call_args.args[0]
        self.assertEqual(req.get_method(), "POST")
        self.assertEqual(json.loads(req.data), {"transactionIds": [TX]})
        url = urlsplit(req.full_url)
        self.assertEqual(url.path, "/transactions/search")
        self.assertEqual(parse_qs(url.query)["acceptance"], ["accepted"])
        self.assertEqual(parse_qs(url.query)["fields"], ["transaction_id,version,accepting_block_hash,inputs,outputs"])
