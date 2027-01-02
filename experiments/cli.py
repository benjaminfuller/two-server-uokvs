"""Reproduce the two-server Wikipedia results and supporting experiments."""
import argparse
import math
import os
from pathlib import Path
import subprocess
import sys

from .latency import Network
from . import bounds, common, datasets, docmap, rebuild, replay, report, subset, sweep, valmap

READS = {"valmap": valmap, "docmap": docmap}
STAGES = ("baseline", "continuous")
SUITES = ("sim", "bench", "ring", "compare", "evaluate", "mkse", "enwiki-64",
          "enwiki-evaluate", "enwiki-mkse", "enwiki", "all")


def positive(value):
    n = int(value)
    if n < 1:
        raise argparse.ArgumentTypeError("expected a positive integer")
    return n


def hours(value):
    n = float(value)
    if not math.isfinite(n) or n <= 0:
        raise argparse.ArgumentTypeError("expected a positive duration in hours")
    return n


def experiment_options(p, command):
    paper = command == "paper"
    standalone = command in READS
    smoke = command == "smoke"
    p.set_defaults(stages=["baseline"] if smoke else [command], smoke=smoke,
                   dataset="sample" if command == "valmap" else "both")
    p.add_argument("--threads", type=positive, default=8 if smoke else 96,
                   help="total workers (default %(default)s)")
    p.add_argument("--dry-run", action="store_true", help="print plan without reading inputs or building")
    if paper:
        p.add_argument("--stages", choices=STAGES, nargs="+", default=list(STAGES),
                       help="run selected stages once, in the listed order (default all)")
        p.add_argument("--hours", type=hours, default=24, help="continuous replay deadline in hours")
        p.add_argument("--baseline-hours", type=hours, default=24, help="planning budget for the comparison")
        p.add_argument("--naive-batches", type=positive, help="optional cap on walk batches")
    if standalone:
        source = p.add_mutually_exclusive_group()
        source.add_argument("--dataset", choices=("sample", "full", "both"), help="default %(default)s")
        source.add_argument("--smoke", action="store_true", help="use the 64-article fixture")
        p.add_argument("--trace", type=Path, help="sample TSV")
        p.add_argument("--full-trace", type=Path, help="full TSV")
        p.add_argument("--check-only", action="store_true", help="verify cached inputs and exit")
    if command == "valmap":
        p.add_argument("--after", type=Path, metavar="CONTINUOUS_DIR", help="wait for verified updates")
    if command == "docmap":
        p.add_argument("--after-reads", type=Path, metavar="VALMAP_DIR", help="wait for full ValMap reads")
    if command == "valmap":
        g = p.add_argument_group("ValMap")
        g.add_argument("--queries", dest="valmap_queries",
                       type=positive, help="lookups per mode (default 100, smoke 3)")
        g.add_argument("--warmup", type=int, help="excluded lookups per mode (default 5, smoke 1)")
        g.add_argument("--variant", choices=("all", *common.VARIANTS),
                       help="read layouts (default all on sample, waves on full)")
    if command != "valmap":
        g = p.add_argument_group("DocMap")
        g.add_argument("--queries" if standalone else "--docmap-queries", dest="docmap_queries",
                       type=positive, help="trials per size (default 5, smoke 2)")
        g.add_argument("--sizes", help="document counts (default 1,10,100,1000)")
        g.add_argument("--buckets", type=positive, default=4096, help="buckets per layout (default 4096)")
    if command == "docmap":
        g.add_argument("--frodo-sample", action="store_true", help="add sample FrodoPIR on trial zero")


def parser():
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="command", required=True, metavar="COMMAND")
    for name, description in (
        ("smoke", "check updates and parallel reads on 64 bundled articles"),
        ("paper", "compare layouts on 1% and replay full history with parallel reads"),
        ("rebuild", "run four-round placement on 1% or full English Wikipedia"),
        ("prepare", "resume history preparation and select the 1% sample"),
        ("valmap", "diagnose ValMap reads on a cached base"),
        ("docmap", "diagnose DocMap reads on a cached base"),
        ("report", "print Markdown from saved results without running experiments"),
        ("bounds", "print placement bounds for the paper schedule"),
        ("sweep", "calibrate or run nested samples of 527–5,632 articles"),
        ("subset", "calibrate or run the 30,000-article comparison"),
        ("suite", "run supporting simulations and microbenchmarks"),
    ):
        cmd = sub.add_parser(name, help=description.replace("%", "%%"), description=description)
        if name in ("paper", "smoke", "report", "rebuild", "sweep", "subset", *READS):
            cmd.add_argument("--rtt-ms", type=float, help="network round trip in ms (default 1)")
            cmd.add_argument("--gbps", type=float, help="aggregate link rate in Gbit/s (default 10)")
        if name in ("paper", "smoke", *READS):
            experiment_options(cmd, name)
        elif name == "rebuild":
            cmd.add_argument("--threads", type=positive, default=96)
            cmd.add_argument("--dry-run", action="store_true", help="print plan without reading inputs or building")
            cmd.add_argument("--compare-policies", action="store_true",
                             help="measure Roost and single-server keep and reuse on identical batches")
            sources = cmd.add_mutually_exclusive_group()
            sources.add_argument("--smoke", action="store_true", help="exercise one rebuild on 64 articles")
            sources.add_argument("--full", action="store_true", help="use the cached full English Wikipedia history")
            cmd.add_argument("--trace", type=Path, help="override the selected cached TSV path")
            limit = cmd.add_mutually_exclusive_group()
            limit.add_argument("--hours", type=hours, help="full replay deadline in hours (default 24)")
            limit.add_argument("--until-end", action="store_true", help="full replay without a deadline, larger table")
            cmd.set_defaults(launch=rebuild.launch)
        elif name == "prepare":
            cmd.add_argument("--check", action="store_true", help="check range reuse without importing")
        elif name == "report":
            cmd.add_argument("directories", type=Path, nargs="+")
        elif name == "suite":
            cmd.add_argument("family", choices=SUITES)
        elif name in ("subset", "sweep"):
            module = subset if name == "subset" else sweep
            module.arguments(cmd)
            cmd.set_defaults(launch=module.launch)
    return p


def plan(args):
    if len(set(args.stages)) != len(args.stages):
        raise ValueError("select each stage only once")
    paths = datasets.paths()
    names = ("smoke",) if args.smoke else (("sample", "full") if args.dataset == "both" else (args.dataset,))
    for name, option in (("sample", "trace"), ("full", "full_trace")):
        override = getattr(args, option, None)
        if override:
            if name not in names:
                raise ValueError("use --trace with sample and --full-trace with full")
            paths[name] = override.expanduser().resolve()
    if (not args.smoke and any(stage in READS for stage in args.stages)
            and os.environ.get("ENWIKI_DATE", datasets.DATE) != datasets.DATE):
        raise ValueError(f"read benchmarks require the {datasets.DATE} history")
    if "valmap" in args.stages:
        args.valmap_queries = args.valmap_queries or (3 if args.smoke else 100)
        if args.warmup is None:
            args.warmup = 1 if args.smoke else 5
        if args.warmup < 0:
            raise ValueError("warmup must be nonnegative")
    if args.command != "valmap":
        args.docmap_queries = args.docmap_queries or (2 if args.smoke else 5)
        if args.command == "smoke" and args.docmap_queries > 3:
            raise ValueError("use at most three trials for the short fixture")
        if args.buckets < 3:
            raise ValueError("use at least three buckets")
        if getattr(args, "frodo_sample", False) and names == ("full",):
            raise ValueError("--frodo-sample requires sample or smoke")
        sizes = args.sizes or ("1,10" if args.smoke else "1,10,100,1000")
        args.sizes = [int(d) for d in sizes.split(",")]
        if (len(set(args.sizes)) != len(args.sizes) or min(args.sizes) < 1
                or max(args.sizes) > min(docmap.BASE_DOCS[n] for n in names)):
            raise ValueError("use distinct positive result sizes within the selected base")
    print(f"Workers {args.threads}")
    if args.command in ("paper", "smoke"):
        print("  Checked ValMap lookup per batch with concurrent DPF or one-server FrodoPIR")
    if args.command != "valmap":
        print(f"  Parallel DocMap trials={args.docmap_queries} sizes={args.sizes} buckets={args.buckets}")
    for stage in args.stages:
        if args.command == "smoke":
            print("  64 articles, four update batches, all three layouts")
        elif stage == "baseline":
            print(f"  baseline   1% comparison, {args.baseline_hours:g} h planning budget, "
                  f"walk cap {args.naive_batches or 'auto'}")
        elif stage == "continuous":
            print(f"  continuous full history, waves, {args.hours:g} h deadline")
        elif stage == "valmap":
            layouts = ", ".join(f"{n}={valmap.layout(n, args.variant)}" for n in names)
            print(f"  valmap     trials={args.valmap_queries} warmups={args.warmup} {layouts}")
    for name in names:
        print(f"  {name:<10} {paths[name]}", flush=True)
    return {name: paths[name] for name in names}


def experiment(args, argv):
    paths = plan(args)
    updates = args.command == "paper"
    if updates:
        print("Missing histories will be imported. Completed ranges are reused.", flush=True)
    if args.dry_run:
        return
    if updates:
        schedule = bounds.schedule()
        if not all(b["meets_target"] for b in schedule):
            raise ValueError("placement bound check failed")
        _, _, stats = datasets.prepare()
    jobs = []
    if args.command == "smoke":
        datasets.check_trace(datasets.DATASETS["smoke"], paths["smoke"])
    if args.command in READS:
        for name, path in paths.items():
            spec = datasets.DATASETS[name]
            jobs.append((spec, path, datasets.check_trace(spec, path)))
    if getattr(args, "check_only", False):
        return
    if getattr(args, "after", None):
        valmap.wait_for_replay(args.after.expanduser().resolve())
    if getattr(args, "after_reads", None):
        docmap.wait_for_reads(args.after_reads.expanduser().resolve())

    label = {"valmap": "enwiki-reads", "docmap": "enwiki-docmap"}.get(args.command, args.command)
    out = common.output(label)
    manifest = dict(argv=argv, stages=args.stages, threads=args.threads, completed=[],
                    inputs={name: str(path) for name, path in paths.items()})
    if args.command in ("paper", "smoke"):
        manifest["reads"] = dict(valmap="concurrent DPF or one-server FrodoPIR",
                                 docmap="concurrent DPF", sizes=args.sizes,
                                 trials=args.docmap_queries, buckets=args.buckets)
    if updates:
        common.save(out / "bounds.json", schedule)
        common.save(out / "history.json", stats)
    common.save(out / "manifest.json", manifest)
    binary = common.build(out)
    for stage in args.stages:
        print(f"Starting {stage}", flush=True)
        target = out / stage
        if args.command == "smoke":
            replay.smoke(binary, paths["smoke"], target, args)
        elif stage == "baseline":
            replay.compare(binary, paths["sample"], target, args)
        elif stage == "continuous":
            replay.continuous(binary, paths["full"], target, args)
        else:
            target = out
            rows = []
            for spec, trace, metadata in jobs:
                rows.extend(READS[stage].run(binary, spec, trace, metadata, target / spec.name, args))
            common.write_summary(target, rows, network=args.network)
        manifest["completed"].append(stage)
        common.save(out / "manifest.json", manifest)
        report.publish(out, args.network)
    print("Report", out / "report.md")


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    p = parser()
    args = p.parse_args(argv)
    args.network = None
    if hasattr(args, "rtt_ms") and (args.command != "report" or args.rtt_ms is not None or args.gbps is not None):
        try:
            args.network = Network(1 if args.rtt_ms is None else args.rtt_ms,
                                   10 if args.gbps is None else args.gbps)
        except ValueError as exc:
            p.error(str(exc))
    if args.command == "report":
        try:
            print(report.render(args.directories, args.network))
        except (OSError, ValueError, KeyError) as exc:
            p.error(str(exc))
        return
    original = Path.cwd()
    os.chdir(common.ROOT)
    old_mask = os.umask(0o077)
    try:
        if args.command == "prepare":
            datasets.prepare(args.check)
        elif args.command == "bounds":
            for row in bounds.schedule():
                print(row)
        elif args.command == "suite":
            env = dict(os.environ, ONLY="" if args.family == "all" else args.family)
            if args.family == "enwiki" and not (env.get("ENWIKI_DUMP_DIR") or env.get("ENWIKI_TRACE")):
                env.setdefault("ENWIKI_DATE", datasets.DATE)
                env.setdefault("TRACES", str(datasets.history_root()))
            subprocess.run(["bash", "experiments/suite.sh"], env=env, check=True)
        elif hasattr(args, "launch"):
            args.launch(args, p)
        else:
            experiment(args, argv)
    except (OSError, ValueError) as exc:
        p.error(str(exc))
    finally:
        os.umask(old_mask)
        os.chdir(original)
