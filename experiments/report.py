"""Render published summaries. Never infer success from a raw log or query CSV."""
import csv
import json
from pathlib import Path

from .common import VARIANTS, SAMPLES, save
from .latency import DEFAULT, Network, online, traffic


def table(title, columns, rows):
    return [f"### {title}", "", "| " + " | ".join(columns) + " |",
            "|" + "---|" * len(columns),
            *("| " + " | ".join(map(str, row)) + " |" for row in rows), ""]


def update_estimates(net, write, read, n, rounds, wire):
    if rounds is None:
        return "n/a", f"{net.ms(read, 1, 0):.2f}*"
    mark = "" if wire else "*"
    w = net.ms(write, 1 + rounds/(2*n), wire.get("write_wire_bytes", 0)/n)
    r = net.ms(read, 1, wire.get("read_wire_bytes", 0)/n)
    return f"{w:.2f}{mark}", f"{r:.2f}{mark}"


def matched(path, net=DEFAULT):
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
        rounds = sum(int(r["write_rounds"]) for r in group) if "write_rounds" in group[0] else None
        wire = online(group) if "hint_delta_bytes" in group[0] else {}
        results.append((variant, f"{n:,}", f"{write:.2f}", f"{read:.2f}", mode,
                        *update_estimates(net, write, read, n, rounds, wire)))
    return table("Matched update prefix", ["Layout", "Batches", "Write ms/batch", "ValMap ms/batch", "Read mode",
                    "Est. write ms", "Est. read ms"], results)


def continuous(path, net=DEFAULT):
    r = json.loads(path.read_text())
    if r["status"] not in ("timed-prefix", "complete-history") or r["batches"] <= 0:
        raise ValueError(f"no verified replay in {path}")
    n = r["batches"]
    write, read = (r[k]*1000/n for k in ("write_s", "read_s"))
    wire = r if "write_wire_bytes" in r else {}
    return table("Continuous four-wave updates", ["Write ms/batch", "ValMap ms/batch",
                 "Est. write ms", "Est. read ms"],
                 [[f"{write:.2f}", f"{read:.2f}", *update_estimates(net, write, read, n, 14*n, wire)]]) + [
            f"{r['status']} in {r['elapsed_s']/3600:.2f} h with {r['batches']:,} verified batches, "
            f"{r['appends_in_completed_batches']:,} appends and {r['writes']:,} writes. "
            f"Peak buffer occupancy was {max(e['observed_peak'] for e in r['epochs'])} slots.", ""]


def reads(path, net=DEFAULT):
    with path.open() as f:
        rows = list(csv.DictReader(f))
    if not rows or any(int(r["queries"]) < 1 for r in rows):
        raise ValueError(f"empty read results in {path}")
    docs = "docs" in rows[0]
    key = "docs" if docs else "variant"
    columns = ["Data", "Docs" if docs else "Layout", "Mode", "Trials", "Mean ms",
               "Server ms", "Upload MB", "Download MB", "Est. latency ms"]
    return table("DocMap" if docs else "ValMap", columns, [
        [r["dataset"], r[key], r["mode"], r["queries"], f"{float(r['wall_ms']):.2f}",
         f"{float(r['server_wall_ms']):.2f}", f"{float(r['up_bytes'])/1e6:.4f}",
         f"{float(r['down_bytes'])/1e6:.4f}", f"{net.read(r):.2f}"] for r in rows])


def rebuild(root, net=DEFAULT, run=None):
    with (root / "rebuild-summary.csv").open() as f:
        rows = list(csv.DictReader(f))
    lines = []
    saved = root / "rebuild" / "baselines.json"
    three = {"naive", "one-server", "optimized"}
    baseline = {}
    policies = run and run.get("variant") == "policies"
    if policies:
        layouts = {"one-server", "one-keep", "optimized"}
        sections = [("matched", "Matched prefix", layouts), ("full", "Complete replay", layouts)]
        lines += [f"All rows are fresh measurements with the same {run['threads']}-worker pool. "
                  "one-server frees retired entries, one-keep retains them and inserts fillers, "
                  "and optimized is Roost. All use the same padded snapshot size, write slots "
                  "and selected live keys. This is a single-owner ValMap replay. "
                  "The one-server rebuild estimate includes one table, stash and hint.", ""]
    elif saved.is_file():
        baseline = json.loads(saved.read_text())
        if "up_bytes" not in baseline["reads"][0]:
            # The first optimized run saved the timings without byte counters.
            # Enrich only from exactly the same historical inputs.
            bundled = json.loads((SAMPLES / "enwiki-rebuild-baselines.json").read_text())
            if baseline["source_sha256"] == bundled["source_sha256"]:
                baseline = bundled
        sections = [("matched", "Matched prefix", three),
                    ("full", "Complete replay", {"one-server", "optimized"})]
        lines += ["Only optimized placement ran here. Saved timings come from the original "
                  "96-worker walk and the one-server backend with its own worker pool. "
                  "The old replay did not record the read mode. Compare writes separately "
                  "from replay reads and totals.", ""]
    elif rows and "source" in rows[0]:
        full = run and run.get("dataset") == "full"
        sections = [("full", "Full English Wikipedia" if full else "Optimized fixture", {"optimized"})]
        if full:
            lines += [f"{run['status']} after {run['elapsed_s']/3600:.3f} hours. "
                      f"{run['appends_in_completed_batches']:,} log appends in verified batches, "
                      f"{run['mu']:,} buckets and {run['capacity']:,} padded snapshot entries.", ""]
    else:
        # Reports from the original three-way runner remain readable offline.
        sections = [("matched", "Same updates", three)]
        if any(r["scope"] == "measured" for r in rows):
            sections.append(("measured", "All measured batches, unequal lengths", three))
    for scope, title, expected in sections:
        group = [r for r in rows if r["scope"] == scope]
        if len(group) != len(expected) or {r["variant"] for r in group} != expected:
            raise ValueError("incomplete rebuild summary")
        values = []
        for r in group:
            if "write_wire_bytes" not in r:
                if r.get("source") == "saved":
                    raw = baseline[scope]
                else:
                    name = "matched.csv" if scope == "matched" else "comparison.csv"
                    with (root / "rebuild" / name).open() as f:
                        raw = list(csv.DictReader(f))
                selected = [x for x in raw if x["variant"] == r["variant"]]
                if sum(int(x["batches"]) for x in selected) != int(r["batches"]):
                    raise ValueError("missing traffic for rebuild summary")
                r.update(traffic(selected))
            est = net.estimates(r)
            values.append([r["variant"], r.get("source", "run"), r["batches"],
                           f"{float(r['initial_s']):.3f}", r["rebuilds"],
                           *(f"{float(r[k]):.3f}" for k in ("rebuild_s", "write_ms", "write_with_rebuild_ms",
                                                            "read_ms", "total_s")),
                           *(f"{est[k]:.3f}" for k in ("estimated_write_ms", "estimated_write_with_rebuild_ms",
                                                        "estimated_read_ms"))])
        lines += table(title, ["ValMap", "Source", "Batches", "Initial s", "Rebuilds", "Rebuild s",
                               "Write ms/batch", "Write + rebuild ms/batch", "Replay read ms", "Total s",
                               "Est. write ms", "Est. write + rebuild ms", "Est. read ms"], values)
        if policies:
            keep = next(r for r in group if r["variant"] == "one-keep")
            lines += [f"Single-server keep used at most {keep['buffer_peak']}/16 stash slots.", ""]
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
        lines += ["For baseline rebuilds we model publication of each encrypted replica and the "
                  "one-server hint. Optimized rebuilds use the protocol's owner and control bytes. "
                  "Write traffic includes the recorded hint deltas.", ""]
        lines += table("Saved read-only trials on the initial 1% snapshot",
                       ["ValMap", "Mode", "Workers", "Queries", "Mean ms", "Est. latency ms"],
                       [[r["variant"], r["mode"], r["threads"], r["queries"], f"{float(r['wall_ms']):.2f}",
                         f"{net.read(r):.2f}" if "up_bytes" in r else f"{net.ms(r['wall_ms'],1,0):.2f}*"]
                        for r in baseline["reads"]])
        lines += ["These separate trials do not enter the replay totals.", ""]
    return lines + reads(root / "rebuild" / "docmap-summary.csv", net)


def section(root, net=DEFAULT):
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
            return lines if pending else lines + rebuild(root, net, run)
    for name, fn, filename in (("baseline", matched, "matched.csv"),
                               ("continuous", continuous, "summary.json")):
        folder = root / name if (root / name).is_dir() else root
        if name in pending:
            continue
        if (folder / filename).exists():
            lines += fn(folder / filename, net)
            if (folder / "docmap-summary.csv").is_file():
                lines += reads(folder / "docmap-summary.csv", net)
        elif folder != root or (name == "continuous" and (root / "verified.csv").exists()):
            lines += [f"Incomplete {name} results.", ""]
    for folder in (root, root / "valmap", root / "docmap"):
        if (folder / "summary.csv").is_file():
            lines += reads(folder / "summary.csv", net)
            continue
        for dataset in ("sample", "full", "smoke"):
            child = folder / dataset
            if (child / "summary.csv").is_file():
                lines += reads(child / "summary.csv", net)
            elif child.is_dir():
                lines += [f"Incomplete {dataset} reads in {folder.name}.", ""]
    if len(lines) == 2:
        raise ValueError(f"no published results in {root}")
    return lines


def render(directories, network=None):
    lines = ["# Two-server benchmark results", ""]
    for directory in directories:
        root = Path(directory).expanduser()
        settings = root / "network.json"
        net = network or (Network(**json.loads(settings.read_text())) if settings.is_file() else DEFAULT)
        lines.extend(section(root, net))
        lines.extend([net.note(), ""])
    return "\n".join(lines)


def publish(out, network=DEFAULT):
    save(out / "network.json", vars(network))
    temp = out / "report.md.tmp"
    temp.write_text(render([out]))
    temp.replace(out / "report.md")
