"""Verify KCC-20 genesis states embedded in archived market witnesses.

The local transaction supplies accepted outpoints, covenant IDs, and locking
scripts. A witness can suggest a state only. Its market script and every
token state must reproduce their respective local P2SH commitments.
"""
import argparse
import json
from pathlib import Path

from kcc20_states import encode, load, p2sh, pushes, templates


def require(ok, message):
    if not ok:
        raise ValueError(message)


def covenant_balance(amount, owner):
    return [amount.to_bytes(8, "little"), owner, b"\x04", b"\0", bytes(32), bytes(32)]


def quantity(data):
    # These launchers pass quantities as variable-width Script integers.
    require(len(data) <= 8 and not (data and data[-1] & 128), "invalid quantity")
    return int.from_bytes(data, "little")


def launch_states(local, archive, programs):
    """Return (script, template, state) hex triples for the full launch."""
    ins, outs = local["inputs"], local["outputs"]
    if (len(ins), len(outs)) not in ((3, 4), (2, 4), (2, 7)):
        return []
    index = 1 if len(ins) == 3 else 0
    prev = ins[index]
    if not prev[1]:
        return []
    require(local["tx"] == archive["transaction_id"] and
            local["accept"] == archive["accepting_block_hash"], "wrong acceptance")
    witness = next((i for i in archive["inputs"] if i["index"] == index), None)
    require(witness and witness["previous_outpoint_hash"] == prev[2] and
            int(witness["previous_outpoint_index"]) == prev[3] and
            witness["covenant_id"] == prev[1], "wrong market outpoint")
    args = list(pushes(bytes.fromhex(witness["signature_script"])))
    if len(args) < 2:
        return []
    code = args[-1]
    tag = args[-2].hex()
    market_id = bytes.fromhex(prev[1])
    if tag == "a651f278" and len(args) == 4 and len(code) in (8008, 8080) and index == 1:
        # These two launch programs assign the trading lots and a second
        # reserve to the same market. Their creator keys vary by deployment.
        head, body = args[:2]
        key = code[413:445]
        require(key == code[548:580] and ins[0][1] is None and
                outs[2][1:3] == [prev[1], 1], "invalid dual reserve launch")
        lots = int.from_bytes(code[446:449], "little")
        lot_size = int.from_bytes(code[450:452], "little")
        reserve = int.from_bytes(code[581:585], "little")
        outputs = [(0, covenant_balance(lots * lot_size, market_id)),
                   (1, covenant_balance(reserve, market_id))]
    elif tag == "21d8ccbf" and len(args) == 18 and len(code) == 17519 and index == 0:
        # The first seven arguments give the market inventory. The next
        # seven give the buyer's allocation in the same token template.
        head, body = args[14:16]
        key = args[0]
        require(key == args[7] and outs[0][1:3] == [prev[1], 0], "invalid buyer launch")
        outputs = [(i, [quantity(args[n+1]).to_bytes(8, "little"), *args[n+2:n+7]])
                   for i, n in enumerate((0, 7), 1)]
    elif (tag == "901f9b88" and len(args) == 34 and len(code) == 29868
          and index == 0 and len(outs) == 7):
        # The third allocation is locked by a newly created covenant.
        head, body = args[17:19]
        key = args[20]
        require(outs[0][1] == args[0].hex() and outs[3][1:3] == [prev[1], 0] and
                outs[4][1:3] == [args[8].hex(), 1], "invalid third allocation")
        reserve = int.from_bytes(code[3462:3466], "little")
        outputs = [(0, covenant_balance(quantity(args[1]), market_id)),
                   (1, args[21:27]), (2, covenant_balance(reserve, args[8]))]
    else:
        return []

    require(p2sh(code) == prev[4], "wrong market commitment")
    program = programs.get(key.hex())
    require(program and program[:34] == head + b"\x20" + key and program[146:] == body,
            "unsupported launch token program")
    token = outs[outputs[0][0]][1]
    require(token and token != prev[1], "invalid new token ID")
    proofs = []
    for n, fields in outputs:
        require(outs[n][:3] == [n, token, 0], "invalid token binding")
        state = encode(fields)
        script = p2sh(program[:34] + state + body)
        require(script == outs[n][3], "token commitment mismatch")
        proofs.append((script, key.hex(), state.hex()))
    return proofs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("local", type=Path, help="Local accepted transactions in JSONL")
    parser.add_argument("raw", type=Path, help="Directory of raw accepted .json.gz batches")
    parser.add_argument("output", type=Path)
    parser.add_argument("--missing", type=Path, help="Filter by locking script in field 6 of gap PSV")
    args = parser.parse_args()
    programs = templates()
    raw = {tx["transaction_id"]: tx for path in sorted(args.raw.glob("*.json.gz"))
           for tx in load(path)}
    targets = None
    if args.missing:
        targets = {line.split("|")[5] for line in args.missing.read_text().splitlines()}
    rows = set()
    with args.local.open() as f:
        for line in f:
            tx = json.loads(line)
            if tx["tx"] in raw:
                for proof in launch_states(tx, raw[tx["tx"]], programs):
                    if targets is None or proof[0] in targets:
                        rows.add(proof)
    args.output.write_text("".join("\t".join(row)+"\n" for row in sorted(rows)))
    print(f"{len(rows)} verified market launch scripts")


if __name__ == "__main__":
    main()
