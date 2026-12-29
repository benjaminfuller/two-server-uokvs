#!/usr/bin/env python3
"""Compare static ValMap reads on the cached December 2026 English Wikipedia traces."""
import argparse
import csv
from dataclasses import dataclass
import hashlib
import json
import math
import os
from pathlib import Path
from statistics import fmean, median
import time

import run_parallel as bench

SAMPLE = "de72fb7602baaf897510bab79891ae4b50b4da118d366c415d582dc9eff21786"
SMOKE = "04fd41752ee8fa942e187d939586aa701b05eb78f5ce52ff04664d35a59cc8d1"
MODES = ("serial", "isolated", "concurrent")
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


FULL_HEADER = (b"# enwiki 2026-12-01 mediawiki_content_history SHA256SUMS="
               b"3b2809f0579c3e0bfb8638f3192a67b003cb7ff6ac3334576a5defcb2068451d")
FULL_BYTES = 61_641_041_453


@dataclass(frozen=True)
class Dataset:
    name: str
    mu: int
    live: int
    events: int
    spare: str
    period: int
    digest: str = ""


DATASETS = {
    "sample": Dataset("sample", 262144, 74677, 8392595, "32", 1000000, SAMPLE),
    "full": Dataset("full", 8388608, 2939378, 875912749, "0.2", 10000000),
    "smoke": Dataset("smoke", 8192, 2354, 4901, "32", 1000000, SMOKE),
}


def check_trace(spec, trace):
    """Use the full run's source metadata. The Rust loader also checks event counts."""
    print(f"Checking {spec.name} input {trace}", flush=True)
    if not trace.is_file():
        raise ValueError(f"missing {spec.name} trace {trace}")
    size = trace.stat().st_size
    with trace.open("rb") as f:
        if spec.name == "full":
            if size != FULL_BYTES or f.readline(512).strip() != FULL_HEADER:
                raise ValueError(f"expected the original {FULL_BYTES:,}-byte December 2026 full trace")
            return dict(size=size, header=FULL_HEADER.decode())
        h = hashlib.sha256()
        for block in iter(lambda: f.read(4 << 20), b""):
            h.update(block)
    if h.hexdigest() != spec.digest:
        raise ValueError(f"unexpected trace SHA256 {h.hexdigest()}, expected {spec.digest}")
    return dict(size=size, sha256=spec.digest)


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


def write_summary(out, rows):
    with (out / "summary.csv").open("x", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=rows[0].keys())
        writer.writeheader()
        writer.writerows(rows)


def run_dataset(binary, spec, trace, source, out, threads, queries, warmup, variant):
    cmd = read_command(binary, spec, trace, out, threads, queries, warmup, variant)
    info = dict(dataset=spec.name, **source, command=cmd)
    (out / "run.json").write_text(json.dumps(info, indent=2) + "\n")
    elapsed, rows = bench.execute(cmd, out, "queries")
    variants = ("one-server", "waves", "naive") if variant == "all" else (variant,)
    summary = [dict(dataset=spec.name, **r) for r in
               summarize(rows, variants, spec.mu, spec.live, threads, queries)]
    write_summary(out, summary)
    print(f"Verified {len(rows)} {spec.name} reads in {elapsed:.1f}s including setup and warmups")
    print("Mean milliseconds except p95. Server is elapsed time for the entire server phase.")
    print("layout     mode            wall       p95    server       key      open       CPU")
    for r in summary:
        print(f"{r['variant']:10} {r['mode']:10}" + "".join(
            f"{r[k]:10.2f}" for k in ("wall_ms", "p95_ms", "server_wall_ms", "reader_key_ms", "open_ms", "cpu_ms")))
    by = {(r["variant"], r["mode"]): r for r in summary}
    for v in variants:
        if v != "one-server":
            old, new = by[v, "serial"], by[v, "concurrent"]
            print(f"{v} serial/concurrent speedup {old['wall_ms']/new['wall_ms']:.2f}x end-to-end, "
                  f"{old['server_wall_ms']/new['server_wall_ms']:.2f}x server phase")
    print(out / "summary.csv", flush=True)
    return summary


def main():
    root = Path(os.getenv("TRACES") or "~/two-server-uokvs/data-store").expanduser()
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--dataset", choices=("sample", "full", "both"), default="sample",
                        help="sample (default), full, or sample then full")
    source.add_argument("--smoke", action="store_true", help="use the bundled 64-article fixture")
    parser.add_argument("--trace", type=Path, help="override the sample one-percent.tsv")
    parser.add_argument("--full-trace", type=Path, help="override the full enwiki-2026-12-01.tsv")
    parser.add_argument("--after", type=Path, metavar="CONTINUOUS_DIR",
                        help="wait for a successful continuous/summary.json before building")
    parser.add_argument("--check-only", action="store_true", help="check input files and print the plan, then exit")
    parser.add_argument("--threads", type=int, default=96, help="total Rayon workers (default 96)")
    parser.add_argument("--queries", type=int, help="measured lookups per mode (default 100, smoke 3)")
    parser.add_argument("--warmup", type=int, help="excluded lookups per mode (default 5, smoke 1)")
    parser.add_argument("--variant", choices=("all", *bench.VARIANTS),
                        help="override layouts for every selected dataset (default all on sample, waves on full)")
    args = parser.parse_args()
    queries = (3 if args.smoke else 100) if args.queries is None else args.queries
    warmup = (1 if args.smoke else 5) if args.warmup is None else args.warmup
    if args.threads < 1 or queries < 1 or warmup < 0:
        parser.error("threads and queries must be positive and warmup nonnegative")
    names = ("sample", "full") if args.dataset == "both" else ("smoke" if args.smoke else args.dataset,)
    if (args.trace and "sample" not in names) or (args.full_trace and "full" not in names):
        parser.error("use --trace with sample and --full-trace with full")
    paths = dict(sample=args.trace or root / "scale-2026-12-01/one-percent.tsv",
                 full=args.full_trace or Path(os.getenv("ENWIKI_TRACE") or root / "enwiki-2026-12-01.tsv"),
                 smoke=bench.SAMPLES / "enwiki-64.tsv")
    jobs = []
    try:
        for name in names:
            spec = DATASETS[name]
            trace = paths[name].expanduser().resolve()
            variant = args.variant or ("waves" if name == "full" else "all")
            metadata = check_trace(spec, trace)
            print(f"{name} layouts={variant} buckets={spec.mu:,} base={spec.live:,} "
                  f"threads={args.threads} queries={queries} warmups={warmup}", flush=True)
            jobs.append((spec, trace, metadata, variant))
        if args.check_only:
            return
        if args.after:
            wait_for_replay(args.after.expanduser().resolve())
    except (OSError, ValueError) as exc:
        parser.error(str(exc))

    os.chdir(bench.ROOT)
    out = Path(os.getenv("OUT_ROOT", "results")).expanduser().resolve() / time.strftime("enwiki-reads-%Y%m%d-%H%M%S")
    out.mkdir(parents=True, exist_ok=False)
    print(f"Output {out}", flush=True)
    binary = bench.build(out)
    combined = []
    for spec, trace, metadata, variant in jobs:
        target = out
        if len(jobs) > 1:
            target = out / spec.name
            target.mkdir()
        combined.extend(run_dataset(binary, spec, trace, metadata, target,
                                    args.threads, queries, warmup, variant))
    if len(jobs) > 1:
        write_summary(out, combined)
        print(f"Combined results {out / 'summary.csv'}")


if __name__ == "__main__":
    main()
