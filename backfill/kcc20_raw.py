"""Supplement missing state preimages from accepted public Kaspa REST transactions."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import re
import time
import urllib.request

URL = "https://api.kaspa.org/transactions/search?acceptance=accepted&fields=transaction_id,accepting_block_hash,inputs,outputs"


def fetch(ids, folder):
    if not ids or len(ids) > 1000 or not all(re.fullmatch("[0-9a-f]{64}", i) for i in ids):
        raise ValueError("expected 1 to 1000 distinct transaction IDs")
    data = json.dumps({"transactionIds": sorted(ids)}).encode()
    name = folder / (hashlib.sha256(data).hexdigest() + ".json.gz")
    if not name.exists():
        req = urllib.request.Request(URL, data, headers={"Content-Type": "application/json",
                                     "User-Agent": "Kascan-KCC20-backfill/1", "Accept-Encoding": "gzip"})
        with urllib.request.urlopen(req, timeout=120) as reply:
            body = reply.read()
            if reply.getheader("Content-Encoding") == "gzip":
                body = gzip.decompress(body)
        rows = json.loads(body)
        if len(rows) != len(ids) or {t["transaction_id"] for t in rows} != set(ids):
            raise ValueError("archive returned unexpected or missing transactions")
        tmp = name.with_suffix(".part")
        tmp.write_bytes(gzip.compress(body, 3))
        tmp.replace(name)
    print(name, len(ids), "accepted transactions", flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("ids", type=Path)
    p.add_argument("directory", type=Path)
    args = p.parse_args()
    args.directory.mkdir(parents=True, exist_ok=True)
    requested = sorted(set(args.ids.read_text().split()))
    for start in range(0, len(requested), 1000):
        if start:
            time.sleep(505)
        fetch(requested[start:start + 1000], args.directory)
