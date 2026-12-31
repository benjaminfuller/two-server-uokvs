"""DocMap retrieval during measured history replays."""
import csv
import math
from statistics import fmean

from .latency import DEFAULT
from .common import write_summary


def options(out, args):
    return ["--doc-out", str(out / "docmap.csv"), "--doc-trials", str(args.docmap_queries),
            "--doc-sizes", ",".join(map(str, args.sizes)), "--doc-buckets", str(args.buckets)]


def verify(out, dataset, args, batches):
    with (out / "docmap.csv").open() as f:
        rows = list(csv.DictReader(f))
    expected = [(trial, size) for trial in range(args.docmap_queries) for size in args.sizes]
    if [(int(r["trial"]), int(r["docs"])) for r in rows] != expected:
        raise ValueError("incomplete or reordered DocMap trials")
    checkpoints = {}
    for r in rows:
        trial, batch, appends = (int(r[k]) for k in ("trial", "batch", "appends"))
        n, db, passes, keys = (int(r[k]) for k in ("rows", "db_rows", "passes", "keys"))
        if (checkpoints.setdefault(trial, (batch, appends)) != (batch, appends)
                or not 0 < batch <= batches or appends < 1
                or r["mode"] != "concurrent" or int(r["threads"]) != args.threads
                or int(r["buckets"]) != args.buckets or int(r["matches"]) < int(r["docs"])
                or not int(r["docs"]) <= n <= db or int(r["checked"]) != n
                or passes < 1 or not n <= keys <= args.buckets * passes or keys % passes
                or int(r["rows_scanned"]) != 3 * db * passes
                or int(r["up_bytes"]) <= 0 or int(r["down_bytes"]) != keys * 2 * 1064
                or any(not math.isfinite(float(r[k])) or float(r[k]) < 0
                       for k in ("wall_ms", "server_wall_ms"))):
            raise ValueError(f"invalid DocMap measurement {r}")
    points = list(checkpoints.values())
    if any(b <= a or y <= x for (a, x), (b, y) in zip(points, points[1:])):
        raise ValueError("DocMap checkpoints must advance")
    result = []
    for size in args.sizes:
        group = [r for r in rows if int(r["docs"]) == size]
        means = {k: fmean(float(r[k]) for r in group)
                 for k in ("rows", "db_rows", "passes", "up_bytes", "down_bytes", "wall_ms", "server_wall_ms")}
        result.append(dict(dataset=dataset, docs=size, mode="concurrent", threads=args.threads,
                           queries=len(group), exact_matches=sum(int(r["matches"]) == size for r in group),
                           **means))
    write_summary(out, result, "docmap-summary.csv", network=getattr(args, "network", DEFAULT))
