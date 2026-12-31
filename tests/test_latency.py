import io
import json
import subprocess
import tempfile
import unittest
from contextlib import redirect_stdout
from dataclasses import replace
from pathlib import Path
from unittest.mock import patch

from experiments import cli, common, datasets, latency, rebuild, report


class Latency(unittest.TestCase):
    def test_read_and_amortized_write(self):
        net = latency.Network(2, 8)
        self.assertEqual(net.read(dict(wall_ms=3, passes=2, up_bytes=200000, down_bytes=800000)), 8)
        r = dict(batches=2, write_rounds=8, write_ms=1, write_wire_bytes=2000000, read_ms=2,
                 read_wire_bytes=1000000, rebuild_s=.004, rebuilds=1,
                 rebuild_rounds=12, rebuild_wire_bytes=2000000)
        self.assertEqual(net.estimates(r), dict(estimated_write_ms=8, estimated_read_ms=4.5,
                                                estimated_write_with_rebuild_ms=18))
        r.update(write_rounds=0, rebuilds=0, rebuild_s=0, rebuild_rounds="", rebuild_wire_bytes=0)
        self.assertEqual(net.estimates(r)["estimated_write_with_rebuild_ms"], 4)

    def test_invalid_inputs(self):
        for rtt, gbps in [(-1, 1), (1, 0), (float("nan"), 10), (0, float("inf"))]:
            with self.assertRaises(ValueError):
                latency.Network(rtt, gbps)

    def test_report_can_reprice_saved_measurements(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            rows = [dict(dataset="full", mode="concurrent", docs=100, queries=5, passes=2,
                         up_bytes=200000, down_bytes=800000, wall_ms=3, server_wall_ms=1)]
            net = latency.Network(2, 8)
            common.write_summary(root, rows, network=net)
            report.publish(root, net)
            self.assertIn("0.8000 | 8.00", report.render([root]))
            self.assertIn("0.8000 | 10.00", report.render([root], latency.Network(3, 8)))
            self.assertEqual(report.render([root]), (root/"report.md").read_text())


class FullReplay(unittest.TestCase):
    def test_full_plans(self):
        for flag, term, mu in [(["--hours", "24"], "24 hours", 1 << 23),
                               (["--until-end"], "through the end", 1 << 24)]:
            output = io.StringIO()
            with redirect_stdout(output), patch.object(common, "build") as build:
                cli.main(["rebuild", "--full", "--dry-run", *flag])
                build.assert_not_called()
            self.assertIn(term, output.getvalue())
            self.assertIn(f"{mu:,} buckets", output.getvalue())
            self.assertNotIn("one-server", output.getvalue())
            s = replace(datasets.DATASETS["full"], mu=mu)
            _, b, interval, capacity = rebuild.schedule(s)
            self.assertEqual(b*interval, 10000000)
            self.assertEqual(capacity%31, 0)
            self.assertTrue(s.live <= capacity <= mu*45//100 - interval*31)
            self.assertFalse(rebuild.baselines(s)["matched"])

    def test_full_command_and_timeout(self):
        with tempfile.TemporaryDirectory() as tmp:
            raw = Path(tmp)
            spec = datasets.DATASETS["full"]
            args = cli.parser().parse_args(["rebuild", "--full"])
            args.docmap_queries, args.buckets, args.sizes = 5, 4096, [1, 10, 100, 1000]
            cmd = rebuild.command("binary", "full.tsv", spec, raw, args)
            self.assertEqual(cmd[cmd.index("--variant")+1], "optimized")
            self.assertNotIn("--matched-out", cmd)
            self.assertIn("--optimized-progress", cmd)
            self.assertEqual(cmd[cmd.index("--batches")+1], "0")
            self.assertEqual(cmd[cmd.index("--val-every")+1], "10000000")
            self.assertEqual(cmd[cmd.index("--doc-spare")+1], "0.2")
            header = "variant,status,epoch,batches,checked,read_rounds,write_rounds,read_mode,writes,kills,write_s,read_s\n"
            first = "optimized,ok,0,1,1,1,4,concurrent,1,0,1,1\n"
            last = "optimized,ok,0,2,2,2,8,concurrent,2,1,2,2\n"
            next_epoch = "optimized,ok,1,1,1,1,4,concurrent,1,0,1,1\n"
            (raw/"comparison.csv").write_text(header+last)
            path = raw/"verified.csv"
            path.write_text(header+first+last+next_epoch+"optimized,ok,1,2,")
            with patch.object(subprocess, "run", side_effect=subprocess.TimeoutExpired(cmd, 10)):
                _, epochs, status = rebuild.continuous(cmd, raw, 10, 2)
            self.assertEqual(status, "timed-prefix")
            self.assertEqual([r["batches"] for r in epochs], ["2", "1"])
            with self.assertRaises(ValueError):
                rebuild.verified_epochs(path, False, 2)
            for invalid in [first+next_epoch, last, first+first, first+last.replace(",8,", ",28,")]:
                path.write_text(header+invalid)
                with self.assertRaises(ValueError):
                    rebuild.verified_epochs(path, True, 2)
