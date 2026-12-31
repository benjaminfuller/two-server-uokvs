"""Nested samples and pilot-based selection under a time budget."""
import gzip
import hashlib
import json
import math
import os
import time

from .report import publish
from .calibration import run, totals
from .common import RESERVE, SAMPLES, VARIANTS, build, ensure_trace, output


def extract(out, manifest):
    """Recreate nested, whole-article samples before the global time split."""
    body = gzip.decompress(ensure_trace().read_bytes())
    docs = {int(row.split(b"\t", 3)[2]) for row in body.splitlines()}
    order = []
    for source in manifest["sources"]:
        ids = [d for d in docs if source["first"] <= d <= source["last"]]
        order.extend(sorted(ids, key=lambda d: hashlib.sha256(f"enwiki/{d}".encode()).digest()))
    if len(order) != len(docs) or len(set(order)) != len(docs):
        raise ValueError("invalid source ranges")
    traces = {}
    for size in manifest["samples"]:
        n = size["articles"]
        keep = set(order[:n])
        rows = [row for row in body.splitlines(keepends=True) if int(row.split(b"\t", 3)[2]) in keep]
        data = b"".join(rows)
        if (len(keep) != n or len(rows) != size["events"]
                or hashlib.sha256(data).hexdigest() != size["sha256"]):
            raise ValueError(f"trace mismatch for {n} articles")
        if out is not None:
            path = out / f"enwiki-{n}.tsv"
            path.write_bytes(b"# t\top\tdoc\towner\tlen\tadded\tremoved\n" + data)
            traces[n] = path
    return traces


def project(spec, rates, limits):
    elapsed = 0
    offset = 0
    for e in spec["epochs"]:
        rate = rates[e["mu"]]
        elapsed += rate["fixed_s"]
        for v in VARIANTS:
            count = min(e["batches"], max(0, limits[v] - offset))
            elapsed += rate["batch_s"][v] * count
        offset += e["batches"]
    return elapsed


def fit(spec, rates, budget, minimum):
    total = totals(spec)
    full = dict.fromkeys(VARIANTS, total)
    if project(spec, rates, full) <= budget:
        return full
    limits = dict.fromkeys(VARIANTS, min(total, minimum))
    limits["waves"] = total
    if project(spec, rates, limits) > budget:
        return None
    # Complete the cheaper baseline first, spending any remainder on the other.
    def cost(v):
        return sum(e["batches"] * rates[e["mu"]]["batch_s"][v] for e in spec["epochs"])
    for v in sorted(("naive", "one-server"), key=cost):
        lo, hi = limits[v], total
        while lo < hi:
            mid = (lo + hi + 1) // 2
            if project(spec, rates, {**limits, v: mid}) <= budget:
                lo = mid
            else:
                hi = mid - 1
        limits[v] = lo
    return limits


def arguments(parser):
    parser.add_argument("mode", nargs="?", default="auto", metavar="auto|estimate|prepare|ARTICLES",
                        help="prepare only verifies or generates data, auto calibrates and runs, "
                             "estimate only calibrates, a page count skips calibration")
    parser.add_argument("--threads", type=int, default=os.getenv("EVAL_RECORD_THREADS", "96"))
    parser.add_argument("--hours", type=float, default=24, help="planning budget including pilots and build")
    parser.add_argument("--min-baseline-batches", type=int, default=100,
                        help="minimum common prefix for automatic selection (default 100)")
    parser.add_argument("--full-only", action="store_true", help="require full coverage for all variants")


def launch(args, parser):
    start = time.monotonic()
    manifest = json.loads((SAMPLES / "enwiki-parallel.json").read_text())
    sizes = {str(s["articles"]): s for s in manifest["samples"]}
    if args.mode not in ("auto", "estimate", "prepare", *sizes):
        parser.error(f"select auto, estimate, prepare or one of {', '.join(sizes)}")
    if args.mode == "prepare":
        extract(None, manifest)
        print(f"Verified {len(sizes)} sample sizes, up to {max(map(int, sizes)):,} articles.")
        return
    if args.min_baseline_batches < 1 or args.threads < 1 or not math.isfinite(args.hours) or args.hours <= 0:
        parser.error("threads, baseline batches and hours must be positive")
    out = output("enwiki-parallel")
    traces = extract(out, manifest)
    binary = build(out)
    limits = None
    choice = args.mode
    if choice in ("auto", "estimate"):
        rates = {}
        # Use the largest article sample for each distinct table size.
        pilots = {}
        for spec in sorted(sizes.values(), key=lambda s: s["articles"]):
            for epoch in spec["epochs"]:
                pilots[epoch["mu"]] = spec
        for mu, spec in sorted(pilots.items()):
            rates[mu] = run(binary, traces[spec["articles"]], spec, args.threads, out, mu)
            print(f"{mu} buckets, seconds per batch {rates[mu]['batch_s']}", flush=True)
        elapsed = time.monotonic() - start
        budget = max(0, args.hours * 3600 - elapsed) * (1 - RESERVE)
        forecast = {n: project(s, rates, dict.fromkeys(VARIANTS, totals(s))) for n, s in sizes.items()}
        choice = None
        for n in sorted(sizes, key=int, reverse=True):
            minimum = totals(sizes[n]) if args.full_only else args.min_baseline_batches
            limits = fit(sizes[n], rates, budget, minimum)
            if limits:
                choice = n
                break
        plan = dict(threads=args.threads, hours=args.hours, elapsed_s=elapsed, rates=rates,
                    budget_s=budget, full_replay_s=forecast, recommended_articles=choice,
                    batches=limits, planned_s=project(sizes[choice], rates, limits) if limits else None)
        (out / "plan.json").write_text(json.dumps(plan, indent=2) + "\n")
        for n, seconds in forecast.items():
            print(f"{n} articles, projected full three-way replay {seconds/3600:.2f} h")
        print(f"After build, pilots and {RESERVE:.0%} reserve, {budget/3600:.2f} h available. "
              f"Recommended articles = {choice}, batches = {limits}", flush=True)
        if args.mode == "estimate":
            return
        if choice is None:
            raise SystemExit("No bundled sample fits the remaining budget. See plan.json.")
    limits = limits or dict.fromkeys(VARIANTS, totals(sizes[choice]))
    print(f"Running {choice} articles with {args.threads} workers, batches = {limits}", flush=True)
    run(binary, traces[int(choice)], sizes[choice], args.threads, out, limits=limits)
    publish(out, args.network)
    print(f"Total elapsed {(time.monotonic()-start)/3600:.2f} h. Output in {out}")
