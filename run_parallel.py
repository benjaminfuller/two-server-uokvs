#!/usr/bin/env python3
"""Prepare and run the English Wikipedia comparison on a multicore host."""

import argparse
import csv
import gzip
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent
SAMPLES = ROOT / "samples"
VARIANTS = ("naive", "one-server", "waves")
PILOT = 4
RESERVE = 0.20


def ensure_trace():
    """Keep the cached path offline and install import tools only on a cache miss."""
    target = SAMPLES / "enwiki-parallel.tsv.gz"
    if target.is_file():
        return target

    generate("rebuild_enwiki_parallel.py")
    return target


def generate(script, *options):
    data = ROOT.parent / "updatable-okvs" / "data"
    if not (data / "enwiki_trace.py").is_file():
        raise SystemExit(f"Missing {data / 'enwiki_trace.py'}. Check out the matching updatable-okvs sibling.")

    def has_tokenizer(python):
        return subprocess.run([python, "-c", "import nltk, tqdm"], stderr=subprocess.DEVNULL).returncode == 0

    python = os.getenv("PYTHON") or sys.executable
    if not has_tokenizer(python):
        venv = ROOT / "traces" / ".enwiki-venv"
        interpreter = venv / "bin" / "python"
        if not interpreter.is_file():
            subprocess.run([python, "-m", "venv", venv], check=True)
        python = interpreter
        if not has_tokenizer(python):
            subprocess.run([python, "-m", "pip", "install", "-r", data / "requirements.txt"], check=True)
    subprocess.run([python, "-B", SAMPLES / script, *options], check=True)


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


def build(out):
    os.environ.setdefault("RUSTC_BOOTSTRAP", "1")
    os.environ.setdefault("RUSTFLAGS", "-C target-cpu=native")
    if platform.system() == "Darwin" and shutil.which("brew"):
        prefix = subprocess.check_output(["brew", "--prefix"], text=True).strip()
        ssl = subprocess.check_output(["brew", "--prefix", "openssl@3"], text=True).strip()
        for key, paths in [("CMAKE_PREFIX_PATH", [ssl, prefix]),
                           ("LIBRARY_PATH", [prefix + "/lib", ssl + "/lib"])]:
            os.environ[key] = os.pathsep.join(paths + ([os.environ[key]] if key in os.environ else []))
    with (out / "machine.txt").open("w") as f:
        print(platform.uname(), os.environ["RUSTFLAGS"], flush=True, file=f)
        subprocess.run(["rustc", "--version"], stdout=f, check=True)
        if shutil.which("lscpu"):
            subprocess.run(["lscpu"], stdout=f, check=False)
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "mkse2",
                    "--features", "class-group"], check=True)
    return Path(os.getenv("CARGO_TARGET_DIR", "target")).resolve() / "release" / "mkse2"


def totals(spec):
    return sum(e["batches"] for e in spec["epochs"])


def validate(rows, spec, threads, pilot_mu, limits, per_epoch=None):
    if any(r["variant"] not in VARIANTS for r in rows):
        raise ValueError("unexpected variant")
    for variant in VARIANTS:
        group = [r for r in rows if r["variant"] == variant]
        remaining = PILOT if pilot_mu else limits[variant]
        for i, r in enumerate(group):
            epoch = spec["epochs"][i]
            count = min(remaining, epoch["batches"])
            if per_epoch is not None:
                count = min(count, per_epoch)
            if (not remaining or int(r["epoch"]) != epoch["epoch"] or int(r["batches"]) != count
                    or int(r["mu"]) != (pilot_mu or epoch["mu"]) or int(r["initial"]) != epoch["initial"]):
                raise ValueError(f"unexpected workload for {variant} in epoch {i}")
            if (r["status"] != "ok" or int(r["checked"]) != count or int(r["read_rounds"]) != count
                    or int(r["payload_bytes"]) != 8157):
                raise ValueError(f"failed replay or read check for {variant}")
            if variant != "one-server" and (r["kem"] != "class-group" or int(r["record_threads"]) != threads):
                raise ValueError(f"unexpected KEM or worker count for {variant}")
            if variant == "waves" and int(r["write_rounds"]) != 14 * count:
                raise ValueError("unexpected wave round count")
            if count == epoch["batches"] and any(int(r[k]) != epoch[k] for k in ("writes", "kills")):
                raise ValueError(f"unexpected writes for {variant} in epoch {i}")
            remaining -= count
        if remaining:
            raise ValueError(f"incomplete replay for {variant}")


def evaluation_command(binary, trace, threads, csv_path, batches=0, *, bounded=False, doc_spare="32"):
    cmd = [str(binary), "evaluate", "--variant", "all", "--seed", "1", "--trace", str(trace),
           "--build-frac", "0.8", "--batches", str(batches), "--max-events", "0",
           "--b", "1000" if bounded else "100", "--theta", "10" if bounded else "1",
           "--doc-spare", doc_spare, "--kem", "class-group",
           "--bytes", "8157", "--pir", "frodo", "--checks", "1", "--one-s", "4",
           "--wave-rounds", "14", "--t", "8", "--load", "0.45", "--record-threads", str(threads),
           "--out", str(csv_path)]
    if bounded:
        cmd.append("--bounded-waves")
    return cmd


def execute(cmd, out, stem):
    start = time.monotonic()
    with (out / f"{stem}.log").open("w") as log:
        print(json.dumps(cmd), file=log, flush=True)
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as child:
            for line in child.stdout:
                print(line, end="", flush=True)
                print(line, end="", file=log, flush=True)
            if child.wait():
                raise subprocess.CalledProcessError(child.returncode, cmd)
    elapsed = time.monotonic() - start
    with (out / f"{stem}.csv").open() as f:
        rows = list(csv.DictReader(f))
    return elapsed, rows


def run(binary, trace, spec, threads, out, pilot_mu=None, limits=None, *, bounded=False):
    stem = f"pilot-{pilot_mu}" if pilot_mu else "comparison"
    csv_path = out / f"{stem}.csv"
    cmd = evaluation_command(binary, trace, threads, csv_path, PILOT if pilot_mu else 0, bounded=bounded)
    if pilot_mu:
        cmd.extend(["--mu", str(pilot_mu)])
    else:
        cmd.extend(["--naive-batches", str(limits["naive"]), "--one-batches", str(limits["one-server"]),
                    "--matched-out", str(out / "matched.csv")])
    elapsed, rows = execute(cmd, out, stem)
    validate(rows, spec, threads, pilot_mu, limits)
    print(f"{stem} verified all three variants in {elapsed:.1f}s", flush=True)
    if pilot_mu:
        rates = {r["variant"]: (float(r["write_s"]) + float(r["read_s"])) / PILOT for r in rows}
        # Charge all three setups even when a baseline skips a later epoch.
        return {"fixed_s": max(0, elapsed - PILOT * sum(rates.values())), "batch_s": rates}
    with (out / "matched.csv").open() as f:
        matched = list(csv.DictReader(f))
    validate(matched, spec, threads, None, dict.fromkeys(VARIANTS, min(limits.values())))
    for epoch in {r["epoch"] for r in matched}:
        counts = {(r["batches"], r["writes"], r["kills"], r["live"]) for r in matched if r["epoch"] == epoch}
        if len(counts) != 1:
            raise ValueError(f"unmatched prefix in epoch {epoch}")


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


def main():
    os.chdir(ROOT)
    start = time.monotonic()
    manifest = json.loads((SAMPLES / "enwiki-parallel.json").read_text())
    sizes = {str(s["articles"]): s for s in manifest["samples"]}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", nargs="?", default="auto", choices=["auto", "estimate", "prepare", *sizes],
                        help="prepare only verifies or generates data, auto calibrates and runs, "
                             "estimate only calibrates, a page count skips calibration")
    parser.add_argument("--threads", type=int, default=os.getenv("EVAL_RECORD_THREADS", "96"))
    parser.add_argument("--hours", type=float, default=24, help="planning budget including pilots and build")
    parser.add_argument("--min-baseline-batches", type=int, default=100,
                        help="minimum common prefix for automatic selection (default 100)")
    parser.add_argument("--full-only", action="store_true", help="require full coverage for all variants")
    args = parser.parse_args()
    if args.mode == "prepare":
        extract(None, manifest)
        print(f"Verified {len(sizes)} sample sizes, up to {max(map(int, sizes)):,} articles.")
        return
    if args.min_baseline_batches < 1 or args.threads < 1 or not math.isfinite(args.hours) or args.hours <= 0:
        parser.error("threads, baseline batches and hours must be positive")
    out = Path(os.getenv("OUT_ROOT", "results")).resolve() / time.strftime("enwiki-parallel-%Y%m%d-%H%M%S")
    out.mkdir(parents=True)
    print(f"Results in {out}", flush=True)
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
    print(f"Total elapsed {(time.monotonic()-start)/3600:.2f} h. Output in {out}")


if __name__ == "__main__":
    main()
