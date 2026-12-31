"""Collect public KCC-20 state hints. Never trust feed labels as transfers."""
import argparse
import gzip
import http.client
import json
from pathlib import Path
import re
import time


def fetch(client, url):
    for attempt in range(8):
        wait = 2**attempt
        try:
            client.request("GET", url, headers={"Accept-Encoding": "gzip", "Accept": "application/json",
                                               "User-Agent": "Kascan-KCC20-backfill/1"})
            reply = client.getresponse()
            raw = reply.read()
            if reply.status == 200:
                return json.loads(gzip.decompress(raw) if reply.getheader("Content-Encoding") == "gzip" else raw)
            if reply.status not in (408, 429, 500, 502, 503, 504):
                raise RuntimeError((reply.status, raw[:140]))
            if reply.status == 429:
                wait = max(60, int(reply.getheader("Retry-After", "60")), wait)
            print("retry", reply.status, url, wait, flush=True)
        except (OSError, http.client.HTTPException, ValueError, EOFError) as exc:
            print("retry", exc, url, wait, flush=True)
        client.close()
        time.sleep(wait)
    raise RuntimeError("repeated archive failure")


def collect(ids, folder, delay):
    folder.mkdir(parents=True, exist_ok=True)
    client = http.client.HTTPSConnection("kascov.io", timeout=45)
    total = 0
    due = 0
    for n, cid in enumerate(ids):
        if not re.fullmatch("[0-9a-f]{64}", cid):
            raise ValueError("invalid ID")
        cursor = 0
        while True:
            path = folder / f"{cid}-{cursor}.json.gz"
            if path.exists():
                data = json.loads(gzip.decompress(path.read_bytes()))
            else:
                time.sleep(max(0, due - time.monotonic()))
                due = time.monotonic() + delay
                data = fetch(client, f"/data/mainnet/token/{cid}/events?order=asc&after_seq={cursor}&limit=1000")
            events = data["events"]
            if (data["network"] != "mainnet" or data["token_id"] != cid or data["order"] != "asc"
                    or any(e["seq"] <= cursor for e in events)):
                raise ValueError(f"unexpected page for {cid}")
            if not path.exists():
                temp = path.with_suffix(".part")
                temp.write_bytes(gzip.compress(json.dumps(data, separators=(",", ":")).encode(), 2))
                temp.replace(path)
            total += len(events)
            following = data.get("next_after_seq")
            if following is None:
                break
            if not events or following != max(e["seq"] for e in events) or following <= cursor:
                raise ValueError("bad cursor")
            cursor = following
        print(n + 1, len(ids), "ids", cid[:8], total, "observations", flush=True)
    client.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ids", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--delay", type=float, default=1.0)
    args = parser.parse_args()
    collect(list(dict.fromkeys(args.ids.read_text().split())), args.directory, args.delay)
