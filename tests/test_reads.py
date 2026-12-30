import csv
import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from experiments import cli, datasets, valmap as reads


class ReadTest(unittest.TestCase):
    def setUp(self):
        self.rows = []
        for v, row_bytes, aux, up, down in (
                ("one-server", 8192, 16, 4194304, 247584),
                ("waves", 11456, 56, 5456, 824832),
                ("naive", 11456, 96, 5456, 1283072)):
            for m in (("frodo",) if v == "one-server" else reads.MODES):
                for q in range(3):
                    row = dict(variant=v, mode=m, query=q, base_index=12 + q,
                               mu=262144, live=74677, threads=96, checked=1, rounds=1,
                               payload_bytes=8157, row_bytes=row_bytes, aux_rows=aux,
                               up_bytes=up, down_bytes=down, setup_s=100)
                    row.update(dict.fromkeys(reads.TIMES, 0))
                    row["wall_ms"] = [20, 10, 60][q]
                    self.rows.append({k: str(value) for k, value in row.items()})

    def summary(self, rows):
        return reads.summarize(rows, reads.bench.VARIANTS, 262144, 74677, 96, 3)

    def test_scale_wire_sizes_and_summary(self):
        report = self.summary(self.rows[::-1])
        self.assertEqual(len(report), 3)
        for r in report:
            self.assertEqual((r["wall_ms"], r["p50_ms"], r["p95_ms"]), (30, 20, 60))

    def test_incomplete_or_mismatched_data_rejected(self):
        for rows in [self.rows[:-1], self.rows + [self.rows[0]]]:
            with self.assertRaises(ValueError):
                self.summary(rows)
        for k, bad in (("mode", "serial"), ("base_index", "17"), ("rounds", "2"), ("checked", "0"),
                       ("up_bytes", "0"), ("down_bytes", "0"), ("cpu_ms", "nan")):
            with self.subTest(field=k), self.assertRaises(ValueError):
                self.summary(self.rows[:-1] + [dict(self.rows[-1], **{k: bad})])

    def test_wrong_sample_stops_before_build(self):
        with patch("sys.argv", ["run.py", "valmap", "--trace", __file__]), \
                patch.object(reads.bench, "build") as build, \
                contextlib.redirect_stderr(io.StringIO()) as log, \
                contextlib.redirect_stdout(io.StringIO()), self.assertRaises(SystemExit):
            cli.main()
        self.assertIn("unexpected trace SHA256", log.getvalue())
        build.assert_not_called()

    def test_full_wire_sizes_and_base(self):
        spec = datasets.DATASETS["full"]
        rows = [r for r in self.rows if r["variant"] == "waves"]
        for r in rows:
            r.update(mu="8388608", live="2939378", up_bytes="6896")
        report = reads.summarize(rows, ["waves"], spec.mu, spec.live, 96, 3)
        self.assertEqual(len(report), 1)
        self.assertTrue(all(r["down_bytes"] == "824832" for r in report))

    def test_full_checks_header_and_size(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace = Path(tmp) / "trace.tsv"
            source = datasets.FULL_HEADER + b"\n"
            trace.write_bytes(source)
            full = datasets.DATASETS["full"]
            with self.assertRaises(ValueError):
                datasets.check_trace(full, trace)
            with patch.object(datasets, "FULL_BYTES", len(source)):
                self.assertEqual(datasets.check_trace(full, trace)["size"], len(source))
                trace.write_bytes(source.replace(b"2026", b"2025"))
                with self.assertRaises(ValueError):
                    datasets.check_trace(full, trace)

    def test_wait_requires_a_verified_prefix(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            (directory / "command.json").write_text("[]")
            report = directory / "summary.json"
            def finish(_):
                report.write_text(json.dumps(dict(status="timed-prefix", batches=1024)))
            with patch.object(reads.time, "sleep", side_effect=finish) as sleep:
                reads.wait_for_replay(directory)
                sleep.assert_called_once()
            for status, batches in (("error", 5), ("timed-prefix", 0)):
                report.write_text(json.dumps(dict(status=status, batches=batches)))
                with self.assertRaises(ValueError):
                    reads.wait_for_replay(directory)

    def test_both_builds_once_and_preserves_sample_summary(self):
        calls = []
        def execute(cmd, out, stem):
            flags = dict(zip(cmd[2::2], cmd[3::2]))
            self.assertEqual(cmd[1], "read-only")
            self.assertEqual(stem, "queries")
            calls.append(flags)
            if out.name == "sample":
                return 1, self.rows
            self.assertTrue((out.parent / "sample/summary.csv").exists())
            rows = [dict(r, mu="8388608", live="2939378", up_bytes="6896")
                    for r in self.rows if r["variant"] == "waves"]
            return 2, rows
        with tempfile.TemporaryDirectory() as tmp, patch.dict("os.environ", OUT_ROOT=tmp), \
                patch("sys.argv", ["run.py", "valmap", "--dataset", "both", "--queries", "3"]), \
                patch.object(datasets, "check_trace", return_value={}), \
                patch.object(reads.bench, "build", return_value="binary") as build, \
                patch.object(reads.bench, "execute", side_effect=execute), \
                patch.object(cli.os, "chdir"), contextlib.redirect_stdout(io.StringIO()):
            for r in self.rows:
                r["server_wall_ms"] = "1"
            cli.main()
            build.assert_called_once()
            self.assertEqual([c["--variant"] for c in calls], ["all", "waves"])
            self.assertEqual([c["--val-every"] for c in calls], ["1000000", "10000000"])
            self.assertEqual([c["--doc-spare"] for c in calls], ["32", "0.2"])
            self.assertEqual([c["--expected-events"] for c in calls], ["8392595", "875912749"])
            report = next(Path(tmp).glob("enwiki-reads-*/summary.csv"))
            with report.open() as f:
                rows = list(csv.DictReader(f))
            self.assertEqual([r["dataset"] for r in rows], ["sample"]*3 + ["full"])
