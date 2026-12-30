"""Replay retained mainnet acceptance data over JSON wRPC, without writing the DB."""

import itertools
import json
import math
import re
import time
from contextlib import closing, suppress

import websocket


class NodeError(RuntimeError):
    """The node did not provide a complete, stable page."""


def _hash(value):
    if not isinstance(value, str) or not re.fullmatch("[a-fA-F0-9]{64}", value):
        raise NodeError(f"Invalid mainnet hash or covenant ID: {value!r}")
    return value.lower()


def _uint(value, maximum=2**63 - 1):
    if type(value) is not int or not 0 <= value <= maximum:
        raise NodeError(f"Invalid unsigned integer: {value!r}")
    return value


def _list(value):
    if not isinstance(value, list):
        raise NodeError("Expected a full array from kaspad")
    return value


class _Rpc:
    def __init__(self, url):
        self.url = url
        self.ws = None
        self.ids = itertools.count(1)

    def close(self):
        if self.ws is not None:
            with suppress(websocket.WebSocketException, OSError):
                self.ws.close()
            self.ws = None

    def _request(self, method, params):
        seq = next(self.ids)
        self.ws.send(json.dumps(dict(id=seq, method=method, params=params)))
        response = json.loads(self.ws.recv())
        if str(response["id"]) != str(seq):
            raise NodeError(f"Mismatched response ID for {method}")
        if response.get("error"):
            raise NodeError(f"{method} failed: {response['error']}")
        return response["params"]

    def call(self, method, **params):
        for attempt in range(4):
            try:
                if self.ws is None:
                    self.ws = websocket.create_connection(self.url, timeout=45)
                    info = self._request("getServerInfo", {})
                    if info["networkId"] != "mainnet" or info["isSynced"] is not True:
                        raise NodeError("Backfill requires a synchronized mainnet kaspad")
                return self._request(method, params)
            except (websocket.WebSocketException, OSError, json.JSONDecodeError) as exc:
                self.close()
                if attempt == 3:
                    raise NodeError(f"{method} failed after four attempts: {exc}") from exc
                time.sleep(2**attempt)
            except (KeyError, TypeError) as exc:
                raise NodeError(f"Malformed {method} response: {exc}") from exc


def _block_daa(rpc, block_hash):
    header = rpc.call("getBlock", hash=block_hash, includeTransactions=False)["block"]["header"]
    if _hash(header["hash"]) != block_hash:
        raise NodeError(f"Block header hash mismatch for {block_hash}")
    return _uint(header["daaScore"])


def node_tip(url):
    """Return the exclusive replay start hash, its DAA and virtual DAA."""
    with closing(_Rpc(url)) as rpc:
        try:
            dag = rpc.call("getBlockDagInfo")
            pp = _hash(dag["pruningPointHash"])
            return pp, _block_daa(rpc, pp), _uint(dag["virtualDaaScore"])
        except (KeyError, TypeError) as exc:
            raise NodeError(f"Incomplete pruning point data: {exc}") from exc


def _record(tx, block, daa):
    inputs, outputs = [], []
    txid = _hash(tx["verboseData"]["transactionId"])
    version = _uint(tx["version"], 65535)
    for index, item in enumerate(_list(tx["inputs"])):
        cid = item["verboseData"]["utxoEntry"]["covenantId"]
        if cid is None:
            continue
        prev = item["previousOutpoint"]
        inputs.append(dict(index=index, previous_outpoint_hash=_hash(prev["transactionId"]),
                           previous_outpoint_index=_uint(prev["index"], 2**32 - 1),
                           covenant_id=_hash(cid)))
    for index, item in enumerate(_list(tx["outputs"])):
        binding = item["covenant"]
        if binding is None:
            continue
        auth = _uint(binding["authorizingInput"], 65535)
        if not version or auth >= len(tx["inputs"]):
            raise NodeError(f"Invalid output binding in transaction {txid}")
        outputs.append(dict(index=index, amount_sompi=_uint(item["value"]),
                            covenant_id=_hash(binding["covenantId"]), authorizing_input=auth))
    if inputs or outputs:
        return dict(transaction_id=txid, accepted_by=block, accepting_daa=daa,
                    bound_inputs=inputs, bound_outputs=outputs)


def _page(response, cursor, end_daa):
    if _list(response["removedChainBlockHashes"]):
        raise NodeError("Reorganization at replay cursor. Restart from a surviving predecessor.")
    added = _list(response["addedChainBlockHashes"])
    entries = _list(response["chainBlockAcceptedTransactions"])
    if len(added) != len(entries):
        raise NodeError("Missing acceptance data for added chain blocks")
    if not added:
        raise NodeError(f"Confirmed chain ended at DAA {cursor['daa']} before requested {end_daa}")
    records = []
    last_daa = cursor["daa"]
    seen = {cursor["hash"]}
    for expected, entry in zip(added, entries):
        header = entry["chainBlockHeader"]
        block, daa = _hash(header["hash"]), _uint(header["daaScore"])
        if _hash(expected) != block or block in seen or daa <= last_daa:
            raise NodeError(f"Unexpected chain block or DAA order at {block}")
        seen.add(block)
        last_daa = daa
        if daa <= end_daa:
            for tx in _list(entry["acceptedTransactions"]):
                record = _record(tx, block, daa)
                if record is not None:
                    records.append(record)
            cursor = dict(hash=block, daa=daa)
    return records, dict(cursor, done=last_daa >= end_daa)


def node_pages(url, cursor, end_daa, delay):
    """Replay (cursor, end_daa]. Save the returned cursor after committing each page.

    Consecutive selected-chain blocks can have gaps in their DAA scores. When
    the first block above the cutoff arrives, retain the last in-range hash.
    """
    end_daa = _uint(end_daa)
    if not math.isfinite(delay) or delay < 0:
        raise NodeError("Expected a nonnegative request delay")
    with closing(_Rpc(url)) as rpc:
        try:
            cursor = dict(hash=_hash(cursor["hash"]), daa=_uint(cursor["daa"]))
            if cursor["daa"] > end_daa:
                raise NodeError("Replay start is beyond the cutoff")
            actual = _block_daa(rpc, cursor["hash"])
            if actual != cursor["daa"]:
                raise NodeError(f"Replay cursor DAA {cursor['daa']} differs from block DAA {actual}")
            if cursor["daa"] == end_daa:
                yield [], dict(cursor, done=True)
                return
            while True:
                data = rpc.call("getVirtualChainFromBlockV2", startHash=cursor["hash"],
                                dataVerbosityLevel="Full", minConfirmationCount=10)
                records, cursor = _page(data, cursor, end_daa)
                yield records, cursor.copy()
                if cursor["done"]:
                    return
                time.sleep(delay)
        except (KeyError, TypeError) as exc:
            raise NodeError(f"Incomplete replay data: {exc}") from exc
