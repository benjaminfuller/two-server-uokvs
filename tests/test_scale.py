import csv
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
from argparse import Namespace

from experiments import datasets, replay as scale


class ScaleTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.path = self.root / 'events.tsv'

    def test_exact_final_live_sample_and_chronology(self):
        ids = sorted(range(201), key=lambda i: hashlib.sha256(f'enwiki/{i}'.encode()).digest())
        def line(t, op, i):
            return f'{t}\t{op}\t{i}\t0\t1\t\t\n'
        rows = [line(1, 'ins', i) for i in ids]
        rows += [line(2,'del',ids[0]), line(2,'del',ids[1]),
                 line(3,'ins',ids[1]), line(4,'edit',ids[2])]
        self.path.write_text('# header\n' + ''.join(rows))
        sample, meta = datasets.sample(self.path, self.root)
        self.assertEqual((meta['full_live'], meta['articles'], meta['events']), (200,2,5))
        expected = ''.join(rows[1:3]+rows[-3:])
        self.assertEqual(sample.read_text(), expected)
        sample.write_text('broken')
        self.assertEqual(datasets.sample(self.path, self.root)[0].read_text(), expected)
        self.path.write_text(''.join(reversed(rows)))
        with self.assertRaises(ValueError):
            datasets.sample(self.path, self.root)

    def test_bound(self):
        b = scale.placement_bound(1 << 20,75)
        self.assertEqual((b['exhausted_reserve'],b['sufficient_slots']), (7,54))
        for e in range(16,26):
            b = scale.placement_bound(1 << e)
            self.assertTrue(b['meets_target'])
            self.assertEqual(b['max_batches'], (1 << e)//31)
            self.assertEqual(b['max_live'], (1 << e)*45//100)

    def test_reuse_only_completed_ranges_without_overwriting(self):
        full = self.root / 'data-store' / 'enwiki-2026-12-01.tsv'
        old = self.root / 'traces' / (full.name + '.parts')
        dest = full.parent / (full.name + '.parts')
        old.mkdir(parents=True)
        dest.mkdir(parents=True)
        a, b = ('a'*64 + '.tsv', 'b'*64 + '.tsv')
        (old / a).write_bytes(b'complete')
        (old / b).write_bytes(b'old')
        (dest / b).write_bytes(b'new')
        (old / 'merged').write_bytes(b'partial')
        (old / 'temp').mkdir()
        with patch.object(scale.bench, 'ROOT', self.root):
            datasets.reuse_ranges(full)
            datasets.reuse_ranges(full)
        self.assertEqual({p.name for p in dest.iterdir()}, {a,b})
        self.assertEqual((dest / a).read_bytes(), b'complete')
        self.assertEqual((dest / b).read_bytes(), b'new')
        self.assertTrue((old / a).exists())

    def test_data_store(self):
        store = self.root / 'two-server-uokvs' / 'data-store'
        with patch.dict(os.environ, {'HOME': str(self.root)}, clear=True):
            self.assertEqual(datasets.history_root(), store.resolve())
            os.environ['TRACES'] = str(store / 'alternative')
            self.assertEqual(datasets.history_root(), store.resolve() / 'alternative')

    def log(self, path, batches):
        with path.open('w') as f:
            f.write('epoch,mu,initial,batch,live,writes,kills,checked,write_rounds,setup_peak,buffer_peak,exhausted_peak,mark_peak,setup_s,write_s,read_s,elapsed_s,read_mode,record_threads,read_server_wall_s\n')
            for n in batches:
                f.write(f'0,65536,12,{n},13,{n},{n-1},{n},{14*n},3,2,0,1,8,{n},0.3,17,concurrent,96,0.1\n')
            f.write('0,65536,12,3,13,')

    def test_reject_gap_and_empty(self):
        for batches in ([], [1,3], [1,1]):
            self.log(self.path, batches)
            with self.assertRaises(ValueError):
                scale.summarize(scale.progress_rows(self.path, True))

    def test_deadline_only_includes_verified_batches(self):
        def stop(cmd, **options):
            self.assertEqual(cmd[cmd.index('--variant')+1], 'waves')
            self.assertIn('--bounded-waves', cmd)
            self.assertEqual(options['timeout'], 86400)
            self.log(Path(cmd[cmd.index('--wave-progress')+1]), [1,2])
            Path(cmd[cmd.index('--doc-out')+1]).write_text(
                "trial,docs,batch,appends,rows,db_rows,passes,keys,mode,threads,buckets,matches,checked,"
                "rows_scanned,up_bytes,down_bytes,wall_ms,server_wall_ms\n"
                "0,1,1,1000,3,100,1,32,concurrent,96,32,1,3,300,100,68096,1.4,0.9\n")
            raise subprocess.TimeoutExpired(cmd, options['timeout'])
        run = self.root / 'continuous'
        with patch.object(scale.subprocess, 'run', side_effect=stop):
            scale.continuous('binary', self.path, run, Namespace(hours=24,threads=96,sizes=[1],docmap_queries=1,buckets=32))
        result = json.loads((run / 'summary.json').read_text())
        self.assertTrue((run/'docmap-summary.csv').exists())
        self.assertEqual(result['status'], 'timed-prefix')
        self.assertEqual((result['batches'],result['writes'],result['replacements']), (2,2,1))
        self.assertEqual(result['appends_in_completed_batches'], 2000)

    def test_real_errors_propagate(self):
        with patch.object(scale.subprocess, 'run', side_effect=subprocess.CalledProcessError(1,'evaluator')):
            with self.assertRaises(subprocess.CalledProcessError):
                scale.continuous('binary', self.path, self.root/'error', Namespace(hours=24,threads=96,sizes=[1],docmap_queries=1,buckets=32))
