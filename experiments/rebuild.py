"""Matched ValMap replays with owner-supplied snapshots and deferred deletion."""
import csv
import json
import math

from . import bounds, common, datasets, live_reads, report

BASELINES = common.SAMPLES / "enwiki-rebuild-baselines.json"
PREFIX = {"sample": 10514, "smoke": 3}
# Pinned histories. The fixture shortens the public period to force a rebuild.
# (ordinary batches, appends per batch, batches per epoch, padded snapshot size)
SCHEDULE = {"sample": (11437, 1000, 1000, 83886), "smoke": (4, 100, 2, 2604)}


def command(binary, trace, spec, out, args):
    n, b, interval, capacity = SCHEDULE[spec.name]
    cmd = [str(binary), "evaluate", "--variant", "optimized", "--seed", "1",
           "--trace", str(trace), "--build-frac", "0.8", "--max-events", "0",
           "--batches", str(n if args.smoke else 0), "--b", str(b), "--theta", str(b // 100),
           "--val-every", str(b * interval), "--doc-spare", spec.spare,
           "--mu", str(spec.mu), "--optimized-capacity", str(capacity),
           "--bytes", "8157", "--pir", "frodo", "--checks", "1",
           "--record-threads", str(args.threads),
           "--matched-batches", str(PREFIX[spec.name]),
           "--out", str(out / "comparison.csv"), "--matched-out", str(out / "matched.csv"),
           *live_reads.options(out, args)]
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


def summarize(rows, spec, threads, scope, variants):
    """Compare identical epochs and charge a setup once per observed boundary."""
    total, _, interval, capacity = SCHEDULE[spec.name]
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
                "one-server": ("none", "frodo", "", 4, 8192),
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
        def count(key, start=0):
            return sum(int(r[key]) for r in group[start:])
        if spec.name == "sample" and length == total and (count("writes"), count("kills")) != (282247, 268485):
            raise ValueError("unexpected 1% workload totals")
        initial = float(group[0]["setup_s"])
        rebuild = sum(float(r["setup_s"]) for r in group[1:])
        write = sum(float(r["write_s"]) for r in group)
        read = sum(float(r["read_s"]) for r in group)
        opt = variant == "optimized"
        result.append(dict(scope=scope, variant=variant, source="new" if opt else "saved",
                           batches=length, writes=count("writes"), kills=count("kills"),
                           initial_s=initial, rebuilds=len(group)-1, rebuild_s=rebuild,
                           write_s=write, read_s=read, write_ms=1000*write/length,
                           write_with_rebuild_ms=1000*(write+rebuild)/length,
                           read_ms=1000*read/length, total_s=initial+rebuild+write+read,
                           write_rounds=count("write_rounds"),
                           rebuild_rounds=count("setup_rounds", 1) if opt else "",
                           amortized_rounds=(count("write_rounds")+count("setup_rounds", 1))/length if opt else "",
                           rebuild_owner_bytes=count("setup_owner_bytes", 1) if opt else "",
                           rebuild_control_bytes=count("setup_control_bytes", 1) if opt else "",
                           buffer_peak=max(max(int(r["setup_peak"]), int(r["buffer_peak"])) for r in group) if opt else ""))
    return result


def baselines(spec):
    """Fail before building if the bundled measurements do not match the pinned replay."""
    if spec.name == "smoke":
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


def launch(args, parser):
    name = "smoke" if args.smoke else "sample"
    spec = datasets.DATASETS[name]
    trace = args.trace.expanduser().resolve() if args.trace else datasets.paths()[name]
    n, b, interval, capacity = SCHEDULE[name]
    cap = PREFIX[name]
    args.sizes = [1, 10] if args.smoke else [1, 10, 100, 1000]
    args.docmap_queries, args.buckets = (2 if args.smoke else 5), 4096
    print(f"{name} {trace}\n{args.threads} workers, 80/20 history, {n:,} optimized batches only, "
          "checked parallel ValMap and DocMap reads")
    if not args.smoke:
        print(f"Reuse saved naive and one-server results for {cap:,} batches, "
              f"and one-server for all {n:,} batches")
    print(f"{capacity:,} padded optimized entries, {spec.mu:,} buckets, "
          f"{(n-1)//interval} rebuilds every {b*interval:,} appends, four exchanges per ordinary batch")
    if args.dry_run:
        return
    saved = baselines(spec)
    metadata = datasets.check_trace(spec, trace)
    out = common.output("enwiki-rebuild")
    raw = out / "rebuild"
    raw.mkdir()
    if not args.smoke:
        bound = bounds.placement_bound(spec.mu)
        if not (bound["meets_target"] and capacity+31*interval <= bound["max_live"]
                and interval <= bound["max_batches"]):
            raise ValueError("schedule outside placement bound")
        common.save(out / "bounds.json", bound)
        common.save(raw / "baselines.json", saved)
    manifest = dict(stages=["rebuild"], completed=[], threads=args.threads, dataset=name,
                    trace=str(trace), input=metadata, matched_batches=cap,
                    variant="optimized", baseline_sources=saved.get("source_sha256", {}))
    common.save(out / "manifest.json", manifest)
    cmd = command(common.build(out, class_group=False), trace, spec, raw, args)
    common.save(raw / "command.json", cmd)
    elapsed, rows = common.execute(cmd, raw, "comparison")
    measured = compare(rows, saved, spec, args.threads, "full")
    with (raw / "matched.csv").open() as f:
        matched = compare(list(csv.DictReader(f)), saved, spec, args.threads, "matched")
    live_reads.verify(raw, name, args, n)
    common.write_summary(out, (measured if args.smoke else matched + measured), "rebuild-summary.csv")
    manifest.update(completed=["rebuild"], elapsed_s=elapsed)
    common.save(out / "manifest.json", manifest)
    report.publish(out)
    print((out / "report.md").read_text())
    print("Report", out / "report.md")
