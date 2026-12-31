"""Enumerate supported KCC-20 candidates from a full, unfiltered mainnet directory."""
import argparse
import http.client
import json
from pathlib import Path
import re
import time

from kcc20_events import fetch
from kcc20_states import templates


def discover(folder):
    folder.mkdir(parents=True, exist_ok=True)
    if any(folder.glob("page*.json")):
        raise ValueError("use a fresh snapshot directory")
    programs = templates()
    client = http.client.HTTPSConnection("kascov.io", timeout=40)
    tokens, selected = set(), set()
    total = None
    cursor = ""
    number = 0
    while True:
        page = fetch(client, "/data/mainnet/tokens.json?limit=500" + cursor)
        if total is None:
            total = page["tokens_total"]
        if page["network"] != "mainnet" or page["tokens_total"] != total:
            raise ValueError("directory changed, start a fresh snapshot")
        for token in page["tokens"]:
            key = token["covenant_id"]
            if not re.fullmatch("[a-f0-9]{64}", key) or key in tokens:
                raise ValueError("invalid or duplicate ID")
            tokens.add(key)
            if (token.get("standard") or {}).get("template_hash") in programs:
                selected.add(key)
        (folder / f"page{number:03d}.json").write_text(json.dumps(page))
        number += 1
        if not page.get("next_after_id"):
            break
        last = page["tokens"][-1]
        if (page["next_after_id"] != last["covenant_id"]
                or page["next_after_daa"] != last["last_activity_daa"]):
            raise ValueError("inconsistent page cursor")
        cursor = f"&after_daa={int(page['next_after_daa'])}&after_id={page['next_after_id']}"
        time.sleep(1)
    client.close()
    if len(tokens) != total or not selected:
        raise ValueError("incomplete directory or no recognized contracts")
    (folder / "ids-modern.txt").write_text("".join(k+"\n" for k in sorted(selected)))
    print(len(selected), "supported IDs of", total, "at DAA", page["tip_daa"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    discover(parser.parse_args().directory)
