"""Bounded 1% comparison and continuous full-history updates."""
import csv
import subprocess
import time

from . import calibration, latency, live_reads
from . import common as bench
from .bounds import placement_bound
from .common import save

FULL_PERIOD = 10_000_000
APPENDS = 1000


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
    calibration.run(binary, trace, spec, args.threads, out, limits=plan["batches"], bounded=True,
                    extra=live_reads.options(out, args))
    live_reads.verify(out, "sample", args, plan["batches"]["waves"])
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
    if "owner_bytes" in rows[0]:
        totals.update(latency.online(rows))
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
    cmd = calibration.evaluation_command(binary, full, args.threads, out / "epochs.csv",
                                   bounded=True, doc_spare="0.2")
    cmd[cmd.index("--variant")+1] = "waves"
    cmd.extend(["--wave-progress", str(progress), "--val-every", str(FULL_PERIOD)])
    cmd.extend(live_reads.options(out, args))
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
    verified = progress_rows(progress, timed_out)
    if any(r["read_mode"] != "concurrent" or int(r["record_threads"]) != args.threads for r in verified):
        raise ValueError("unexpected continuous read configuration")
    report = summarize(verified)
    live_reads.verify(out, "full", args, report["batches"])
    if not timed_out:
        with (out / "epochs.csv").open() as f:
            rows = list(csv.DictReader(f))
        if any(r["variant"] != "waves" or r["status"] != "ok" for r in rows) or summarize(rows) != report:
            raise ValueError("Completed epoch totals disagree with verified prefix")
    report.update(elapsed_s=elapsed, budget_s=seconds, read_mode="concurrent", threads=args.threads,
                  status="timed-prefix" if timed_out else "complete-history")
    save(out / "summary.json", report)
    print(f"{report['status']}, {report['batches']:,} verified batches, "
          f"{report['writes']:,} real writes. See {out}/summary.json", flush=True)

def smoke(binary, trace, out, args):
    """A short 80/20 history comparison using the same evaluator as the paper."""
    out.mkdir()
    cmd = calibration.evaluation_command(binary, trace, args.threads, out / "comparison.csv", batches=4)
    cmd.extend(["--matched-out", str(out / "matched.csv"), *live_reads.options(out, args)])
    save(out / "command.json", cmd)
    _, rows = bench.execute(cmd, out, "comparison")
    if {r["variant"] for r in rows} != set(bench.VARIANTS) or len(rows) != 3:
        raise ValueError("expected three layouts for the fixture")
    for row in rows:
        mode = "frodo" if row["variant"] == "one-server" else "concurrent"
        if (row["status"] != "ok" or row["read_mode"] != mode or int(row["record_threads"]) != args.threads
                or int(row["batches"]) != 4 or int(row["checked"]) != 4 or int(row["read_rounds"]) != 4
                or (row["variant"] == "waves" and int(row["write_rounds"]) != 56)):
            raise ValueError(f"failed fixture check {row}")
    live_reads.verify(out, "smoke", args, 4)
