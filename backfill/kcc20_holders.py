"""Combine archived scripts with accepted genesis and retained witness evidence.

No remote lookups or DB writes. The Rust --states-only importer independently
checks all programs and commitments before adding these content-addressed rows.
"""
import argparse
from collections import Counter
from pathlib import Path
import json

from kcc20_launch import launch_states
from kcc20_states import encode, load, p2sh, raw_states, templates


def seed_proofs(tx, seeds):
    inputs, outputs = tx["inputs"] or [], tx["outputs"] or []
    if len(inputs) != 1 or inputs[0][1] is not None or len(outputs) < 2:
        return
    script = bytes.fromhex(inputs[0][4] or "")
    if len(script) != 34 or script[0] != 32 or script[-1] != 0xac:
        return
    first, second = outputs[:2]
    if not first[1] or first[1:3] != second[1:3] or first[2] != 0:
        return
    for seed in seeds:
        proof = seed[:68] + script[1:33] + seed[100:]
        if p2sh(proof) == second[3]:
            yield second[3], proof.hex()


def retained(tx):
    inputs = [dict(index=i[0], covenant_id=i[1], previous_outpoint_hash=i[2],
                   previous_outpoint_index=i[3], signature_script=i[5])
              for i in tx["inputs"] or [] if i[5] and i[1]]
    if inputs:
        return dict(transaction_id=tx["tx"], accepting_block_hash=tx["accept"], inputs=inputs)


def read_tsv(path):
    rows = {}
    with path.open() as f:
        for line in f:
            script, rest = line.rstrip("\n").split("\t", 1)
            if script in rows:
                raise ValueError(f"duplicate script in {path}")
            rows[script] = rest
    return rows


def write_tsv(path, rows):
    with path.open("w") as f:
        for script, data in sorted(rows.items()):
            print(script, data, sep="\t", file=f)


def build(archive, local, raw, issuer_file, output):
    programs = templates()
    seeds = [(Path(__file__).parent / "seed" / f"{ref}.bin").read_bytes()
             for ref in ("c8a08711", "b7824660")]
    states = read_tsv(archive / "states.tsv")
    issuers = read_tsv(issuer_file)
    count = Counter()
    external = {t["transaction_id"]: t for path in sorted(raw.glob("*.json.gz")) for t in load(path)}

    def add(script, key, state, origin):
        value = key + "\t" + state
        if script in states:
            if states[script] != value:
                raise ValueError("inconsistent archived token state")
        else:
            states[script] = value
            count[origin] += 1

    with local.open() as f:
        for line in f:
            tx = json.loads(line)
            for lock, proof in seed_proofs(tx, seeds):
                if issuers.setdefault(lock, proof) != proof:
                    raise ValueError("conflicting seed proof")
                count["seed_outputs"] += 1
            witness = retained(tx) or external.get(tx["tx"])
            if not witness:
                continue
            if witness["accepting_block_hash"] != tx["accept"]:
                raise ValueError("acceptance changed, refresh transaction evidence")
            if tx["inputs"] and tx["outputs"]:
                for script, key, state in launch_states(tx, witness, programs):
                    add(script, key, state, "launch")
            targets = {i[4] for i in tx["inputs"] or [] if i[1]}
            targets.update(o[3] for o in tx["outputs"] or [] if o[1])
            for key, fields, _ in raw_states(witness, programs):
                if fields is None:
                    continue
                body = programs[key]
                data = encode(fields)
                lock = p2sh(body[:34] + data + body[146:])
                if lock in targets:
                    add(lock, key, data.hex(), "witness")

    if issuers.keys() & states.keys():
        raise ValueError("ambiguous state type")
    output.mkdir(parents=True, exist_ok=True)
    write_tsv(output / "templates.tsv", {k: code.hex() for k, code in programs.items()})
    write_tsv(output / "states.tsv", states)
    write_tsv(output / "issuers.tsv", issuers)
    print(json.dumps(dict(token_scripts=len(states), issuer_scripts=len(issuers), **count)))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("archive", type=Path, help="Verified transfer archive with states.tsv")
    p.add_argument("local", type=Path, help="Output from kcc20_evidence.sql")
    p.add_argument("raw", type=Path, help="Directory of accepted market launch witnesses")
    p.add_argument("issuers", type=Path, help="Output of kcc20_issuers.py")
    p.add_argument("output", type=Path, help="Separate directory for the verified importer")
    a = p.parse_args()
    if a.archive.resolve() == a.output.resolve():
        p.error("use a separate output directory")
    build(a.archive, a.local, a.raw, a.issuers, a.output)
