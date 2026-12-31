"""Compare static ValMap reads on the cached December 2026 English Wikipedia traces."""
import json
import math
from statistics import fmean, median
import time

from . import common as bench
from .latency import DEFAULT
from .common import MODES, write_summary

TIMES = ("wall_ms", "cpu_ms", "server_a_ms", "server_b_ms", "server_wall_ms",
         "critical_est_ms", "reader_key_ms", "open_ms", "kem_work_ms", "other_ms")


def summarize(rows, variants, mu, live, threads, queries):
    groups = {(v, m): {} for v in variants
              for m in (("frodo",) if v == "one-server" else MODES)}
    draws = {}
    for row in rows:
        v, m = row["variant"], row["mode"]
        q = int(row["query"])
        slot = int(row["base_index"])
        if ((v, m) not in groups or q in groups[v, m] or not 0 <= q < queries
                or not 0 <= slot < live or draws.setdefault(q, slot) != slot):
            raise ValueError(f"unexpected or unmatched query {v}/{m}/{q}")
        one = v == "one-server"
        expected = dict(mu=mu, live=live, threads=threads, payload_bytes=8157,
                        row_bytes=8192 if one else 11456, rounds=1, checked=1,
                        aux_rows={"one-server": 16, "waves": 56, "naive": 96}[v],
                        up_bytes=16 * mu if one else 16 * (17 + 18 * (mu.bit_length() - 1)),
                        down_bytes={"one-server": 247584, "waves": 824832, "naive": 1283072}[v])
        for k, value in expected.items():
            if int(row[k]) != value:
                raise ValueError(f"{v}/{m}/{q} {k} expected {value}, got {row[k]}")
        for k in (*TIMES, "setup_s"):
            if not math.isfinite(float(row[k])) or float(row[k]) < 0:
                raise ValueError(f"invalid {k} in {v}/{m}/{q}")
        groups[v, m][q] = row
    result = []
    for (v, m), group in groups.items():
        if len(group) != queries:
            raise ValueError(f"incomplete {v}/{m}, found {len(group)} of {queries}")
        wall = sorted(float(r["wall_ms"]) for r in group.values())
        stats = {k: fmean(float(r[k]) for r in group.values()) for k in TIMES}
        result.append(dict(variant=v, mode=m, queries=queries, p50_ms=median(wall),
                           p95_ms=wall[math.ceil(0.95 * queries) - 1], **stats,
                           **{k: group[0][k] for k in ("setup_s", "mu", "live", "threads",
                                                      "row_bytes", "aux_rows", "up_bytes", "down_bytes")}))
    return result


def wait_for_replay(directory):
    # The scale runner atomically publishes summary.json only after checking
    # the completed prefix. An unchanged log or an empty epoch CSV isn't enough.
    report = directory / "summary.json"
    if not (directory / "command.json").is_file():
        raise ValueError(f"expected the continuous run directory at {directory}")
    deadline = time.monotonic() + 25 * 3600
    print(f"Waiting for {report}", flush=True)
    while not report.is_file():
        if time.monotonic() >= deadline:
            raise ValueError("no completion report after 25 hours, reads were not started")
        time.sleep(30)
    result = json.loads(report.read_text())
    if result.get("status") not in ("timed-prefix", "complete-history") or not result.get("batches", 0) > 0:
        raise ValueError(f"no successful verified prefix in {report}")
    print(f"Continuous run finished with {result['batches']:,} verified batches", flush=True)


def read_command(binary, spec, trace, out, threads, queries, warmup, variant):
    return [str(binary), "read-only", "--trace", str(trace), "--mu", str(spec.mu),
            "--expected-live", str(spec.live), "--expected-events", str(spec.events),
            "--doc-spare", spec.spare, "--val-every", str(spec.period),
            "--threads", str(threads), "--queries", str(queries), "--warmup", str(warmup),
            "--variant", variant, "--kem", "class-group", "--bytes", "8157",
            "--seed", "1", "--out", str(out / "queries.csv")]


def layout(dataset, variant):
    return variant or ("waves" if dataset == "full" else "all")


def run(binary, spec, trace, source, out, args):
    out.mkdir()
    threads, queries, warmup = args.threads, args.valmap_queries, args.warmup
    variant = layout(spec.name, args.variant)
    cmd = read_command(binary, spec, trace, out, threads, queries, warmup, variant)
    info = dict(dataset=spec.name, **source, command=cmd)
    (out / "run.json").write_text(json.dumps(info, indent=2) + "\n")
    elapsed, rows = bench.execute(cmd, out, "queries")
    variants = ("one-server", "waves", "naive") if variant == "all" else (variant,)
    summary = [dict(dataset=spec.name, **r) for r in
               summarize(rows, variants, spec.mu, spec.live, threads, queries)]
    write_summary(out, summary, network=getattr(args, "network", DEFAULT))
    print(f"Verified {len(rows)} {spec.name} reads in {elapsed:.1f}s including setup and warmups")
    print("Mean milliseconds except p95. Server is elapsed time for the entire server phase.")
    print("layout     mode            wall       p95    server       key      open       CPU")
    for r in summary:
        print(f"{r['variant']:10} {r['mode']:10}" + "".join(
            f"{r[k]:10.2f}" for k in ("wall_ms", "p95_ms", "server_wall_ms", "reader_key_ms", "open_ms", "cpu_ms")))
    print(out / "summary.csv", flush=True)
    return summary
