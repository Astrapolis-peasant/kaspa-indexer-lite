"""Read KIP-20 candidates from KasCov and verify their details via Kaspa REST.

The cursor measures progress in the event feed only. It cannot establish that an
external index has captured every accepted transaction in a DAA interval.
"""

import json
import math
import re
import time
from email.utils import parsedate_to_datetime
from http.client import IncompleteRead
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode, urlsplit
from urllib.request import Request, urlopen


class ArchiveError(RuntimeError):
    """The current page cannot safely be checkpointed."""


def _number(value, name, maximum=2**63 - 1):
    # Kaspa REST can return previous_outpoint_index as a decimal string.
    if isinstance(value, str) and re.fullmatch("[0-9]{1,20}", value):
        value = int(value)
    if type(value) is not int or not 0 <= value <= maximum:
        raise ArchiveError(f"Invalid {name}: {value!r}")
    return value


def _hash(value):
    if not isinstance(value, str) or not re.fullmatch("[0-9a-fA-F]{64}", value):
        raise ArchiveError(f"Expected 32-byte hex identifier, got {value!r}")
    return value.lower()


def _endpoint(base, suffix):
    parts = urlsplit(base)
    if parts.scheme not in ("https", "http") or not parts.netloc or parts.query or parts.fragment:
        raise ArchiveError("Expected an HTTP(S) archive URL without a query or fragment")
    base = base.rstrip("/")
    parent, route = suffix.rsplit("/", 1)
    if base.endswith("/" + route):
        return base
    return base + ("/" + route if base.endswith(parent) else suffix)


def _request(url, delay, payload=None):
    # POST /transactions/search is a read-only query and can be retried.
    request = Request(url, data=None if payload is None else json.dumps(payload).encode(),
                      headers={"Content-Type": "application/json", "Accept": "application/json",
                               "User-Agent": "Kascan-Covenant-Backfill/1"})
    for attempt in range(5):
        time.sleep(delay)
        wait = 2**attempt
        try:
            with urlopen(request, timeout=30) as response:
                return json.load(response)
        except HTTPError as exc:
            if exc.fp is not None:
                exc.close()
            if exc.code not in (408, 429, 500, 502, 503, 504):
                raise ArchiveError(f"Archive request rejected: HTTP {exc.code}") from exc
            retry = exc.headers.get("Retry-After") if exc.headers else None
            if retry:
                try:
                    seconds = int(retry) if retry.isdecimal() else parsedate_to_datetime(retry).timestamp() - time.time()
                except (ValueError, OverflowError):
                    seconds = 0
                wait = max(wait, seconds)
            failure = exc
        except (URLError, TimeoutError, ConnectionError, IncompleteRead, ValueError) as exc:
            failure = exc
        if attempt == 4:
            raise ArchiveError(f"Archive request failed after five attempts: {failure}") from failure
        time.sleep(wait)


def _items(tx, key):
    items = tx[key]
    if not isinstance(items, list):
        raise ArchiveError(f"Expected a list for {key}")
    for position, item in enumerate(items):
        if _number(item["index"], "index") != position:
            raise ArchiveError(f"Missing or out-of-order {key} in {tx['transaction_id']}")
        yield position, item


def _record(tx, daa):
    inputs, outputs = [], []
    for index, item in _items(tx, "inputs"):
        if item["covenant_id"] is not None:
            inputs.append(dict(index=index, covenant_id=_hash(item["covenant_id"]),
                               previous_outpoint_hash=_hash(item["previous_outpoint_hash"]),
                               previous_outpoint_index=_number(item["previous_outpoint_index"], "outpoint", 2**32 - 1)))
    for index, item in _items(tx, "outputs"):
        cid, auth = item["covenant_id"], item["covenant_authorizing_input"]
        if cid is None and auth is None:
            continue
        auth = _number(auth, "authorizing_input", 65535)
        if auth >= len(tx["inputs"]) or _number(tx["version"], "version") < 1:
            raise ArchiveError(f"Invalid output binding in {tx['transaction_id']}")
        outputs.append(dict(index=index, covenant_id=_hash(cid), authorizing_input=auth,
                            amount_sompi=_number(item["amount"], "amount")))
    return dict(transaction_id=_hash(tx["transaction_id"]), accepted_by=_hash(tx["accepting_block_hash"]),
                accepting_daa=daa, bound_inputs=inputs, bound_outputs=outputs)


def _details(events, cached, search, delay):
    # A transfer can emit multiple events, even across adjacent feed pages.
    pending = {txid: daa for txid, daa, _, _ in events if txid not in cached}
    records = []
    # An event page can be much larger than the REST search batch limit.
    ids = list(pending)
    for start in range(0, len(ids), 50):
        batch = ids[start:start + 50]
        txs = _request(search, delay, {"transactionIds": batch})
        if not isinstance(txs, list):
            raise ArchiveError("Expected a transaction list from the archive")
        for tx in txs:
            txid = _hash(tx["transaction_id"])
            if txid not in pending or txid not in batch:
                raise ArchiveError(f"Unexpected or duplicate transaction {txid}")
            record = _record(tx, pending.pop(txid))
            cached[txid] = record
            records.append(record)
        missing = pending.keys() & set(batch)
        if missing:
            raise ArchiveError(f"Archive omitted {len(missing)} transactions, including {min(missing)}")
    for txid, daa, block, cid in events:
        record = cached[txid]
        if (record["accepting_daa"], record["accepted_by"]) != (daa, block):
            raise ArchiveError(f"Acceptance mismatch for {txid}")
        if not any(b["covenant_id"] == cid for b in record["bound_inputs"] + record["bound_outputs"]):
            raise ArchiveError(f"Missing event covenant {cid} in transaction {txid}")
    return records


def archive_pages(events_base, rest_base, cursor, end_daa, page_size, delay):
    """Yield (validated records, next cursor) through end_daa inclusive.

    Save the cursor only after committing the entire page, including empty
    pages. A resumed boundary can repeat a transaction, so writes must be
    idempotent. The cursor past a finished range is (end_daa + 1, 0).
    """
    feed = _endpoint(events_base, "/data/mainnet/events")
    search = _endpoint(rest_base, "/transactions/search") + (
        "?acceptance=accepted&fields=transaction_id,version,accepting_block_hash,inputs,outputs"
    )
    page_size = _number(page_size, "page_size", 1000)
    if not page_size or not math.isfinite(delay) or delay < 0:
        raise ArchiveError("Use page_size 1..1000 and a nonnegative request delay")
    end_daa = _number(end_daa, "end_daa")
    cached = {}
    try:
        daa = _number(cursor["after_daa"], "after_daa")
        seq = _number(cursor["after_seq"], "after_seq")
        while daa <= end_daa:
            query = urlencode(dict(after_daa=daa, after_seq=seq, limit=page_size))
            page = _request(feed + "?" + query, delay)
            if page.get("network") != "mainnet" or not isinstance(page["events"], list):
                raise ArchiveError("Expected a mainnet event feed")
            events = []
            previous = daa
            for event in page["events"]:
                score = _number(event["accepting_daa"], "accepting_daa")
                if score < previous:
                    raise ArchiveError("The event feed moved backwards")
                previous = score
                if score > end_daa:
                    continue
                seq = seq + 1 if score == daa else 1
                daa = score
                events.append((_hash(event["txid"]), daa, _hash(event["accepting_block"]),
                               _hash(event["covenant_id"])))
            if not page["events"]:
                tip = _number(page.get("processed_daa", page.get("tip_daa")), "feed tip")
                if tip < end_daa:
                    raise ArchiveError(f"Event feed is only at DAA {tip}, below {end_daa}")
            if not page["events"] or len(events) < len(page["events"]):
                daa, seq = end_daa + 1, 0
            elif (daa, seq) != (_number(page["next_after_daa"], "next_after_daa"),
                               _number(page["next_after_seq"], "next_after_seq")):
                raise ArchiveError("Event cursor disagrees with the returned events")
            records = _details(events, cached, search, delay)
            cached = {key: rec for key, rec in cached.items() if rec["accepting_daa"] == daa}
            yield records, dict(after_daa=daa, after_seq=seq)
    except (KeyError, TypeError, AttributeError) as exc:
        raise ArchiveError(f"Incomplete or malformed archive data: {exc}") from exc
