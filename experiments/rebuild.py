"""Matched ValMap replays with owner-supplied snapshots and deferred deletion."""
import csv
import json
import math
import subprocess
import time
from dataclasses import replace

from . import bounds, common, datasets, latency, live_reads, report

BASELINES = common.SAMPLES / "enwiki-rebuild-baselines.json"
POLICIES = ("one-server", "one-keep", "optimized")
PREFIX = {"sample": 10514, "smoke": 3}
# Pinned histories. The fixture shortens the public period to force a rebuild.
# (ordinary batches, appends per batch, batches per epoch, padded snapshot size)
SCHEDULE = {"sample": (11437, 1000, 1000, 83886), "smoke": (4, 100, 2, 2604)}


def schedule(spec):
    if spec.name != "full":
        return SCHEDULE[spec.name]
    # The timed run keeps the published full-base table size. Reserve a
    # whole epoch of physical slots before choosing the public padding.
    interval = spec.period // 1000
    capacity = (spec.mu * 45 // 100 // 31 - interval) * 31
    if spec.mu == 1 << 24:
        capacity = 4_194_300
    return None, 1000, interval, capacity


def command(binary, trace, spec, out, args):
    n, b, interval, capacity = schedule(spec)
    variant = "policies" if getattr(args, "compare_policies", False) else "optimized"
    cmd = [str(binary), "evaluate", "--variant", variant, "--seed", "1",
           "--trace", str(trace), "--build-frac", "0.8", "--max-events", "0",
           "--batches", str(n if args.smoke else 0), "--b", str(b), "--theta", str(b // 100),
           "--val-every", str(b * interval), "--doc-spare", spec.spare,
           "--mu", str(spec.mu), "--optimized-capacity", str(capacity),
           "--bytes", "8157", "--pir", "frodo", "--checks", "1",
           "--record-threads", str(args.threads),
           "--out", str(out / "comparison.csv"), *live_reads.options(out, args)]
    if spec.name != "full":
        cmd.extend(["--matched-batches", str(PREFIX[spec.name]), "--matched-out", str(out / "matched.csv")])
    if spec.name in ("smoke", "full") and variant == "optimized":
        cmd.extend(["--optimized-progress", str(out / "verified.csv")])
    return cmd


def check_optimized(r, mu, capacity, n):
    bits = mu.bit_length() - 1
    control = 8 * ((87 * bits + 7) // 8)
    owner = 2 * (31 * 8192 + 31 * bits)
    groups = capacity // 31
    expected = dict(s=8, t=0, wave_rounds_per_batch=4, write_rounds=4*n, probes=348*n,
                    row_bytes=8192, aux_rows=56, read_down_bytes=72*8192*n,
                    setup_rounds=4*groups, setup_control_bytes=control*groups,
                    setup_owner_bytes=owner*groups, control_bytes=control*n, owner_bytes=owner*n,
                    physical_initial=capacity, physical_final=capacity+31*n)
    if (any(int(r[k]) != v for k, v in expected.items())
            or not int(r["initial"]) <= capacity <= capacity+31*n <= mu*45//100
            or not 0 <= int(r["setup_peak"]) <= 56
            or not 0 <= int(r["exhausted_peak"]) <= int(r["buffer_peak"]) <= 56):
        raise ValueError(f"invalid four-wave placement or costs in epoch {r['epoch']}")


def summarize(rows, spec, threads, scope, variants, *, policies=False):
    """Compare identical epochs and charge a setup once per observed boundary."""
    total, _, interval, capacity = schedule(spec)
    if spec.name == "full":
        total = sum(int(r["batches"]) for r in rows)
    length = PREFIX[spec.name] if scope == "matched" else total
    if {r["variant"] for r in rows} != set(variants):
        raise ValueError(f"unexpected layouts in {scope} replay")
    workloads = {}
    result = []
    for variant in variants:
        group = [r for r in rows if r["variant"] == variant]
        if len(group) != (length + interval - 1) // interval:
            raise ValueError(f"incomplete epochs for {variant}")
        for i, r in enumerate(group):
            n = min(interval, length - i * interval)
            initial, writes, kills, live = (int(r[k]) for k in ("initial", "writes", "kills", "live"))
            work = (initial, writes, kills, live)
            # The original one-server backend used its own unrecorded pool.
            kem, pir, workers, candidates, width = {
                "naive": ("class-group", "dpf", "96", 8, 11456),
                "one-server": ("none", "frodo", str(threads) if policies else "", 4, 8192),
                "one-keep": ("none", "frodo", str(threads), 4, 8192),
                "optimized": ("aes-256-gcm", "dpf", str(threads), 8, 8192),
            }[variant]
            if (workloads.setdefault((i, n), work) != work or r["status"] != "ok"
                    or int(r["epoch"]) != i or int(r["mu"]) != spec.mu
                    or (i == 0 and initial != spec.live) or int(r["seed"]) != (1 ^ (i << 32))
                    or not 0 <= kills <= writes <= int(r["slots"]) == 31*n
                    or live != initial + writes - kills
                    or not int(r["checked"]) == int(r["read_rounds"]) == int(r["batches"]) == n
                    or r["pir"] != pir or int(r["s"]) != candidates or int(r["row_bytes"]) != width
                    or (variant == "optimized" and r["read_mode"] != "concurrent")
                    or str(r["record_threads"]) != workers or int(r["payload_bytes"]) != 8157
                    or r["kem"] != kem or any(not 0 < float(r[k]) < math.inf
                                              for k in ("setup_s", "write_s", "read_s"))):
                raise ValueError(f"invalid {variant} replay in epoch {i}")
            if variant == "optimized":
                check_optimized(r, spec.mu, capacity, n)
            elif policies:
                if (int(r["aux_rows"]) != 16 or int(r["write_rounds"]) != 0
                        or r["read_mode"] != "frodo" or int(r["probes"]) != 21*31*n
                        or int(r["owner_bytes"]) != 37*8192*31*n
                        or int(r["read_up_bytes"]) != 16*spec.mu*n
                        or int(r["read_down_bytes"]) != 247584*n
                        or int(r["hint_delta_bytes"]) <= 0):
                    raise ValueError(f"unexpected single-server costs for {variant} epoch {i}")
                if variant == "one-keep" and (
                        int(r["physical_initial"]) != capacity or int(r["physical_final"]) != capacity+31*n
                        or not 0 <= int(r["setup_peak"]) <= int(r["buffer_peak"]) <= 16):
                    raise ValueError(f"invalid retained occupancy for {variant} epoch {i}")
        def count(key, start=0):
            return sum(int(r[key]) for r in group[start:])
        if spec.name == "sample" and length == total and (count("writes"), count("kills")) != (282247, 268485):
            raise ValueError("unexpected 1% workload totals")
        initial = float(group[0]["setup_s"])
        rebuild = sum(float(r["setup_s"]) for r in group[1:])
        write = sum(float(r["write_s"]) for r in group)
        read = sum(float(r["read_s"]) for r in group)
        opt = variant == "optimized"
        result.append(dict(scope=scope, variant=variant, source="new" if opt or policies else "saved",
                           batches=length, writes=count("writes"), kills=count("kills"), **latency.traffic(group),
                           initial_s=initial, rebuilds=len(group)-1, rebuild_s=rebuild,
                           write_s=write, read_s=read, write_ms=1000*write/length,
                           write_with_rebuild_ms=1000*(write+rebuild)/length,
                           read_ms=1000*read/length, total_s=initial+rebuild+write+read,
                           write_rounds=count("write_rounds"),
                           rebuild_rounds=count("setup_rounds", 1) if opt else "",
                           amortized_rounds=(count("write_rounds")+count("setup_rounds", 1))/length if opt else "",
                           rebuild_owner_bytes=count("setup_owner_bytes", 1) if opt else "",
                           rebuild_control_bytes=count("setup_control_bytes", 1) if opt else "",
                           buffer_peak=max(max(int(r["setup_peak"]), int(r["buffer_peak"])) for r in group) if opt or variant == "one-keep" else ""))
    return result


def baselines(spec):
    """Fail before building if the bundled measurements do not match the pinned replay."""
    if spec.name != "sample":
        return {"matched": [], "full": []}
    saved = json.loads(BASELINES.read_text())
    total, b, _, _ = SCHEDULE[spec.name]
    if (saved["sample_sha256"] != spec.digest or saved["parameters"] != {
            "build-frac": "0.8", "seed": "1", "b": str(b), "theta": str(b // 100),
            "doc-spare": spec.spare, "checks": "1", "record-threads": "96",
            "naive-batches": str(PREFIX[spec.name]), "one-batches": str(total)}):
        raise ValueError("saved baselines do not match the 1% history and replay parameters")
    summarize(saved["matched"], spec, 96, "matched", ("naive", "one-server"))
    summarize(saved["full"], spec, 96, "full", ("one-server",))
    reads = saved["reads"]
    if (len(reads) != 2 or {(r["variant"], r["mode"]) for r in reads}
            != {("naive", "concurrent"), ("one-server", "frodo")}
            or any(int(r["queries"]) != 100 or int(r["threads"]) != 96
                   or int(r["mu"]) != spec.mu or int(r["live"]) != spec.live
                   or not 0 < float(r["wall_ms"]) < math.inf for r in reads)):
        raise ValueError("invalid saved read-only results")
    return saved


def compare(rows, saved, spec, threads, scope):
    if not rows or any(r["variant"] != "optimized" for r in rows):
        raise ValueError("expected only new four-round measurements")
    variants = ["optimized"]
    if spec.name == "sample":
        variants = ["naive", "optimized", "one-server"] if scope == "matched" else ["optimized", "one-server"]
    return summarize(rows + saved[scope], spec, threads, scope, variants)



def verified_epochs(path, timed_out, interval):
    """Keep the last fully checked cumulative row of each consecutive epoch."""
    def lines(f):
        for line in f:
            if not line.endswith("\n"):
                if timed_out:
                    return
                raise ValueError("truncated progress row")
            yield line

    last = []
    with path.open() as f:
        for r in csv.DictReader(lines(f)):
            epoch, n = int(r["epoch"]), int(r["batches"])
            new = epoch == len(last)
            if (epoch < 0 or epoch not in (len(last)-1, len(last))
                    or (new and last and int(last[-1]["batches"]) != interval)
                    or n != (1 if new else int(last[-1]["batches"])+1) or n > interval
                    or r["variant"] != "optimized" or r["status"] != "ok"
                    or int(r["checked"]) != n or int(r["read_rounds"]) != n
                    or int(r["write_rounds"]) != 4*n or r["read_mode"] != "concurrent"):
                raise ValueError("nonconsecutive or unchecked optimized replay")
            if new:
                last.append(r)
            else:
                if any(float(r[k]) < float(last[-1][k]) for k in ("write_s", "read_s", "writes", "kills")):
                    raise ValueError("decreasing optimized counters")
                last[-1] = r
    if not last:
        raise ValueError("no completed batches within the budget, see rebuild/comparison.log")
    return last


def continuous(cmd, raw, seconds, interval):
    progress = raw / "verified.csv"
    print(f"Follow {progress} and {raw / 'comparison.log'}", flush=True)
    start = time.monotonic()
    timed_out = False
    with (raw / "comparison.log").open("x") as log:
        print(json.dumps(cmd), file=log, flush=True)
        try:
            subprocess.run(cmd, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=seconds)
        except subprocess.TimeoutExpired:
            timed_out = True
        except subprocess.CalledProcessError as e:
            raise ValueError(f"optimized replay failed ({e.returncode}), see {log.name}") from e
    elapsed = time.monotonic() - start
    rows = verified_epochs(progress, timed_out, interval)
    with (raw / "comparison.csv").open() as f:
        complete = list(csv.DictReader(line for line in f if line.endswith("\n")))
    if complete != rows[:len(complete)] or (not timed_out and rows != complete):
        raise ValueError("progress and completed epochs disagree")
    return elapsed, rows, "timed-prefix" if timed_out else "complete-history"


def launch(args, parser):
    policies = getattr(args, "compare_policies", False)
    if policies and args.full:
        parser.error("--compare-policies is for the 1% sample or --smoke")
    if not args.full and (args.hours is not None or args.until_end):
        parser.error("--hours and --until-end require --full")
    name = "full" if args.full else ("smoke" if args.smoke else "sample")
    spec = datasets.DATASETS[name]
    seconds = None
    if args.full:
        if args.until_end:
            spec = replace(spec, mu=1 << 24)
        else:
            seconds = (args.hours or 24)*3600
    trace = args.trace.expanduser().resolve() if args.trace else datasets.paths()[name]
    n, b, interval, capacity = schedule(spec)
    args.sizes = [1, 10] if args.smoke else [1, 10, 100, 1000]
    args.docmap_queries, args.buckets = (2 if args.smoke else 5), 4096
    print(args.network.note())
    print(f"{name} {trace}\n{args.threads} workers, 80/20 history, checked parallel ValMap and DocMap reads")
    if args.full:
        duration = "through the end" if seconds is None else f"for up to {seconds/3600:g} hours"
        print(f"Full English Wikipedia, optimized only, consecutive batches {duration}")
    elif policies:
        print(f"{n:,} batches each for Roost, one-server keep and reuse, {(n-1)//interval} rebuilds. "
              "New timings for all three policies, no saved baselines.")
    else:
        print(f"{n:,} optimized batches only, {(n-1)//interval} rebuilds")
    if name == "sample" and not policies:
        print(f"Reuse saved naive and one-server results for {PREFIX[name]:,} batches, "
              f"and one-server for all {n:,} batches")
    print(f"{capacity:,} padded snapshot entries, {spec.mu:,} buckets, "
          f"rebuild every {b*interval:,} appends, four exchanges per ordinary batch for Roost")
    if args.dry_run:
        return
    saved = {} if policies else baselines(spec)
    metadata = datasets.check_trace(spec, trace)
    out = common.output("enwiki-optimized-full" if args.full else "enwiki-rebuild")
    raw = out / "rebuild"
    raw.mkdir()
    if not args.smoke:
        bound = bounds.placement_bound(spec.mu)
        if not (bound["meets_target"] and spec.live <= capacity and capacity % 31 == 0
                and capacity+31*interval <= bound["max_live"] and interval <= bound["max_batches"]):
            raise ValueError("schedule outside placement bound")
        common.save(out / "bounds.json", bound)
    if name == "sample":
        common.save(raw / "baselines.json", saved)
    manifest = dict(stages=["rebuild"], completed=[], threads=args.threads, dataset=name,
                    trace=str(trace), input=metadata, matched_batches=PREFIX.get(name),
                    variant="policies" if policies else "optimized", baseline_sources=saved.get("source_sha256", {}),
                    mu=spec.mu, capacity=capacity, period=b*interval, budget_s=seconds)
    common.save(out / "manifest.json", manifest)
    cmd = command(common.build(out, class_group=False), trace, spec, raw, args)
    common.save(raw / "command.json", cmd)
    if args.full:
        elapsed, rows, status = continuous(cmd, raw, seconds, interval)
        n = sum(int(r["batches"]) for r in rows)
        manifest.update(status=status, batches=n, appends_in_completed_batches=b*n)
    else:
        elapsed, rows = common.execute(cmd, raw, "comparison")
    def summary(data, scope):
        if policies:
            return summarize(data, spec, args.threads, scope, POLICIES, policies=True)
        return compare(data, saved, spec, args.threads, scope)

    measured = summary(rows, "full")
    if args.full:
        common.write_summary(raw, rows, "verified-epochs.csv")
    else:
        with (raw / "matched.csv").open() as f:
            matched = summary(list(csv.DictReader(f)), "matched")
        if args.smoke and not policies:
            if verified_epochs(raw / "verified.csv", False, interval) != rows:
                raise ValueError("fixture counters disagree")
        else:
            measured = matched + measured
    live_reads.verify(raw, name, args, n)
    for r in measured:
        r.update(args.network.estimates(r))
    common.write_summary(out, measured, "rebuild-summary.csv")
    manifest.update(completed=["rebuild"], elapsed_s=elapsed)
    common.save(out / "manifest.json", manifest)
    report.publish(out, args.network)
    if policies:
        for label, net in (("lan", latency.Network(1, 10)), ("wan", latency.Network(80, 0.1))):
            (out / f"{label}.md").write_text(report.render([out], net))
    print((out / "report.md").read_text())
    print("Report", out / "report.md")
