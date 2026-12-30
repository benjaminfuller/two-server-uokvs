"""Replay commands, checked prefixes and pilot-based allocation."""
import csv
import math

from .common import VARIANTS, execute

PILOT = 4
PILOT_BATCHES = 8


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
            if (r["read_mode"] != ("frodo" if variant == "one-server" else "concurrent")
                    or int(r["record_threads"]) != threads):
                raise ValueError(f"unexpected read mode or worker count for {variant}")
            if variant != "one-server" and r["kem"] != "class-group":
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


def run(binary, trace, spec, threads, out, pilot_mu=None, limits=None, *, bounded=False, extra=()):
    stem = f"pilot-{pilot_mu}" if pilot_mu else "comparison"
    csv_path = out / f"{stem}.csv"
    cmd = evaluation_command(binary, trace, threads, csv_path, PILOT if pilot_mu else 0, bounded=bounded)
    if pilot_mu:
        cmd.extend(["--mu", str(pilot_mu)])
    else:
        cmd.extend(["--naive-batches", str(limits["naive"]), "--one-batches", str(limits["one-server"]),
                    "--matched-out", str(out / "matched.csv")])
    cmd.extend(extra)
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


def workload(binary, trace, threads, out, *, bounded=False):
    cmd = evaluation_command(binary, trace, threads, out / "workload.csv", bounded=bounded)
    _, rows = execute(cmd + ["--plan-only"], out, "workload")
    epochs = []
    for row in rows:
        status = row.pop("naive_status")
        epoch = {k: int(v) for k, v in row.items()}
        if not 0 <= epoch["naive_prefix"] <= epoch["batches"]:
            raise ValueError("Invalid preflight prefix")
        if status != "ok":
            print(f"WARNING naive {status} in clear preflight, epoch {epoch['epoch']}, "
                  f"after {epoch['naive_prefix']} complete batches. See workload.csv.", flush=True)
        epochs.append(dict(epoch, naive_status=status))
    if not epochs or not sum(e["batches"] for e in epochs):
        raise ValueError("No replay batches")
    return {"epochs": epochs}


def calibrate(binary, trace, spec, threads, out, *, bounded=False):
    cmd = evaluation_command(binary, trace, threads, out / "pilot.csv", bounded=bounded)
    elapsed, rows = execute(cmd + ["--pilot-per-epoch", str(PILOT_BATCHES)], out, "pilot")
    count = sum(min(PILOT_BATCHES, e["batches"]) for e in spec["epochs"])
    validate(rows, spec, threads, None, dict.fromkeys(VARIANTS, count), PILOT_BATCHES)
    measured = 0
    for epoch in spec["epochs"]:
        rates = {}
        for row in rows:
            if int(row["epoch"]) == epoch["epoch"]:
                seconds = float(row["write_s"]) + float(row["read_s"])
                measured += seconds
                rates[row["variant"]] = seconds / max(1, int(row["batches"]))
        if set(rates) != set(VARIANTS) or (epoch["batches"] and any(
                not math.isfinite(s) or s <= 0 for s in rates.values())):
            raise ValueError("Incomplete or invalid encrypted pilot")
        epoch["batch_s"] = rates
        print(f"Epoch {epoch['epoch']}, {epoch['mu']} buckets, seconds per batch {rates}", flush=True)
    # The pilot traverses the complete trace. Charge all variant setups and
    # input preparation once more, even if the walk skips later epochs.
    return max(0, elapsed - measured)


def allocate(spec, fixed, budget, max_naive=None):
    total = totals(spec)
    required = fixed + sum(e["batches"] * (e["batch_s"]["waves"] + e["batch_s"]["one-server"])
                           for e in spec["epochs"])
    remaining = budget - required
    naive = 0
    extra = 0
    for epoch in spec["epochs"]:
        if not epoch["batches"]:
            continue
        cost = epoch["batch_s"]["naive"]
        n = min(epoch["naive_prefix"], max(0, int(remaining / cost)), (max_naive or total) - naive)
        naive += n
        remaining -= n * cost
        extra += n * cost
        if n < epoch["batches"]:
            break
    limits = {"naive": naive, "one-server": total, "waves": total} if naive else None
    return dict(batches=limits, fixed_s=fixed, required_s=required, budget_s=budget,
                projected_s=required + extra, matched_batches=naive)
