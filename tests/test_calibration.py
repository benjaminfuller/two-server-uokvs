import hashlib
from io import BytesIO
import json
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT), str(ROOT / "samples")]
from experiments import calibration, subset
import extend_enwiki


class LargeRun(unittest.TestCase):
    def setUp(self):
        self.spec = {"epochs": [
            dict(batches=10, naive_prefix=10, batch_s={"waves": 1, "one-server": 1, "naive": 3}),
            dict(batches=8, naive_prefix=8, batch_s={"waves": 2, "one-server": 1, "naive": 5}),
        ]}

    def test_only_walk_is_shortened(self):
        # 10 s fixed, 44 s for the complete waves and one-server runs.
        self.assertIsNone(calibration.allocate(self.spec, 10, 56)["batches"])
        for budget, count in [(57, 1), (88, 10), (89, 11), (124, 18), (500, 18)]:
            plan = calibration.allocate(self.spec, 10, budget)
            self.assertEqual(plan["batches"], {"naive": count, "waves": 18, "one-server": 18})
            self.assertLessEqual(plan["projected_s"], budget)
        self.assertEqual(calibration.allocate(self.spec, 10, 200, 6)["matched_batches"], 6)

    def test_never_skip_failed_walk_batch(self):
        self.spec["epochs"][0]["naive_prefix"] = 7
        self.assertEqual(calibration.allocate(self.spec, 10, 1000)["matched_batches"], 7)
        self.spec["epochs"][0]["naive_prefix"] = 0
        self.assertIsNone(calibration.allocate(self.spec, 10, 1000)["batches"])

    def test_manifest_has_disjoint_ranges_and_pins_existing_base(self):
        recipe = json.loads(subset.MANIFEST.read_text())
        base = json.loads((ROOT / "samples" / "enwiki-parallel.json").read_text())
        self.assertEqual(recipe["articles"], 30000)
        self.assertEqual(recipe["snapshot"], base["snapshot"])
        self.assertEqual(recipe["base_sha256"], base["samples"][-1]["sha256"])
        ranges = sorted((s["first"], s["last"]) for s in recipe["sources"] + base["sources"])
        for a, b in zip(ranges, ranges[1:]):
            self.assertLess(a[1], b[0])

    def test_whole_history_and_final_state(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "range.tsv"
            history = b"1\tins\t8\t0\t3\tapple\t\n2\tdel\t8\t0\t0\t\t\n3\tins\t8\t0\t3\tpear\t\n"
            p.write_bytes(history + b"1\tins\t9\t0\t3\tcat\t\n2\tdel\t9\t0\t0\t\t\n")
            out = BytesIO()
            self.assertEqual(extend_enwiki.append_range(p, out, 2), 1)
            self.assertEqual(out.getvalue(), history)
            second = b"1\tins\t10\t0\t3\tdog\t\n"
            p.write_bytes(history + second)
            out = BytesIO()
            self.assertEqual(extend_enwiki.append_range(p, out, 1), 1)
            winner = min((8, 10), key=lambda i: hashlib.sha256(f"enwiki/{i}".encode()).digest())
            self.assertEqual(out.getvalue(), history if winner == 8 else second)


if __name__ == "__main__":
    unittest.main()
