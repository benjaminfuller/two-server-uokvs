from contextlib import ExitStack, redirect_stderr, redirect_stdout
from argparse import Namespace
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from experiments import cli, common, datasets, docmap, live_reads, report, valmap, replay


class Workflow(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.output = io.StringIO()
        stack = ExitStack()
        self.addCleanup(stack.close)
        stack.enter_context(patch.dict("os.environ", OUT_ROOT=temp.name, TRACES=temp.name,
                                       ENWIKI_DATE=datasets.DATE))
        stack.enter_context(redirect_stdout(self.output))
        stack.enter_context(redirect_stderr(self.output))

    def test_preview_offline(self):
        with patch.object(datasets, "prepare") as prepare, patch.object(common, "build") as build, \
                patch.object(datasets, "check_trace") as check:
            cli.main(["paper", "--dry-run"])
            prepare.assert_not_called()
            build.assert_not_called()
            check.assert_not_called()
        self.assertEqual(list(self.root.iterdir()), [])
        text = self.output.getvalue()
        for item in ("Workers 96", "baseline", "continuous", "Parallel DocMap", "1, 10, 100, 1000"):
            self.assertIn(item, text)

    def test_reads_share_the_update_runs(self):
        def comparison(binary, trace, out, args):
            out.mkdir()
            self.assertEqual(trace.name, "one-percent.tsv")
            self.assertEqual(args.docmap_queries, 5)
            rows = ["variant,epoch,batches,writes,kills,live,checked,status,read_s,write_s"]
            rows.extend(f"{v},0,4,4,3,10,4,ok,3,6" for v in common.VARIANTS)
            (out / "matched.csv").write_text("\n".join(rows) + "\n")
            common.write_summary(out, [dict(dataset="sample", docs=100, mode="concurrent", queries=5,
                                            wall_ms=1, server_wall_ms=1, up_bytes=100, down_bytes=1024)],
                                 "docmap-summary.csv")

        with patch.object(datasets, "prepare", return_value=(None, None, {})), \
                patch.object(common, "build", return_value="binary") as build, \
                patch.object(replay, "compare", comparison), \
                patch.object(replay, "continuous", side_effect=RuntimeError("interrupted")), \
                patch.object(valmap, "run") as val, patch.object(docmap, "run") as doc:
            with self.assertRaisesRegex(RuntimeError, "interrupted"):
                cli.main(["paper"])
            build.assert_called_once()
            val.assert_not_called()
            doc.assert_not_called()
        out, = self.root.glob("paper-*")
        run = json.loads((out / "manifest.json").read_text())
        self.assertEqual(run["stages"], ["baseline", "continuous"])
        self.assertEqual(run["completed"], ["baseline"])
        self.assertIn("### DocMap", (out / "report.md").read_text())
        self.assertIn("Pending stages include continuous", report.render([out]))

    def test_docmap_checks_live_samples(self):
        args = Namespace(threads=4, sizes=[10], buckets=64, docmap_queries=2)
        header = ("trial,docs,batch,appends,rows,db_rows,passes,keys,mode,threads,buckets,matches,checked,"
                  "rows_scanned,up_bytes,down_bytes,wall_ms,server_wall_ms\n")
        first = "0,10,1,1000,12,100,1,64,concurrent,4,64,10,12,300,100,136192,1.4,0.9\n"
        second = "1,10,2,2000,12,101,1,64,concurrent,4,64,10,12,303,100,136192,1.4,0.9\n"
        path = self.root / "docmap.csv"
        for invalid in ("", first, second.replace("concurrent", "serial"),
                        second.replace("303", "300"), second.replace("2,2000", "1,1000")):
            path.write_text(header + first + invalid)
            with self.assertRaises(ValueError):
                live_reads.verify(self.root, "sample", args, 2)
        path.write_text(header + first + second)
        live_reads.verify(self.root, "sample", args, 2)
        self.assertIn("100.5", (self.root / "docmap-summary.csv").read_text())

    def test_matched_report_uses_weighted_means_and_checks_plan(self):
        rows = ["variant,epoch,batches,writes,kills,live,checked,status,read_s,write_s"]
        for variant in common.VARIANTS:
            rows.extend([f"{variant},0,3,4,3,10,3,ok,3,6", f"{variant},1,1,1,1,10,1,ok,2,4"])
        (self.root / "matched.csv").write_text("\n".join(rows) + "\n")
        self.assertIn("waves | 4 | 2500.00 | 1250.00", report.render([self.root]))
        common.save(self.root / "plan.json", dict(batches=dict.fromkeys(common.VARIANTS, 5)))
        with self.assertRaisesRegex(ValueError, "incomplete matched"):
            report.render([self.root])

    def test_raw_queries_do_not_constitute_results(self):
        full = self.root / "full"
        full.mkdir()
        (full / "queries.csv").write_text("dataset,mode\nfull,serial\n")
        self.assertIn("Incomplete full reads", report.render([self.root]))

    def test_invalid_stage_options_stop_before_import(self):
        with patch.object(datasets, "prepare") as prepare:
            for args in (["--sizes", "100,100"], ["--threads", "0"], ["--hours", "nan"],
                         ["--stages", "continuous", "continuous"], ["--stages", "docmap"]):
                with self.subTest(args=args), self.assertRaises(SystemExit):
                    cli.main(["paper", *args])
            prepare.assert_not_called()
