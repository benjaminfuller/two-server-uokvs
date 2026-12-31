"""Benchmark compact DocMap retrieval on cached English Wikipedia histories."""
import csv
import json
import math
from statistics import fmean, median
import time

from . import common as bench
from .latency import DEFAULT
from .common import MODES, write_summary

BASE_DOCS = {"sample": 63845, "full": 6461802, "smoke": 62}


def wait_for_reads(directory):
    """Avoid overlapping the two large read-only tables on the same host."""
    if not (directory / "full/run.json").is_file():
        raise ValueError(f"expected a ValMap read result directory at {directory}")
    report = directory / "full/summary.csv"
    print(f"Waiting for {report}", flush=True)
    while True:
        if report.is_file():
            with report.open() as f:
                rows = list(csv.DictReader(f))
            if ("concurrent" in {r["mode"] for r in rows if r["dataset"] == "full" and
                 r["variant"] == "waves" and int(r["queries"]) > 0}):
                return
        time.sleep(30)


def summarize(dataset, rows, sizes, queries, threads, buckets, frodo):
    groups = {(d, m): {} for d in sizes for m in MODES + (("frodo",) if frodo else ())}
    cases, wire = {}, {}
    db_sizes = set()
    for row in rows:
        docs, trial, mode = int(row["docs"]), int(row["trial"]), row["mode"]
        key = docs, trial
        group = groups.get((docs, mode))
        one = mode == "frodo"
        if group is None or trial in group or not 0 <= trial < (1 if one else queries):
            raise ValueError(f"unexpected trial {docs}/{trial}/{mode}")
        group[trial] = row
        n, db, passes, keys = (int(row[k]) for k in ("rows", "db_rows", "passes", "keys"))
        db_sizes.add(db)
        if (len(db_sizes) > 1 or int(row["threads"]) != threads or not docs <= n <= db or
                int(row["checked"]) != n or int(row["matches"]) < docs or passes < 1 or
                int(row["rows_scanned"]) != db * passes * (1 if one else 3)):
            raise ValueError(f"invalid DocMap check {key}/{mode}")
        case = tuple(row[k] for k in ("keyword", "matches", "rows", "document_bytes"))
        if cases.setdefault(key, case) != case:
            raise ValueError(f"unmatched workload {key}")
        up, down = int(row["up_bytes"]), int(row["down_bytes"])
        if one:
            if (int(row["replicas"]) != 1 or int(row["row_bytes"]) != 1059 or
                    keys != n or passes != math.ceil(n / 32) or up != 4 * db * n or down <= 0):
                raise ValueError(f"unexpected FrodoPIR costs {key}")
        else:
            shape = (passes, keys, up, down)
            if (int(row["replicas"]) != 3 or int(row["row_bytes"]) != 1064 or
                    int(row["buckets"]) != buckets or not n <= keys <= buckets * passes or
                    keys % passes or up <= 0 or down != keys * 2 * 1064 or
                    wire.setdefault(key, shape) != shape):
                raise ValueError(f"unexpected DPF costs {key}/{mode}")
        for k, v in row.items():
            if k.endswith("_ms") and (not math.isfinite(float(v)) or float(v) < 0):
                raise ValueError(f"invalid timing {key}/{k}")
    result = []
    for (docs, mode), group in groups.items():
        if len(group) != (1 if mode == "frodo" else queries):
            raise ValueError(f"incomplete {dataset} group {docs}/{mode}")
        def values(k):
            return [float(r[k]) for r in group.values()]
        stats = {k: fmean(values(k)) for k in ("rows", "document_bytes", "passes", "rows_scanned",
                                              "up_bytes", "down_bytes", "wall_ms", "cpu_ms",
                                              "server_a_ms", "server_b_ms", "server_wall_ms", "prep_ms")}
        result.append(dict(dataset=dataset, docs=docs, mode=mode, queries=len(group),
                           exact_matches=sum(int(r["matches"]) == docs for r in group.values()),
                           db_rows=group[0]["db_rows"], threads=threads, buckets=group[0]["buckets"],
                           replicas=group[0]["replicas"], row_bytes=group[0]["row_bytes"],
                           max_passes=int(max(values("passes"))), median_ms=median(values("wall_ms")),
                           **stats))
    return result


def run(binary, spec, trace, metadata, out, args):
    dataset, sizes = spec.name, args.sizes
    frodo = args.frodo_sample and dataset != "full"
    cmd = [str(binary), "doc-reads", "--trace", str(trace), "--threads", str(args.threads),
           "--expected-events", str(spec.events), "--expected-docs", str(BASE_DOCS[dataset]),
           "--val-every", str(spec.period), "--doc-spare", spec.spare,
           "--sizes", ",".join(map(str, sizes)), "--queries", str(args.docmap_queries),
           "--buckets", str(args.buckets), "--out", str(out / "queries.csv")]
    if frodo:
        cmd.append("--frodo")
    out.mkdir()
    (out / "run.json").write_text(json.dumps(dict(dataset=dataset, command=cmd, **metadata), indent=2) + "\n")
    elapsed, rows = bench.execute(cmd, out, "queries")
    report = summarize(dataset, rows, sizes, args.docmap_queries, args.threads, args.buckets, frodo)
    write_summary(out, report, network=getattr(args, "network", DEFAULT))
    print(f"{dataset} verified {len(rows)} reads in {elapsed:.1f}s including setup")
    print(" docs  mode           rows   passes   wall ms  server ms    up MB  down MB")
    for r in report:
        print(f"{r['docs']:5}  {r['mode']:10} {r['rows']:7.1f} {r['passes']:8.2f}"
              f" {r['wall_ms']:9.2f} {r['server_wall_ms']:10.2f} "
              f"{r['up_bytes']/1e6:8.3f} {r['down_bytes']/1e6:8.3f}")
    print(out / "summary.csv", flush=True)
    return report
