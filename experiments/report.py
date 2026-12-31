"""Render published summaries. Never infer success from a raw log or query CSV."""
import csv
import json
from pathlib import Path

from .common import VARIANTS


def table(title, columns, rows):
    return [f"### {title}", "", "| " + " | ".join(columns) + " |",
            "|" + "---|" * len(columns),
            *("| " + " | ".join(map(str, row)) + " |" for row in rows), ""]


def matched(path):
    with path.open() as f:
        rows = list(csv.DictReader(f))
    groups = {v: [] for v in VARIANTS}
    for r in rows:
        if r["status"] != "ok" or int(r["checked"]) != int(r["batches"]):
            raise ValueError(f"unchecked batch in {path}")
        groups[r["variant"]].append(r)
    workloads = {tuple(tuple(r[k] for k in ("epoch", "batches", "writes", "kills", "live"))
                       for r in group) for group in groups.values()}
    if len(workloads) != 1 or not rows:
        raise ValueError(f"inconsistent matched prefixes in {path}")
    plan = path.with_name("plan.json")
    if plan.exists():
        limits = json.loads(plan.read_text()).get("batches")
        if limits and sum(int(r["batches"]) for r in groups["waves"]) != min(limits.values()):
            raise ValueError(f"incomplete matched prefix in {path}")
    results = []
    for variant, group in groups.items():
        n = sum(int(r["batches"]) for r in group)
        if n <= 0:
            raise ValueError(f"empty replay in {path}")
        write, read = [sum(float(r[k]) for r in group) * 1000 / n for k in ("write_s", "read_s")]
        mode = group[0].get("read_mode", "unrecorded")
        results.append((variant, f"{n:,}", f"{write:.2f}", f"{read:.2f}", mode))
    return table("Matched update prefix", ["Layout", "Batches", "Write ms/batch", "ValMap ms/batch", "Read mode"], results)


def continuous(path):
    r = json.loads(path.read_text())
    if r["status"] not in ("timed-prefix", "complete-history") or r["batches"] <= 0:
        raise ValueError(f"no verified replay in {path}")
    return ["### Continuous four-wave updates", "",
            f"Average write time was {1000*r['write_s']/r['batches']:.2f} ms per batch. "
            f"Average ValMap read time was {1000*r['read_s']/r['batches']:.2f} ms per batch.", "",
            f"{r['status']} in {r['elapsed_s']/3600:.2f} h with {r['batches']:,} verified batches, "
            f"{r['appends_in_completed_batches']:,} appends and {r['writes']:,} writes. "
            f"Peak buffer occupancy was {max(e['observed_peak'] for e in r['epochs'])} slots.", ""]


def reads(path):
    with path.open() as f:
        rows = list(csv.DictReader(f))
    if not rows or any(int(r["queries"]) < 1 for r in rows):
        raise ValueError(f"empty read results in {path}")
    docs = "docs" in rows[0]
    key = "docs" if docs else "variant"
    columns = ["Data", "Docs" if docs else "Layout", "Mode", "Trials", "Mean ms",
               "Server ms", "Upload MB", "Download MB"]
    return table("DocMap" if docs else "ValMap", columns, [
        [r["dataset"], r[key], r["mode"], r["queries"], f"{float(r['wall_ms']):.2f}",
         f"{float(r['server_wall_ms']):.2f}", f"{float(r['up_bytes'])/1e6:.4f}",
         f"{float(r['down_bytes'])/1e6:.4f}"] for r in rows])


def rebuild(root):
    with (root / "rebuild-summary.csv").open() as f:
        rows = list(csv.DictReader(f))
    lines = []
    saved = root / "rebuild" / "baselines.json"
    three = {"naive", "one-server", "optimized"}
    if saved.is_file():
        sections = [("matched", "Matched prefix", three),
                    ("full", "Complete replay", {"one-server", "optimized"})]
        lines += ["Only optimized placement ran here. Saved timings come from the original "
                  "96-worker walk and the one-server backend with its own worker pool. "
                  "The old replay did not record the read mode. Compare writes separately "
                  "from replay reads and totals.", ""]
    elif rows and "source" in rows[0]:
        sections = [("full", "Optimized fixture", {"optimized"})]
    else:
        # Reports from the original three-way runner remain readable offline.
        sections = [("matched", "Same updates", three)]
        if any(r["scope"] == "measured" for r in rows):
            sections.append(("measured", "All measured batches, unequal lengths", three))
    for scope, title, expected in sections:
        group = [r for r in rows if r["scope"] == scope]
        if len(group) != len(expected) or {r["variant"] for r in group} != expected:
            raise ValueError("incomplete rebuild summary")
        lines += table(title, ["ValMap", "Source", "Batches", "Initial s", "Rebuilds", "Rebuild s",
                               "Write ms/batch", "Write + rebuild ms/batch", "Replay read ms", "Total s"], [
            [r["variant"], r.get("source", "run"), r["batches"], f"{float(r['initial_s']):.3f}", r["rebuilds"],
             *(f"{float(r[k]):.3f}" for k in ("rebuild_s", "write_ms", "write_with_rebuild_ms",
                                               "read_ms", "total_s"))] for r in group])
        opt = next(r for r in group if r["variant"] == "optimized")
        lines += [f"Optimized placement took four exchanges per ordinary batch and "
                  f"{int(opt['rebuild_rounds']):,} additional exchanges for rebuilds, "
                  f"averaging {float(opt['amortized_rounds']):.2f} per batch. "
                  f"Rebuilds required {int(opt['rebuild_owner_bytes']):,} owner bytes and "
                  f"{int(opt['rebuild_control_bytes']):,} interserver bytes before framing. "
                  f"Peak buffer use including setup was {opt['buffer_peak']}/56.", ""]
    lines += ["The amortized write column includes every encrypted ValMap rebuild after setup. "
              "Total time adds initial setup and one checked ValMap read per batch. "
              "Local timings exclude network delays, shared history processing, folding postings, "
              "common input derivation and verification of the rebuilt snapshot. "
              "Exchanges and traffic are protocol counts. DocMap is measured once across layouts.", ""]
    if saved.is_file():
        lines += table("Saved read-only trials on the initial 1% snapshot",
                       ["ValMap", "Mode", "Workers", "Queries", "Mean ms"],
                       [[r["variant"], r["mode"], r["threads"], r["queries"], f"{float(r['wall_ms']):.2f}"]
                        for r in json.loads(saved.read_text())["reads"]])
        lines += ["These separate trials do not enter the replay totals.", ""]
    return lines + reads(root / "rebuild" / "docmap-summary.csv")


def section(root):
    if not root.is_dir():
        raise ValueError(f"missing results directory {root}")
    lines = [f"## {root.name}", ""]
    manifest = root / "manifest.json"
    pending = []
    if manifest.exists():
        run = json.loads(manifest.read_text())
        pending = [s for s in run["stages"] if s not in run["completed"]]
        lines += [f"Workers {run['threads']}. Completed stages include "
                  f"{', '.join(run['completed']) or 'none'}.", ""]
        if pending:
            lines += ["Pending stages include " + ", ".join(pending) + ".", ""]
        if run["stages"] == ["rebuild"]:
            return lines if pending else lines + rebuild(root)
    for name, fn, filename in (("baseline", matched, "matched.csv"),
                               ("continuous", continuous, "summary.json")):
        folder = root / name if (root / name).is_dir() else root
        if name in pending:
            continue
        if (folder / filename).exists():
            lines += fn(folder / filename)
            if (folder / "docmap-summary.csv").is_file():
                lines += reads(folder / "docmap-summary.csv")
        elif folder != root or (name == "continuous" and (root / "verified.csv").exists()):
            lines += [f"Incomplete {name} results.", ""]
    for folder in (root, root / "valmap", root / "docmap"):
        if (folder / "summary.csv").is_file():
            lines += reads(folder / "summary.csv")
            continue
        for dataset in ("sample", "full", "smoke"):
            child = folder / dataset
            if (child / "summary.csv").is_file():
                lines += reads(child / "summary.csv")
            elif child.is_dir():
                lines += [f"Incomplete {dataset} reads in {folder.name}.", ""]
    if len(lines) == 2:
        raise ValueError(f"no published results in {root}")
    return lines


def render(directories):
    lines = ["# Two-server benchmark results", ""]
    for directory in directories:
        lines.extend(section(Path(directory).expanduser()))
    return "\n".join(lines)


def publish(out):
    temp = out / "report.md.tmp"
    temp.write_text(render([out]))
    temp.replace(out / "report.md")
