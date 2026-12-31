"""Run 30,000 English Wikipedia histories, shortening only the original walk."""

import argparse
import hashlib
import json
import math
import os
import signal
import subprocess
import sys
import time

from . import common as bench
from .report import publish
from .calibration import allocate, calibrate, run, workload

MANIFEST = bench.SAMPLES / "enwiki-30000.json"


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


def benchmark(args):
    start = time.monotonic()
    trace, stats = prepare()
    out = bench.output("enwiki-30000")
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
    run(binary, trace, spec, args.threads, out, limits=limits)
    publish(out, args.network)
    print(f"Completed in {(time.monotonic()-start)/3600:.2f} h. Compare the first "
          f"{limits['naive']} batches in {out / 'matched.csv'}", flush=True)


def arguments(parser):
    parser.add_argument("mode", nargs="?", default="auto", choices=["prepare", "estimate", "auto"])
    parser.add_argument("--hours", type=float, default=24, help="wall-clock limit for auto and estimate")
    parser.add_argument("--threads", type=int, default=os.getenv("EVAL_RECORD_THREADS", "96"))
    parser.add_argument("--naive-batches", type=int, help="optional additional ceiling on walk batches")
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)


def launch(args, parser):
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
        child = subprocess.Popen([sys.executable, "-B", bench.ROOT / "run.py", *sys.argv[1:], "--worker"],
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
