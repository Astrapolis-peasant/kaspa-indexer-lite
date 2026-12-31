"""Verified mainnet market launches with negative checks on their binding."""
from pathlib import Path
import unittest

from kcc20_launch import launch_states
from kcc20_states import templates

FIXTURES = Path(__file__).resolve().parents[1] / "tests/fixtures"


class LaunchTests(unittest.TestCase):
    def check_launch(self, tx, index, market, previous, outputs, expected):
        signature = (FIXTURES / f"market-{tx}.witness").read_bytes().hex()
        # The tx label and block are placeholders. Scripts and token data are
        # the original mainnet commitments, in the same input and output order.
        inputs = [[0, None], [1, None], [2, None]][:index+2]
        inputs[index] = [index, market, "prev", 0, previous]
        local = dict(tx=tx, accept="accepted", inputs=inputs, outputs=outputs)
        witness = dict(index=index, previous_outpoint_hash="prev", previous_outpoint_index=0,
                       covenant_id=market, signature_script=signature)
        archive = dict(transaction_id=tx, accepting_block_hash="accepted", inputs=[witness])
        programs = templates()
        records = launch_states(local, archive, programs)
        states = [bytes.fromhex(row[2]) for row in records]
        self.assertEqual([(int.from_bytes(s[1:9], "little"), s[43]) for s in states], expected)
        with self.assertRaisesRegex(ValueError, "acceptance"):
            launch_states(dict(local, accept="orphaned"), archive, programs)
        inputs[index][4] = "wrong market"
        with self.assertRaisesRegex(ValueError, "market commitment"):
            launch_states(local, archive, programs)
        inputs[index][4] = previous
        # Corrupt a sibling output. A matching reserve alone must not pass.
        next(o for o in outputs if o[3] == records[0][0])[3] = "wrong token"
        with self.assertRaisesRegex(ValueError, "token commitment"):
            launch_states(local, archive, programs)

    def test_market_reserve(self):
        market = "ce112beb018d7dcae3b72a5db53fa10ccd6548cfce98c4578846c2bdd9d363c0"
        previous = "aa20e0380992c5e5c15caf820b9b1c9fcc4caa55743f4408acdfe39fcd6efc11a18587"
        token = "c4610e045e2d29a4e709280e12fba20f2fcada93bf6c92dfaabc13ad88b03976"
        self.check_launch("02dac2ea", 1, market, previous, [
            [0, token, 0, "aa206aea8bd022e9b3fc4249a5d06ec97f3e3364b0c4490988abc13344ee70a574b887"],
            [1, token, 0, "aa201bd5272feac04a380c56b32a496d631b71bf5f54902f5394971bbf41fb9c91d987"],
            [2, market, 1, ""], [3, None, None, ""],
        ], [(800_000_000, 4), (400_000_000, 4)])

    def test_buyer_allocation(self):
        market = "3e0c28e1c7e0be1a1bf44773430559f68af6e778c719289a2e7a2864cc85eded"
        previous = "aa2017f61112fc6c5ca7fc6acaf63e15c678c853a40acb9bd5562a970d304c94a71087"
        token = "23936da78a8e2a0cb89e236f749186921db873ecf2da30aa88df84c93aa13b88"
        self.check_launch("15c89398", 0, market, previous, [
            [0, market, 0, ""],
            [1, token, 0, "aa2050a31ef7fd2e8cb94d84bcfcce2e6ebdecba45fffc747449c1aa618eb4dab0f687"],
            [2, token, 0, "aa204e147a25cbbbec1b57f6bed2f8e1509f1b4bf18222f153215eb773c357ea185387"],
            [3, None, None, ""],
        ], [(9_961_900, 4), (38_100, 0)])

    def test_second_covenant(self):
        market = "14ccc03c1866ba8ccf8424f1dfa093bba67b191ed005d7849c32922ef02bdd1f"
        previous = "aa20646434f98b61441b1acfb8b4fa7be0cb8ec9dd489a1722213a7db4261377f9e387"
        token = "9932945b8e513753ce1cb07e1745c1c9b81361abf4145ec7322cd7d9ab773dc2"
        reserve = "c74af452411759b3204f30d45698196de8210141fc46f971f7de7512bb7e8b41"
        self.check_launch("79fdfb9d", 0, market, previous, [
            [0, token, 0, "aa20b252fd220b46c341011c13c8f0617f0626727cd782e99642783936ad6fb9070887"],
            [1, token, 0, "aa202f17cac397575a8bc8419d68c7265938f07770fd221d130159d34a7bbff6849387"],
            [2, token, 0, "aa201e2f94e10892c454bebe7713a27b21311ee9407dddfbfbf9c2ec95e5f09ce71787"],
            [3, market, 0, ""], [4, reserve, 1, ""], [5, None, None, ""], [6, None, None, ""],
        ], [(960_559_897, 4), (29_440_103, 0), (10_000_000, 4)])


if __name__ == "__main__":
    unittest.main()
