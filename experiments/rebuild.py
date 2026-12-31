"""Matched ValMap replays with owner-supplied snapshots and deferred deletion."""
import csv
import math

from . import bounds, common, datasets, live_reads, report

VARIANTS = ("naive", "optimized", "one-server")
# Pinned histories. The fixture shortens the public period to force a rebuild.
# (ordinary batches, appends per batch, batches per epoch, padded snapshot size)
SCHEDULE = {"sample": (11437, 1000, 1000, 83886), "smoke": (4, 100, 2, 2604)}


def command(binary, trace, spec, out, args):
    n, b, interval, capacity = SCHEDULE[spec.name]
    cmd = [str(binary), "evaluate", "--variant", "rebuild", "--seed", "1",
           "--trace", str(trace), "--build-frac", "0.8", "--max-events", "0",
           "--batches", str(n if args.smoke else 0), "--b", str(b), "--theta", str(b // 100),
           "--val-every", str(b * interval), "--doc-spare", spec.spare,
           "--mu", str(spec.mu), "--optimized-capacity", str(capacity),
           "--kem", "class-group", "--bytes", "8157", "--pir", "frodo", "--checks", "1",
           "--one-s", "4", "--t", "8", "--record-threads", str(args.threads),
           "--out", str(out / "comparison.csv"), "--matched-out", str(out / "matched.csv"),
           *live_reads.options(out, args)]
    if args.naive_batches:
        cmd += ["--naive-batches", str(args.naive_batches)]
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


def summarize(rows, spec, threads, cap, matched):
    """Validate each epoch and charge a setup once per observed boundary."""
    total, _, interval, capacity = SCHEDULE[spec.name]
    if {r["variant"] for r in rows} != set(VARIANTS):
        raise ValueError("expected naive, optimized and one-server only")
    workloads = {}
    result = []
    for variant in VARIANTS:
        group = [r for r in rows if r["variant"] == variant]
        length = cap if matched or variant == "naive" else total
        if len(group) != (length + interval - 1) // interval:
            raise ValueError(f"incomplete epochs for {variant}")
        for i, r in enumerate(group):
            n = min(interval, length - i * interval)
            initial, writes, kills, live = (int(r[k]) for k in ("initial", "writes", "kills", "live"))
            work = (initial, writes, kills, live)
            kem = {"naive": "class-group", "optimized": "aes-256-gcm", "one-server": "none"}[variant]
            if (workloads.setdefault((i, n), work) != work or r["status"] != "ok"
                    or int(r["epoch"]) != i or int(r["mu"]) != spec.mu
                    or (i == 0 and initial != spec.live) or int(r["seed"]) != (1 ^ (i << 32))
                    or not 0 <= kills <= writes <= int(r["slots"]) == 31*n
                    or live != initial + writes - kills
                    or not int(r["checked"]) == int(r["read_rounds"]) == int(r["batches"]) == n
                    or r["read_mode"] != ("frodo" if variant == "one-server" else "concurrent")
                    or int(r["record_threads"]) != threads or int(r["payload_bytes"]) != 8157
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
        result.append(dict(scope="matched" if matched else "measured", variant=variant,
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


def launch(args, parser):
    name = "smoke" if args.smoke else "sample"
    spec = datasets.DATASETS[name]
    trace = args.trace.expanduser().resolve() if args.trace else datasets.paths()[name]
    n, b, interval, capacity = SCHEDULE[name]
    cap = min(args.naive_batches or n, n)
    args.sizes = [1, 10] if args.smoke else [1, 10, 100, 1000]
    args.docmap_queries, args.buckets = (2 if args.smoke else 5), 4096
    print(f"{name} {trace}\n{args.threads} workers, 80/20 history, {cap:,} naive, "
          f"{n:,} optimized and one-server batches, checked parallel ValMap and DocMap reads")
    print(f"{capacity:,} padded optimized entries, {spec.mu:,} buckets, "
          f"{(n-1)//interval} rebuilds every {b*interval:,} appends, four exchanges per ordinary batch")
    if args.dry_run:
        return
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
    manifest = dict(stages=["rebuild"], completed=[], threads=args.threads, dataset=name,
                    trace=str(trace), input=metadata, matched_batches=cap)
    common.save(out / "manifest.json", manifest)
    cmd = command(common.build(out), trace, spec, raw, args)
    common.save(raw / "command.json", cmd)
    elapsed, rows = common.execute(cmd, raw, "comparison")
    measured = summarize(rows, spec, args.threads, cap, False)
    with (raw / "matched.csv").open() as f:
        matched = summarize(list(csv.DictReader(f)), spec, args.threads, cap, True)
    live_reads.verify(raw, name, args, n)
    common.write_summary(out, matched + (measured if cap < n else []), "rebuild-summary.csv")
    manifest.update(completed=["rebuild"], elapsed_s=elapsed)
    common.save(out / "manifest.json", manifest)
    report.publish(out)
    print((out / "report.md").read_text())
    print("Report", out / "report.md")
