import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from experiments import cli, common, datasets, live_reads, rebuild, report


def optimized_rows(saved, scope):
    """Test counters with the saved workload, using placeholder durations."""
    result = []
    for old in saved[scope]:
        if old["variant"] != "one-server":
            continue
        n = int(old["batches"])
        result.append(dict(old, variant="optimized", kem="aes-256-gcm", pir="dpf",
                           record_threads=96, read_mode="concurrent", s=8, t=0, row_bytes=8192,
                           aux_rows=56, wave_rounds_per_batch=4, write_rounds=4*n, probes=348*n,
                           read_down_bytes=589824*n, setup_rounds=10824, setup_control_bytes=4243008,
                           setup_owner_bytes=1377408120, control_bytes=1568*n, owner_bytes=509020*n,
                           physical_initial=83886, physical_final=83886+31*n, setup_peak=2,
                           exhausted_peak=0, buffer_peak=1, setup_s=5 if old["epoch"] == "0" else 9,
                           write_s=1, read_s=2))
    return result


class Rebuild(unittest.TestCase):
    def setUp(self):
        self.spec = datasets.DATASETS["sample"]
        self.saved = rebuild.baselines(self.spec)

    def test_preview(self):
        text = io.StringIO()
        with patch.object(common, "build") as build, patch.object(datasets, "check_trace") as check, \
                patch.object(rebuild, "baselines") as saved, redirect_stdout(text):
            cli.main(["rebuild", "--dry-run"])
            build.assert_not_called()
            check.assert_not_called()
            saved.assert_not_called()
        for phrase in ("10,514 batches", "11,437 optimized batches only", "11 rebuilds", "83,886", "96 workers"):
            self.assertIn(phrase, text.getvalue())

    def test_saved_prefix_and_full_replay(self):
        def execute(cmd, out, stem):
            self.assertEqual(cmd[cmd.index("--variant")+1], "optimized")
            self.assertEqual(cmd[cmd.index("--matched-batches")+1], "10514")
            self.assertEqual(cmd[cmd.index("--batches")+1], "0")
            self.assertNotIn("--naive-batches", cmd)
            common.write_summary(out, optimized_rows(self.saved, "matched"), "matched.csv")
            return 1.0, optimized_rows(self.saved, "full")

        with tempfile.TemporaryDirectory() as folder, patch.dict("os.environ", OUT_ROOT=folder), \
                patch.object(datasets, "check_trace", return_value={"sha256": self.spec.digest}), \
                patch.object(common, "build", return_value="binary") as build, \
                patch.object(common, "execute", side_effect=execute) as run, \
                patch.object(live_reads, "verify") as verify, patch.object(report, "reads", return_value=[]), \
                redirect_stdout(io.StringIO()):
            cli.main(["rebuild", "--threads", "96"])
            root, = Path(folder).resolve().glob("enwiki-rebuild-*")
            run.assert_called_once()
            build.assert_called_once_with(root, class_group=False)
            verify.assert_called_once()
            text = report.render([root])
            self.assertIn("naive | saved | 10514", text)
            self.assertIn("one-server | saved | 11437", text)
            self.assertNotIn("naive | saved | 11437", text)
            self.assertIn("optimized | new | 11437", text)
            for number in ("3457.959", "109.986", "110.305", "91.02", "48.80", "14.29", "14.41"):
                self.assertIn(number, text)
            self.assertEqual(json.loads((root/"rebuild/baselines.json").read_text()), self.saved)

    def test_amortization(self):
        full = optimized_rows(self.saved, "full")
        opt, one = rebuild.compare(full, self.saved, self.spec, 96, "full")
        self.assertEqual((opt["initial_s"], opt["rebuilds"], opt["rebuild_s"]), (5, 11, 99))
        self.assertEqual(opt["write_with_rebuild_ms"], 111000/11437)
        self.assertEqual(opt["total_s"], 140)
        self.assertEqual(opt["rebuild_rounds"], 119064)
        self.assertEqual(one["source"], "saved")
        prefix = optimized_rows(self.saved, "matched")
        naive, opt, one = rebuild.compare(prefix, self.saved, self.spec, 96, "matched")
        self.assertEqual([r["rebuilds"] for r in (naive, opt, one)], [10, 10, 10])
        self.assertEqual(opt["rebuild_rounds"], 108240)

    def test_reject_bad_replays(self):
        for key, bad in (("variant", "waves"), ("write_rounds", 14000), ("setup_rounds", 0),
                         ("setup_peak", 57), ("checked", 1), ("initial", 0), ("read_s", "nan"),
                         ("physical_final", 83886), ("read_down_bytes", 0), ("setup_owner_bytes", 0)):
            rows = optimized_rows(self.saved, "matched")
            rows[4][key] = bad
            with self.subTest(key=key), self.assertRaises(ValueError):
                rebuild.compare(rows, self.saved, self.spec, 96, "matched")
        rows = optimized_rows(self.saved, "matched")
        rows[-1]["writes"] = int(rows[-1]["writes"]) - 1
        rows[-1]["live"] = int(rows[-1]["live"]) - 1
        with self.assertRaises(ValueError):
            rebuild.compare(rows, self.saved, self.spec, 96, "matched")

    def test_policy_replay(self):
        # Use the real baseline traffic and workload, with placeholder
        # execution metadata for the two newly timed one-server policies.
        rows = optimized_rows(self.saved, "full")
        for old in self.saved["full"]:
            n = int(old["batches"])
            reuse = dict(old, record_threads=96, read_mode="frodo", probes=21*31*n)
            rows.append(reuse)
            rows.append(dict(reuse, variant="one-keep", physical_initial=83886,
                             physical_final=83886+31*n, setup_peak=1, buffer_peak=2))

        def run():
            return rebuild.summarize(rows, self.spec, 96, "full", rebuild.POLICIES, policies=True)
        reuse, keep, opt = run()
        self.assertEqual(keep["rebuild_wire_bytes"], reuse["rebuild_wire_bytes"])
        self.assertEqual(keep["buffer_peak"], 2)
        self.assertTrue(all(r["source"] == "new" for r in (reuse, keep, opt)))
        for k in ("physical_final", "setup_peak", "record_threads", "hint_delta_bytes", "checked"):
            before = rows[-1][k]
            rows[-1][k] = 17 if k == "setup_peak" else 0
            with self.subTest(key=k), self.assertRaises(ValueError):
                run()
            rows[-1][k] = before

    def test_compare_policies_does_not_reuse_timings(self):
        with patch.object(rebuild, "baselines") as saved, redirect_stdout(io.StringIO()), \
                patch.object(datasets, "check_trace", side_effect=ValueError("no trace")), \
                patch("sys.stderr", new=io.StringIO()):
            with self.assertRaises(SystemExit):
                cli.main(["rebuild", "--compare-policies"])
            saved.assert_not_called()
            with self.assertRaises(SystemExit):
                cli.main(["rebuild", "--compare-policies", "--full"])

    def test_reject_wrong_history(self):
        with patch.object(rebuild, "BASELINES") as path:
            path.read_text.return_value = json.dumps(dict(self.saved, sample_sha256="unrelated"))
            with self.assertRaises(ValueError):
                rebuild.baselines(self.spec)


if __name__ == "__main__":
    unittest.main()
