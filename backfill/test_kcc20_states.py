"""Offline KCC-20 commitment checks on real mainnet fixtures."""
from contextlib import redirect_stdout
import gzip
import io
import json
from pathlib import Path
import tempfile
import unittest

import kcc20_states as states

FIXTURES = Path(__file__).resolve().parents[1] / "tests/fixtures"
TOKEN = "50b3477e7368d0c5bfbd64483b4607350ec411377972f33e40b2d4b6d1513fd3"
POOL = "28e7758e6fc0e2054cceb7f87f9da44a53accfa0a1795c8075c80fb99c83aaad"
TX = "516103fe18b9c130aa8f7208b8100b8f9175197f84a7825abd19a55f29c9fd0b"
PRIOR = "aa20e93b1b958284696c1956fd2a510c07f7c8c7c0cc1cf90b98ba674b38f6e9da1087"
CHANGE = "aa2038c134ce4389ed65686e6a0db9cfe618976feb1a6fed7d9186415525f2e57d3987"
PAYMENT = "aa20b270e811a3e27d3f20bf58d9c90e9f9bf306f7e2d59af762d412364bc7abbe8187"


def write(path, value):
    with gzip.open(path, "wt") as file:
        json.dump(value, file)


class StateTests(unittest.TestCase):
    def test_real_leaders_and_tampered_template(self):
        programs = states.templates()
        for path in FIXTURES.glob("kcc20-*.sig"):
            sig = path.read_bytes()
            tx = {"inputs": [{"signature_script": sig.hex()}]}
            rows = list(states.raw_states(tx, programs))
            self.assertEqual(len(rows), 3)
            self.assertTrue(all(len(states.encode(fields)) == 112 for _, fields, _ in rows))
            tx["inputs"][0]["signature_script"] = (sig[:-1] + bytes([sig[-1] ^ 1])).hex()
            self.assertEqual(list(states.raw_states(tx, programs)), [])

    def test_p2sh_filter_and_accepted_raw_supplement(self):
        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()):
            root = Path(tmp)
            for name in ("directory", "events", "raw"):
                (root / name).mkdir()
            key = next(k for k in states.templates() if k.startswith("9703"))
            token = dict(covenant_id=TOKEN, standard=dict(template_hash=key),
                         fields=dict(borrow_scheme="00", borrow_guard="00"*32))
            (root / "directory/page000.json").write_text(json.dumps(dict(tokens=[token])))
            with gzip.open(root / "candidates.tsv.gz", "wt") as file:
                print(TX, "accepted", 0, json.dumps([[1, TOKEN, PRIOR]]),
                      json.dumps([[1, TOKEN, CHANGE], [2, TOKEN, PAYMENT]]), sep="\t", file=file)
                print("genesis", "accepted", 0, r"\N", json.dumps([[1, TOKEN, "aa20"]]),
                      sep="\t", file=file)
            events = [dict(seq=1, amount_str="6166124916", owner_to="covenant:" + POOL),
                      dict(seq=2, amount_str="1", owner_to="covenant:" + POOL)]
            write(root / "events/one.json.gz", dict(token_id=TOKEN, events=events, events_total=3))
            sig = (FIXTURES / "kcc20-516103fe.sig").read_bytes()
            tx = dict(transaction_id=TX, accepting_block_hash="orphan",
                      inputs=[dict(signature_script=sig.hex())])
            raw = root / "raw/one.json.gz"
            write(raw, [tx])
            states.main(root)
            self.assertEqual((root / "unmatched.txt").read_text().splitlines(), [TX])
            self.assertEqual((root / "states.tsv").read_text().split("\t")[0], PRIOR)
            tx["accepting_block_hash"] = "accepted"
            write(raw, [tx])
            states.main(root)
            scripts = {line.split("\t")[0] for line in (root / "states.tsv").read_text().splitlines()}
            self.assertEqual(scripts, {PRIOR, CHANGE, PAYMENT})
            for name in ("unmatched.txt", "issuance.tsv", "unknown.tsv"):
                self.assertEqual((root / name).read_text(), "")


if __name__ == "__main__":
    unittest.main()
