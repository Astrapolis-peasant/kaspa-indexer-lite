import json
import unittest
from unittest.mock import Mock, call, patch

import node


PP, FIRST, SECOND, THIRD, TX, PREV, CID = [c * 64 for c in "0123456"]
START = dict(hash=PP, daa=5)
MAINNET = dict(networkId="mainnet", isSynced=True)
HEADER = dict(block=dict(header=dict(hash=PP, daaScore=5)))


def transaction():
    return dict(version=1, verboseData=dict(transactionId=TX),
                inputs=[dict(previousOutpoint=dict(transactionId=PREV, index=3),
                             verboseData=dict(utxoEntry=dict(covenantId=CID)))],
                outputs=[dict(covenant=None), dict(value=105, covenant=dict(covenantId=CID, authorizingInput=0))])


def block(digest, daa, *txs):
    return dict(chainBlockHeader=dict(hash=digest, daaScore=daa), acceptedTransactions=list(txs))


def page(*blocks):
    return dict(removedChainBlockHashes=[],
                addedChainBlockHashes=[b["chainBlockHeader"]["hash"] for b in blocks],
                chainBlockAcceptedTransactions=list(blocks))


def socket(*results, first_id=1):
    ws = Mock()
    ws.recv.side_effect = [data if isinstance(data, Exception) else json.dumps(dict(id=i, params=data))
                           for i, data in enumerate(results, first_id)]
    return ws


@patch("node.websocket.create_connection")
class ReplayTest(unittest.TestCase):
    def test_tip_and_network(self, connect):
        dag = dict(pruningPointHash=PP, virtualDaaScore=240)
        connect.return_value = socket(MAINNET, dag, HEADER)
        self.assertEqual(node.node_tip("ws://test"), (PP, 5, 240))
        connect.return_value.close.assert_called_once()
        for info in [dict(MAINNET, isSynced=False), dict(MAINNET, networkId="testnet-10")]:
            connect.return_value = socket(info)
            with self.assertRaisesRegex(node.NodeError, "mainnet"):
                node.node_tip("ws://test")

    def test_cursor_must_match_header_even_at_cutoff(self, connect):
        for start, end in [(dict(hash=FIRST, daa=5), 12), (dict(hash=PP, daa=4), 4),
                           (dict(hash=PP, daa=6, done=False), 12)]:
            with self.subTest(start=start):
                ws = socket(MAINNET, HEADER)
                connect.return_value = ws
                with self.assertRaisesRegex(node.NodeError, "hash mismatch|cursor DAA"):
                    next(node.node_pages("ws://test", start, end, 0))
                request = json.loads(ws.send.call_args.args[0])
                self.assertEqual(request["method"], "getBlock")
                self.assertEqual(request["params"], dict(hash=start["hash"], includeTransactions=False))
                ws.close.assert_called_once()
        connect.return_value = socket(MAINNET, HEADER)
        self.assertEqual(list(node.node_pages("ws://test", START, 5, 0)), [([], dict(START, done=True))])

    def test_empty_then_bound_then_cutoff(self, connect):
        ws = socket(MAINNET, HEADER, page(block(FIRST, 8)),
                    page(block(SECOND, 12, transaction()), block(THIRD, 18, transaction())))
        connect.return_value = ws
        pages = list(node.node_pages("ws://test", START, 13, 0))
        self.assertEqual(pages[0], ([], dict(hash=FIRST, daa=8, done=False)))
        self.assertEqual(pages[1][1], dict(hash=SECOND, daa=12, done=True))
        self.assertEqual(pages[1][0], [dict(
            transaction_id=TX, accepted_by=SECOND, accepting_daa=12,
            bound_inputs=[dict(index=0, previous_outpoint_hash=PREV, previous_outpoint_index=3, covenant_id=CID)],
            bound_outputs=[dict(index=1, amount_sompi=105, covenant_id=CID, authorizing_input=0)])])
        request = json.loads(ws.send.call_args.args[0])
        self.assertEqual(request["method"], "getVirtualChainFromBlockV2")
        self.assertEqual(request["params"], dict(startHash=FIRST, dataVerbosityLevel="Full", minConfirmationCount=10))
        ws.close.assert_called_once()

    def test_terminal_spend_and_exclusive_start(self, connect):
        tx = dict(transaction(), version=0, outputs=[dict(covenant=None)])
        connect.return_value = socket(MAINNET, HEADER, page(block(FIRST, 12, tx)))
        self.assertEqual(list(node.node_pages("ws://test", START, 10, 0)),
                         [([], dict(START, done=True))])
        connect.return_value = socket(MAINNET, HEADER, page(block(FIRST, 12, tx)))
        [(records, cursor)] = list(node.node_pages("ws://test", START, 12, 0))
        self.assertEqual(len(records[0]["bound_inputs"]), 1)
        self.assertEqual(records[0]["bound_outputs"], [])
        self.assertEqual(cursor, dict(hash=FIRST, daa=12, done=True))

    def test_invalid_page_never_yields(self, connect):
        good = page(block(FIRST, 7))
        missing = transaction()
        del missing["inputs"][0]["verboseData"]["utxoEntry"]["covenantId"]
        bad_authorizer = transaction()
        bad_authorizer["outputs"][1]["covenant"]["authorizingInput"] = 1
        for data in [page(), dict(good, removedChainBlockHashes=[PP]), dict(good, addedChainBlockHashes=[]),
                     dict(good, addedChainBlockHashes=[SECOND]), page(block(FIRST, 8), block(SECOND, 8)),
                     page(block(FIRST, 8), block(FIRST, 9)), page(block(FIRST, 6, missing)),
                     page(block(FIRST, 6, bad_authorizer)), page(block(FIRST, 6, dict(transaction(), outputs=[{}])))]:
            with self.subTest(data=data), self.assertRaises(node.NodeError):
                connect.return_value = socket(MAINNET, HEADER, data)
                next(node.node_pages("ws://test", START, 12, 0))

    @patch("node.time.sleep")
    def test_transient_disconnect_retries_same_hash(self, sleep, connect):
        disconnect = socket(MAINNET, HEADER, TimeoutError())
        retry = socket(MAINNET, page(block(FIRST, 8)), first_id=4)
        connect.side_effect = [disconnect, retry]
        self.assertEqual(list(node.node_pages("ws://test", START, 8, 0)),
                         [([], dict(hash=FIRST, daa=8, done=True))])
        self.assertEqual([json.loads(ws.send.call_args.args[0])["params"]["startHash"]
                          for ws in (disconnect, retry)], [PP, PP])
        sleep.assert_called_once_with(1)
        sleep.reset_mock()
        connect.side_effect = TimeoutError()
        with self.assertRaisesRegex(node.NodeError, "four attempts"):
            node.node_tip("ws://test")
        self.assertEqual(sleep.call_args_list, [call(1), call(2), call(4)])
