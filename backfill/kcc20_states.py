"""Build offline 112-byte KCC-20 state witnesses for locally observed P2SH commitments."""
import argparse
from collections import defaultdict
import gzip
import hashlib
import json
from pathlib import Path

WIDTHS = (8, 32, 1, 1, 32, 32)
SCHEMES = {"": 0, "p2pkh-schnorr": 1, "p2pkh-ecdsa": 2, "script": 3, "covenant": 4}
LENGTHS = (4031, 7214, 11458)
DEFAULTS = {(0, bytes(32)), (1, bytes(32)), (1, (999999).to_bytes(32, "little"))}


def load(path):
    with gzip.open(path, "rt") as f:
        return json.load(f)


def pushes(b):
    while b:
        n, b = b[0], b[1:]
        if 76 <= n <= 78:
            width = 1 << (n - 76)
            if len(b) < width:
                raise ValueError("bad push")
            n, b = int.from_bytes(b[:width], "little"), b[width:]
        elif 81 <= n <= 96:
            yield bytes([n - 80])
            continue
        elif n > 75:
            raise ValueError("non-push")
        if len(b) < n:
            raise ValueError("truncated push")
        yield b[:n]
        b = b[n:]


def encode(fields):
    if tuple(map(len, fields)) != WIDTHS:
        raise ValueError("bad KCC-20 state widths")
    return b"".join(bytes([len(f)]) + f for f in fields)


def templates():
    result = {}
    for path in (Path(__file__).resolve().parents[1] / "tests/fixtures").glob("*.sig"):
        sig = path.read_bytes()
        for n in LENGTHS:
            if sig[-n:][:2] == b"\x6b\x20":
                redeem = sig[-n:]
                result[redeem[2:34].hex()] = redeem
    if sorted(map(len, result.values())) != list(LENGTHS):
        raise ValueError("missing fixture templates")
    return result


def p2sh(redeem):
    return "aa20" + hashlib.blake2b(redeem, digest_size=32).hexdigest() + "87"


def candidates(path, tokens):
    pairs, acceptance = {}, {}
    targets = defaultdict(set)
    with gzip.open(path, "rt") as f:
        for line in f:
            txid, accepted_by, _, raw_ins, raw_outs = line.rstrip("\n").split("\t")
            groups = defaultdict(lambda: (set(), set()))
            for pos, side in enumerate((raw_ins, raw_outs)):
                for _, cid, script, *_ in ([] if side == r"\N" else json.loads(side) or []):
                    if cid in tokens and script:
                        groups[cid][pos].add(script)
                        targets[tokens[cid]].add(script)
            for cid, (ins, outs) in groups.items():
                if ins and outs:
                    pairs[txid, cid] = ins, outs
                    acceptance[txid] = accepted_by
    return pairs, targets, acceptance


def next_states(columns):
    n = len(columns[0]) // 8
    if all(len(c) == w * n for c, w in zip(columns, WIDTHS)):
        for p in range(n):
            yield [c[p*w:(p+1)*w] for c, w in zip(columns, WIDTHS)]


def raw_states(tx, programs):
    for i in tx["inputs"]:
        try:
            args = list(pushes(bytes.fromhex(i.get("signature_script") or "")))
            if len(args) < 2:
                continue
            redeem = args[-1]
            key = redeem[2:34].hex()
            template = programs.get(key)
            if not template or redeem[:34] != template[:34]:
                continue
            # Issuers embed the destination contract body and initial states.
            # Never decode their own minter/seed state as a token transfer.
            marker = (args[-2].hex(), len(redeem), len(args))
            if marker in {("350b1149", 8499, 3), ("71c1f960", 8499, 8)}:
                # These calls only update the issuer's 250-byte state.
                digest = hashlib.sha256(redeem[:34] + redeem[284:]).hexdigest()
                if digest == "d6e7f52db3fce995d8b33d2b028912671497851a5a73f63b19ccd1b2005a781d":
                    yield key, None, (i.get("covenant_id"), marker[0], redeem)
                continue
            offset = {("d6ab264c", 8499, 16): 3, ("e3505180", 1473, 10): 0}.get(marker)
            if offset is not None and args[-3] == template[146:]:
                for fields in next_states(args[offset:offset+6]):
                    yield key, fields, (i.get("covenant_id"), marker[0], redeem)
                continue
            if redeem[146:] != template[146:]:
                continue
            fields = list(pushes(redeem[34:146]))
            if encode(fields) != redeem[34:146]:
                continue
            yield key, fields, None
            if len(args) == 9 and args[-2].hex() == "79c71c23":
                for fields in next_states(args[:6]):
                    yield key, fields, None
        except ValueError:
            continue


def main(root):
    programs = templates()
    tokens = {}
    guards = defaultdict(lambda: set(DEFAULTS))
    for page in (root / "directory").glob("page*.json"):
        for t in json.loads(page.read_bytes())["tokens"]:
            key = (t.get("standard") or {}).get("template_hash")
            if key in programs:
                tokens[t["covenant_id"]] = key
                f = t["fields"]
                guards[key].add((int(f["borrow_scheme"], 16), bytes.fromhex(f["borrow_guard"])))
    if not tokens:
        raise ValueError("no matching directory")
    pairs, targets, acceptance = candidates(root / "candidates.tsv.gz", tokens)
    states = {}

    def save(key, fields):
        state = encode(fields)
        template = programs[key]
        script = p2sh(template[:34] + state + template[146:])
        if script in targets[key]:
            states[script] = key, state.hex()
            return script
        return None

    fetched, issuances = set(), {}
    for path in sorted((root / "raw").glob("*.json.gz")):
        for tx in load(path):
            txid = tx["transaction_id"]
            if txid not in acceptance or tx.get("accepting_block_hash") != acceptance[txid]:
                continue
            fetched.add(txid)
            for key, fields, issuance in raw_states(tx, programs):
                script = save(key, fields) if fields else None
                if script:
                    guards[key].add((fields[3][0], fields[4]))
                if issuance:
                    cid, tag, redeem = issuance
                    ins, outs = pairs.get((txid, cid), ((), ()))
                    if p2sh(redeem) in ins and (fields is None or script in outs):
                        issuances[txid, cid] = tag, redeem.hex()

    total, counts = {}, defaultdict(set)
    observations = set()
    for path in sorted((root / "events").glob("*.json.gz")):
        row = load(path)
        cid = row["token_id"]
        if cid not in tokens:
            continue
        total[cid] = row["events_total"]
        key = tokens[cid]
        for e in row["events"]:
            counts[cid].add(e["seq"])
            if not e.get("owner_to") or not e.get("amount_str"):
                continue
            prefix, _, raw = e["owner_to"].rpartition(":")
            if prefix not in SCHEMES:
                continue
            owner = bytes.fromhex(raw)
            amount = int(e["amount_str"])
            extension = bytes.fromhex(e.get("class_to") or "00"*32)
            if len(owner) == len(extension) == 32 and 0 <= amount < 2**63:
                observations.add((key, amount, owner, SCHEMES[prefix], extension))
    # Sequence numbers can have holes. Count distinct events, not the largest
    # sequence or number of rows (one transition can have several outputs).
    complete = {cid for cid, n in total.items() if len(counts[cid]) >= n - 1}
    for key, amount, owner, scheme, extension in observations:
        for borrow, guard in guards[key]:
            save(key, [amount.to_bytes(8, "little"), owner, bytes([scheme]), bytes([borrow]), guard, extension])

    with (root / "templates.tsv").open("w") as file:
        for key, data in sorted(programs.items()):
            print(key, data.hex(), sep="\t", file=file)
    with (root / "states.tsv").open("w") as file:
        for script, (key, state) in sorted(states.items()):
            print(script, key, state, sep="\t", file=file)
    covered = [(tx, cid) for tx, cid in pairs if cid in complete]
    gaps = {pair for pair in pairs if any(s not in states for side in pairs[pair] for s in side)}
    missing = sorted({tx for tx, cid in gaps} - fetched)
    unknown = sorted((tx, cid) for tx, cid in gaps - issuances.keys() if tx in fetched)
    with (root / "issuance.tsv").open("w") as file:
        for (tx, cid), (tag, redeem) in sorted(issuances.items()):
            print(tx, cid, tag, redeem, sep="\t", file=file)
    (root / "unknown.tsv").write_text("".join(f"{tx}\t{cid}\n" for tx, cid in unknown))
    (root / "unmatched.txt").write_text("".join(tx+"\n" for tx in missing))
    print(f"{len(total)} seen IDs, {len(complete)}/{len(tokens)} complete, "
          f"{len(states)} verified states, {len(covered)}/{len(pairs)} candidate groups covered, "
          f"{len(missing)} transactions needing raw scripts, {len(issuances)} issuer groups, "
          f"{len(unknown)} unresolved after raw lookup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="Directory containing candidates.tsv.gz, directory/, events/ and optional raw/")
    main(parser.parse_args().root)
