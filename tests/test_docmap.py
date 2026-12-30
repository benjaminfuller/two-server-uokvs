import csv
import io
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from experiments import cli, datasets, docmap as dm


def sample_rows():
    rows = []
    for mode in dm.MODES:
        rows.append(dict(docs="100", trial="0", keyword="x", matches="101", document_bytes="100000",
                         rows="125", db_rows="1000", threads="96", mode=mode, buckets="64", replicas="3",
                         row_bytes="1064", passes="2", keys="128", rows_scanned="6000", up_bytes="17792",
                         down_bytes="272384", wall_ms="7", cpu_ms="90", server_a_ms="3", server_b_ms="3",
                         server_wall_ms="6", prep_ms="0", checked="125"))
    return rows


class DocMapTest(unittest.TestCase):
    def summary(self, rows):
        return dm.summarize("sample", rows, [100], 1, 96, 64, False)

    def test_validates_matched_results(self):
        self.assertEqual(self.summary(sample_rows())[0]["exact_matches"], 0)
        rows = sample_rows()
        for invalid in (rows[:-1], rows+rows[:1]):
            with self.assertRaises(ValueError):
                self.summary(invalid)
        for k, value in (("mode", "serial"), ("down_bytes", "1"), ("rows_scanned", "3000"),
                         ("passes", "0"), ("server_wall_ms", "nan"), ("checked", "124")):
            with self.subTest(field=k), self.assertRaises(ValueError):
                self.summary(rows[:-1] + [dict(rows[-1], **{k: value})])

    def test_wait_for_full_summary(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / "full"
            folder.mkdir()
            (folder / "run.json").write_text("{}")
            def finish(_):
                (folder / "summary.csv").write_text("dataset,variant,mode,queries\n" +
                    "".join(f"full,waves,{m},100\n" for m in dm.MODES))
            with patch.object(dm.time, "sleep", side_effect=finish) as sleep:
                dm.wait_for_reads(Path(tmp))
                sleep.assert_called_once()

    def test_both_jobs(self):
        calls = []
        def execute(cmd, out, stem):
            self.assertEqual(cmd[1], "doc-reads")
            self.assertEqual(stem, "queries")
            calls.append(dict(zip(cmd[2::2], cmd[3::2])))
            if out.name == "full":
                self.assertTrue((out.parent / "sample/summary.csv").exists())
            return 1, sample_rows()
        with tempfile.TemporaryDirectory() as tmp, patch.dict("os.environ", OUT_ROOT=tmp), \
                patch("sys.argv", ["run.py", "docmap", "--sizes", "100", "--queries", "1", "--buckets", "64"]), \
                patch.object(datasets, "check_trace", return_value={}), patch.object(cli.os, "chdir"), \
                patch.object(dm.bench, "build", return_value="binary") as build, \
                patch.object(dm.bench, "execute", side_effect=execute), redirect_stdout(io.StringIO()):
            cli.main()
            build.assert_called_once()
            self.assertEqual([c["--expected-docs"] for c in calls], ["63845", "6461802"])
            self.assertEqual([c["--expected-events"] for c in calls], ["8392595", "875912749"])
            self.assertEqual([c["--doc-spare"] for c in calls], ["32", "0.2"])
            self.assertEqual([c["--val-every"] for c in calls], ["1000000", "10000000"])
            with next(Path(tmp).glob("enwiki-docmap-*/summary.csv")).open() as f:
                self.assertEqual([r["dataset"] for r in csv.DictReader(f)], ["sample", "full"])
