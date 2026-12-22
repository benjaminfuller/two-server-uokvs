#!/usr/bin/env python3
"""Compare three ValMaps on 1% of articles, then run waves on the full history."""
import argparse
import csv
import hashlib
import heapq
import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

import run_parallel as bench
import run_30k as calibration
from wave_bound import placement_bound

FULL_PERIOD = 10_000_000
APPENDS = 1000


def save(path, data):
    temp = path.with_suffix(".tmp")
    temp.write_text(json.dumps(data, indent=2) + "\n")
    temp.replace(path)


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def sample(full, cache):
    """Select exactly floor(live/100) page IDs, retaining every event in order."""
    cache.mkdir(parents=True, exist_ok=True)
    trace, meta = cache / "one-percent.tsv", cache / "sample.json"
    source = dict(path=str(full.resolve()), size=full.stat().st_size, mtime_ns=full.stat().st_mtime_ns)
    if trace.exists() and meta.exists():
        stats = json.loads(meta.read_text())
        if stats["source"] == source and stats["sha256"] == digest(trace):
            return trace, stats
    live = set()
    total = 0
    last = -1
    print("Counting final live articles in", full, flush=True)
    with full.open("rb") as f:
        for line in f:
            if line.startswith(b"#") or not line.strip():
                continue
            stamp, op, page, _ = line.split(b"\t", 3)
            stamp = int(stamp)
            if stamp < last or op not in (b"ins", b"edit", b"del"):
                raise ValueError(f"Invalid chronological trace at event {total+1}")
            last = stamp
            total += 1
            if op == b"ins":
                live.add(page)
            elif op == b"del":
                live.remove(page)
    count = len(live)
    if count < 100:
        raise ValueError("Need at least 100 live pages to select a 1% sample")
    keep = set(heapq.nsmallest(count//100, live,
                               key=lambda page: (hashlib.sha256(b"enwiki/" + page).digest(), page)))
    del live
    h = hashlib.sha256()
    temp = trace.with_suffix(".partial")
    events = 0
    with full.open("rb") as f, temp.open("wb") as out:
        for line in f:
            if line.startswith(b"#") or not line.strip():
                continue
            if line.split(b"\t", 3)[2] in keep:
                out.write(line)
                h.update(line)
                events += 1
    if (full.stat().st_size, full.stat().st_mtime_ns) != (source["size"], source["mtime_ns"]):
        raise ValueError("Trace changed during selection")
    stats = dict(source=source, full_events=total, full_live=count,
                 articles=len(keep), events=events, base_events=events*4//5,
                 replay_events=events-events*4//5, sha256=h.hexdigest())
    temp.replace(trace)
    save(meta, stats)
    return trace, stats


def reuse_ranges(full):
    """Seed a new import with completed, manifest-keyed ranges from traces/."""
    old = bench.ROOT / "traces" / (full.name + ".parts")
    dest = full.parent / (full.name + ".parts")
    if not old.is_dir() or old.resolve() == dest.resolve():
        return
    count = 0
    for src in old.iterdir():
        if not re.fullmatch(r"[a-f0-9]{64}\.tsv", src.name) or src.is_symlink() or not src.is_file():
            continue
        target = dest / src.name
        if target.exists():
            continue
        dest.mkdir(parents=True, exist_ok=True)
        # An interruption must never leave a partial range under a final name.
        with tempfile.TemporaryDirectory(dir=dest) as scratch:
            temp = Path(scratch) / src.name
            shutil.copyfile(src, temp)
            temp.replace(target)
        count += 1
    if count:
        print(f"Reused {count} completed ranges from {old}", flush=True)


def history_root():
    # The benchmark checkout contains the data volume, even when the runner
    # itself is invoked from an extracted source bundle elsewhere.
    root = os.getenv("TRACES") or "~/two-server-uokvs/data-store"
    return Path(root).expanduser().resolve()


def prepare():
    date = os.environ.get("ENWIKI_DATE", "2026-12-01")
    root = history_root()
    root.mkdir(parents=True, exist_ok=True)
    full = Path(os.environ.get("ENWIKI_TRACE", root / f"enwiki-{date}.tsv")).expanduser().resolve()
    cache = root / f"scale-{date}"
    print(f"Wikipedia history {full}, sample directory {cache}", flush=True)
    if not full.is_file():
        if os.environ.get("ENWIKI_TRACE"):
            raise SystemExit(f"Missing explicit ENWIKI_TRACE {full}")
        reuse_ranges(full)
        bench.generate("prepare_history.py", full)
    with full.open("rb") as f:
        header = f.readline().decode().strip()
    if not header.startswith(f"# enwiki {date} mediawiki_content_history SHA256SUMS="):
        raise SystemExit("Expected the complete dated English history TSV from enwiki_trace.py")
    trace, stats = sample(full, cache)
    if stats["full_live"] < 1_000_000:
        raise SystemExit("Input appears to be a subset, not a full English snapshot")
    print(f"{stats['articles']:,} sampled articles out of {stats['full_live']:,} live, "
          f"{stats['events']:,} sampled events", flush=True)
    return full, trace, dict(stats, header=header)


def compare(binary, trace, out, args):
    out.mkdir()
    start = time.monotonic()
    spec = calibration.workload(binary, trace, args.threads, out, bounded=True)
    for epoch in spec["epochs"]:
        bound = placement_bound(epoch["mu"])
        if epoch["batches"] > bound["max_batches"] or not bound["meets_target"]:
            raise ValueError("Uncovered placement schedule")
    fixed = calibration.calibrate(binary, trace, spec, args.threads, out, bounded=True)
    budget = max(0, args.baseline_hours*3600 - (time.monotonic()-start)) * (1-bench.RESERVE)
    plan = calibration.allocate(spec, fixed, budget, args.naive_batches)
    if not plan["batches"]:
        # The baseline budget selects the walk length. Only the full run
        # has a hard deadline. Keep a measured comparison even on slow hosts.
        minimum = min(args.naive_batches or 100, 100)
        fallback = calibration.allocate(spec, fixed, 1e20, minimum)
        if fallback["batches"]:
            plan = dict(fallback, budget_s=budget, over_budget=True)
            print("Baseline exceeds its planning budget. Keeping a short walk prefix "
                  "and both complete replays.", flush=True)
    save(out / "plan.json", dict(plan, epochs=spec["epochs"]))
    if not plan["batches"]:
        raise SystemExit(f"No successful matched walk prefix. See {out}/plan.json")
    print("Baseline batches", plan["batches"], flush=True)
    bench.run(binary, trace, spec, args.threads, out, limits=plan["batches"], bounded=True)
    for stem in ("comparison", "matched"):
        with (out / f"{stem}.csv").open() as f:
            waves = [r for r in csv.DictReader(f) if r["variant"] == "waves"]
        save(out / f"{stem}-placement.json", summarize(waves))


def summarize(rows):
    epochs = []
    for r in rows:
        bound = placement_bound(int(r["mu"]))
        n = int(r.get("batch") or r["batches"])
        writes, kills, live = (int(r[k]) for k in ("writes", "kills", "live"))
        setup_peak, replay_peak = int(r["setup_peak"]), int(r["buffer_peak"])
        peak = max(setup_peak, replay_peak)
        if not (bound["meets_target"] and 0 < n <= bound["max_batches"]
                and live == int(r["initial"]) + writes - kills <= bound["max_live"]
                and 0 <= kills <= writes <= 31*n and int(r["checked"]) == n
                and int(r["write_rounds"]) == 14*n and peak <= 56 and int(r["mark_peak"]) <= 8):
            raise ValueError(f"Invalid wave measurements {r}")
        epochs.append(dict(epoch=int(r["epoch"]), mu=bound["mu"], batches=n,
                           slots=n*31, writes=writes, replacements=kills, live=live,
                           observed_peak=peak, setup_peak=setup_peak, replay_peak=replay_peak,
                           observed_exhausted=int(r["exhausted_peak"]),
                           observed_marks=int(r["mark_peak"]), sufficient_slots=bound["sufficient_slots"],
                           setup_s=float(r["setup_s"]), write_s=float(r["write_s"]), read_s=float(r["read_s"])))
    if not epochs:
        raise ValueError("No verified wave batches")
    totals = {key: sum(e[key] for e in epochs) for key in
              ("batches", "slots", "writes", "replacements", "setup_s", "write_s", "read_s")}
    return dict(totals, appends_in_completed_batches=APPENDS*totals["batches"], epochs=epochs)


def progress_rows(path, timed_out):
    # Only the final line may be incomplete on a hard stop.
    def lines(stream):
        for line in stream:
            if line.endswith("\n") or not timed_out:
                yield line
    last = {}
    with path.open() as f:
        for r in csv.DictReader(lines(f)):
            epoch = int(r["epoch"])
            if epoch < 0 or epoch not in (len(last)-1, len(last)):
                raise ValueError("Missing or reordered epoch")
            if epoch == len(last) and epoch and int(last[epoch-1]["batch"]) != FULL_PERIOD//APPENDS:
                raise ValueError("Incomplete epoch preceding a rebuild")
            prev = last.get(epoch)
            n = int(r["batch"])
            if (n != (int(prev["batch"])+1 if prev else 1)
                    or int(r["checked"]) != n or int(r["write_rounds"]) != 14*n):
                raise ValueError("Nonconsecutive or unchecked prefix")
            if prev and (int(r["writes"]) < int(prev["writes"]) or int(r["kills"]) < int(prev["kills"])):
                raise ValueError("Decreasing cumulative counters")
            last[epoch] = r
    return list(last.values())


def continuous(binary, full, out, args):
    out.mkdir()
    progress = out / "verified.csv"
    cmd = bench.evaluation_command(binary, full, args.threads, out / "epochs.csv",
                                   bounded=True, doc_spare="0.2")
    cmd[cmd.index("--variant")+1] = "waves"
    cmd.extend(["--wave-progress", str(progress), "--val-every", str(FULL_PERIOD)])
    save(out / "command.json", cmd)
    seconds = args.hours*3600
    print(f"Starting {args.hours:g} h continuous replay. Follow {progress}", flush=True)
    timed_out = False
    start = time.monotonic()
    with (out / "execution.log").open("w") as log:
        try:
            subprocess.run(cmd, check=True, timeout=seconds, stdout=log, stderr=subprocess.STDOUT)
        except subprocess.TimeoutExpired:
            # subprocess.run kills and reaps only this evaluator. A nonzero
            # exit for an actual placement or read failure still propagates.
            timed_out = True
    elapsed = time.monotonic() - start
    if not progress.exists():
        raise SystemExit(f"Evaluator produced no progress log. See {out}/execution.log")
    report = summarize(progress_rows(progress, timed_out))
    if not timed_out:
        with (out / "epochs.csv").open() as f:
            rows = list(csv.DictReader(f))
        if any(r["variant"] != "waves" or r["status"] != "ok" for r in rows) or summarize(rows) != report:
            raise ValueError("Completed epoch totals disagree with verified prefix")
    report.update(elapsed_s=elapsed, budget_s=seconds,
                  status="timed-prefix" if timed_out else "complete-history")
    save(out / "summary.json", report)
    print(f"{report['status']}, {report['batches']:,} verified batches, "
          f"{report['writes']:,} real writes. See {out}/summary.json", flush=True)


def main():
    os.chdir(bench.ROOT)
    os.umask(0o077)
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("mode", choices=["prepare", "baseline", "continuous", "auto"], nargs="?", default="auto")
    p.add_argument("--threads", type=int, default=96)
    p.add_argument("--hours", type=float, default=24, help="Full-corpus wall clock, independent of baseline")
    p.add_argument("--baseline-hours", type=float, default=24, help="Planning budget for three-way replay")
    p.add_argument("--naive-batches", type=int)
    args = p.parse_args()
    if (args.threads < 1 or not all(math.isfinite(h) and h>0 for h in (args.hours,args.baseline_hours))
            or (args.naive_batches is not None and args.naive_batches < 1)):
        p.error("Use positive hours, threads and walk cap")
    bounds = [placement_bound(1 << e) for e in range(16,26)]
    if not all(b["meets_target"] for b in bounds):
        raise SystemExit("Placement bound check failed")
    out = Path(os.getenv("OUT_ROOT", "results")).resolve() / time.strftime("enwiki-scale-%Y%m%d-%H%M%S")
    out.mkdir(parents=True, exist_ok=False)
    print("Results in", out, flush=True)
    save(out / "bounds.json", bounds)
    binary = bench.build(out) if args.mode != "prepare" else None
    full, trace, stats = prepare()
    save(out / "history.json", stats)
    if args.mode in ("auto", "baseline"):
        compare(binary, trace, out / "baseline", args)
    if args.mode in ("auto", "continuous"):
        continuous(binary, full, out / "continuous", args)


if __name__ == "__main__":
    main()
