#!/usr/bin/env python3
"""Run 30,000 English Wikipedia histories, shortening only the original walk."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

import run_parallel as bench

MANIFEST = bench.SAMPLES / "enwiki-30000.json"
PILOT_BATCHES = 8


def prepare():
    raw = MANIFEST.read_bytes()
    recipe = json.loads(raw)
    cache = bench.ROOT / "traces" / "enwiki-30000" / hashlib.sha256(raw).hexdigest()[:16]
    trace = cache / "history.tsv"
    metadata = cache / "history.json"
    if not trace.is_file() or not metadata.is_file():
        bench.ensure_trace()
        bench.generate("extend_enwiki.py")
    stats = json.loads(metadata.read_text())
    digest = hashlib.sha256()
    with trace.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    if (stats["articles"] != recipe["articles"] or stats["base_sha256"] != recipe["base_sha256"]
            or digest.hexdigest() != stats["sha256"]):
        raise SystemExit(f"Cached history mismatch. Move {cache} aside and rerun prepare.")
    print(f"Verified {stats['articles']:,} articles, {stats['base_events']:,} base events, "
          f"{stats['replay_events']:,} replay events in {trace}", flush=True)
    return trace, stats


def workload(binary, trace, threads, out, *, bounded=False):
    cmd = bench.evaluation_command(binary, trace, threads, out / "workload.csv", bounded=bounded)
    _, rows = bench.execute(cmd + ["--plan-only"], out, "workload")
    epochs = []
    for row in rows:
        status = row.pop("naive_status")
        epoch = {k: int(v) for k, v in row.items()}
        if not 0 <= epoch["naive_prefix"] <= epoch["batches"]:
            raise ValueError("Invalid preflight prefix")
        if status != "ok":
            print(f"WARNING naive {status} in clear preflight, epoch {epoch['epoch']}, "
                  f"after {epoch['naive_prefix']} complete batches. See workload.csv.", flush=True)
        epochs.append(dict(epoch, naive_status=status))
    if not epochs or not sum(e["batches"] for e in epochs):
        raise ValueError("No replay batches")
    return {"epochs": epochs}


def calibrate(binary, trace, spec, threads, out, *, bounded=False):
    cmd = bench.evaluation_command(binary, trace, threads, out / "pilot.csv", bounded=bounded)
    elapsed, rows = bench.execute(cmd + ["--pilot-per-epoch", str(PILOT_BATCHES)], out, "pilot")
    count = sum(min(PILOT_BATCHES, e["batches"]) for e in spec["epochs"])
    bench.validate(rows, spec, threads, None, dict.fromkeys(bench.VARIANTS, count), PILOT_BATCHES)
    measured = 0
    for epoch in spec["epochs"]:
        rates = {}
        for row in rows:
            if int(row["epoch"]) == epoch["epoch"]:
                seconds = float(row["write_s"]) + float(row["read_s"])
                measured += seconds
                rates[row["variant"]] = seconds / max(1, int(row["batches"]))
        if set(rates) != set(bench.VARIANTS) or (epoch["batches"] and any(
                not math.isfinite(s) or s <= 0 for s in rates.values())):
            raise ValueError("Incomplete or invalid encrypted pilot")
        epoch["batch_s"] = rates
        print(f"Epoch {epoch['epoch']}, {epoch['mu']} buckets, seconds per batch {rates}", flush=True)
    # The pilot traverses the complete trace. Charge all variant setups and
    # input preparation once more, even if the walk skips later epochs.
    return max(0, elapsed - measured)


def allocate(spec, fixed, budget, max_naive=None):
    total = bench.totals(spec)
    required = fixed + sum(e["batches"] * (e["batch_s"]["waves"] + e["batch_s"]["one-server"])
                           for e in spec["epochs"])
    remaining = budget - required
    naive = 0
    extra = 0
    for epoch in spec["epochs"]:
        if not epoch["batches"]:
            continue
        cost = epoch["batch_s"]["naive"]
        n = min(epoch["naive_prefix"], max(0, int(remaining / cost)), (max_naive or total) - naive)
        naive += n
        remaining -= n * cost
        extra += n * cost
        if n < epoch["batches"]:
            break
    limits = {"naive": naive, "one-server": total, "waves": total} if naive else None
    return dict(batches=limits, fixed_s=fixed, required_s=required, budget_s=budget,
                projected_s=required + extra, matched_batches=naive)


def benchmark(args):
    start = time.monotonic()
    trace, stats = prepare()
    out = Path(os.getenv("OUT_ROOT", "results")).resolve() / time.strftime("enwiki-30000-%Y%m%d-%H%M%S")
    out.mkdir(parents=True)
    print(f"Results in {out}", flush=True)
    (out / "history.json").write_text(json.dumps(stats, indent=2) + "\n")
    binary = bench.build(out)
    spec = workload(binary, trace, args.threads, out)
    fixed = calibrate(binary, trace, spec, args.threads, out)
    elapsed = time.monotonic() - start
    budget = max(0, args.hours * 3600 - elapsed) * (1 - bench.RESERVE)
    plan = allocate(spec, fixed, budget, args.naive_batches)
    plan.update(hours=args.hours, elapsed_s=elapsed, reserve=bench.RESERVE,
                threads=args.threads, epochs=spec["epochs"], trace_sha256=stats["sha256"])
    (out / "plan.json").write_text(json.dumps(plan, indent=2) + "\n")
    print(f"Replay budget {budget/3600:.2f} h, waves and one-server plus setups "
          f"{plan['required_s']/3600:.2f} h, planned total replay {plan['projected_s']/3600:.2f} h",
          flush=True)
    limits = plan["batches"]
    if not limits:
        raise SystemExit("Cannot fit both complete replays and a matched walk prefix. See plan.json.")
    print(f"Planned batches {limits}", flush=True)
    if args.mode == "estimate":
        return
    bench.run(binary, trace, spec, args.threads, out, limits=limits)
    print(f"Completed in {(time.monotonic()-start)/3600:.2f} h. Compare the first "
          f"{limits['naive']} batches in {out / 'matched.csv'}", flush=True)


def main():
    os.chdir(bench.ROOT)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", nargs="?", default="auto", choices=["prepare", "estimate", "auto"])
    parser.add_argument("--hours", type=float, default=24, help="wall-clock limit for auto and estimate")
    parser.add_argument("--threads", type=int, default=os.getenv("EVAL_RECORD_THREADS", "96"))
    parser.add_argument("--naive-batches", type=int, help="optional additional ceiling on walk batches")
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if (args.threads <= 0 or not math.isfinite(args.hours) or args.hours <= 0
            or (args.naive_batches is not None and args.naive_batches <= 0)):
        parser.error("hours, threads and the optional walk ceiling must be positive")
    if args.mode == "prepare":
        prepare()
    elif args.worker:
        benchmark(args)
    else:
        # Isolate this invocation and all its subprocesses from other runs.
        # A deadline failure must never be reported as a completed replay.
        child = subprocess.Popen([sys.executable, "-B", __file__, *sys.argv[1:], "--worker"],
                                 start_new_session=True)
        try:
            code = child.wait(timeout=args.hours * 3600)
        except (subprocess.TimeoutExpired, KeyboardInterrupt) as error:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(child.pid, signal.SIGKILL)
                    child.wait()
            print("30,000-article job interrupted. Any partial results are incomplete.", file=sys.stderr)
            raise SystemExit(124 if isinstance(error, subprocess.TimeoutExpired) else 130)
        raise SystemExit(code)


if __name__ == "__main__":
    main()
