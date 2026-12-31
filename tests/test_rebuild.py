import io
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from experiments import cli, common, datasets, rebuild, report


def rows_for_fixture():
    rows = []
    for i in range(2):
        for name in rebuild.VARIANTS:
            r = dict(variant=name, status="ok", epoch=i, seed=1 ^ (i << 32), initial=2354,
                     mu=8192, batches=2, slots=62, writes=62, kills=44, live=2372, checked=2,
                     read_rounds=2, setup_s=(5, 9)[i], write_s=1, read_s=2,
                     read_mode="frodo" if name == "one-server" else "concurrent",
                     payload_bytes=8157, record_threads=8, write_rounds=15764,
                     kem="class-group" if name == "naive" else "none")
            if name == "optimized":
                r.update(kem="aes-256-gcm", s=8, t=0, row_bytes=8192, aux_rows=56,
                         wave_rounds_per_batch=4, write_rounds=8, probes=696, read_down_bytes=1179648,
                         setup_rounds=336, setup_control_bytes=95424, setup_owner_bytes=42731640,
                         control_bytes=2272, owner_bytes=1017420, physical_initial=2604, physical_final=2666,
                         setup_peak=2, exhausted_peak=0, buffer_peak=1)
            if name == "one-server":
                r.update(write_rounds=0)
            rows.append(r)
    return rows


class Rebuild(unittest.TestCase):
    def test_preview(self):
        text = io.StringIO()
        with patch.object(common, "build") as build, patch.object(datasets, "check_trace") as check, redirect_stdout(text):
            cli.main(["rebuild", "--dry-run", "--naive-batches", "500"])
            build.assert_not_called()
            check.assert_not_called()
        for phrase in ("500 naive", "11,437 optimized", "11 rebuilds", "83,886", "96 workers"):
            self.assertIn(phrase, text.getvalue())

    def test_amortization_and_report(self):
        rows = rebuild.summarize(rows_for_fixture(), datasets.DATASETS["smoke"], 8, 4, True)
        opt = next(r for r in rows if r["variant"] == "optimized")
        self.assertEqual((opt["initial_s"], opt["rebuilds"], opt["rebuild_s"]), (5, 1, 9))
        self.assertEqual((opt["write_ms"], opt["write_with_rebuild_ms"], opt["total_s"]), (500, 2750, 20))
        self.assertEqual((opt["rebuild_rounds"], opt["amortized_rounds"]), (336, 88))
        with tempfile.TemporaryDirectory() as folder:
            out = Path(folder)
            common.write_summary(out, rows, "rebuild-summary.csv")
            common.save(out/"manifest.json", dict(completed=["rebuild"], stages=["rebuild"], threads=8))
            with patch.object(report, "reads", return_value=[]):
                self.assertIn("88.00 per batch", report.render([out]))

    def test_reject_bad_replays(self):
        for key, bad in (("variant", "waves"), ("write_rounds", 28), ("setup_rounds", 0),
                         ("setup_peak", 57), ("checked", 1), ("initial", 0), ("read_s", "nan"),
                         ("physical_final", 2604), ("read_down_bytes", 0), ("setup_owner_bytes", 0)):
            rows = rows_for_fixture()
            rows[4][key] = bad
            with self.subTest(key=key), self.assertRaises(ValueError):
                rebuild.summarize(rows, datasets.DATASETS["smoke"], 8, 4, True)

    def test_walk_cap_at_boundary(self):
        rows = [r for r in rows_for_fixture() if not (r["epoch"] and r["variant"] == "naive")]
        measured = rebuild.summarize(rows, datasets.DATASETS["smoke"], 8, 2, False)
        self.assertEqual([r["rebuilds"] for r in measured], [0, 1, 1])
        with self.assertRaises(ValueError):
            rebuild.summarize(rows, datasets.DATASETS["smoke"], 8, 2, True)


if __name__ == "__main__":
    unittest.main()
