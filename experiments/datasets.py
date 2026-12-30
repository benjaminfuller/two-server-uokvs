"""History preparation, deterministic sampling and pinned read workloads."""
from dataclasses import dataclass
import hashlib
import heapq
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from . import common as bench
from .common import save

DATE = "2026-12-01"
SAMPLE = "de72fb7602baaf897510bab79891ae4b50b4da118d366c415d582dc9eff21786"
SMOKE = "04fd41752ee8fa942e187d939586aa701b05eb78f5ce52ff04664d35a59cc8d1"
FULL_HEADER = (b"# enwiki 2026-12-01 mediawiki_content_history SHA256SUMS="
               b"3b2809f0579c3e0bfb8638f3192a67b003cb7ff6ac3334576a5defcb2068451d")
FULL_BYTES = 61_641_041_453


@dataclass(frozen=True)
class Dataset:
    name: str
    mu: int
    live: int
    events: int
    spare: str
    period: int
    digest: str = ""


DATASETS = {
    "sample": Dataset("sample", 262144, 74677, 8392595, "32", 1000000, SAMPLE),
    "full": Dataset("full", 8388608, 2939378, 875912749, "0.2", 10000000),
    "smoke": Dataset("smoke", 8192, 2354, 4901, "32", 1000000, SMOKE),
}


def check_trace(spec, trace):
    """Use the full run's source metadata. The Rust loader also checks event counts."""
    print(f"Checking {spec.name} input {trace}", flush=True)
    if not trace.is_file():
        raise ValueError(f"missing {spec.name} trace {trace}")
    size = trace.stat().st_size
    if spec.name == "full":
        with trace.open("rb") as f:
            if size != FULL_BYTES or f.readline(512).strip() != FULL_HEADER:
                raise ValueError(f"expected the original {FULL_BYTES:,}-byte December 2026 full trace")
        return dict(size=size, header=FULL_HEADER.decode())
    actual = digest(trace)
    if actual != spec.digest:
        raise ValueError(f"unexpected trace SHA256 {actual}, expected {spec.digest}")
    return dict(size=size, sha256=spec.digest)


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def sample(full, cache):
    """Select exactly floor(live/100) page IDs, retaining every event in order."""
    cache.mkdir(parents=True, exist_ok=True)
    trace, meta = cache / "one-percent.tsv", cache / "sample.json"
    source = dict(path=str(full.resolve()), size=full.stat().st_size, mtime_ns=full.stat().st_mtime_ns)
    if trace.exists() and meta.exists():
        stats = json.loads(meta.read_text())
        if stats["source"] == source and stats["sha256"] == digest(trace):
            return trace, stats
    live = set()
    total = 0
    last = -1
    print("Counting final live articles in", full, flush=True)
    with full.open("rb") as f:
        for line in f:
            if line.startswith(b"#") or not line.strip():
                continue
            stamp, op, page, _ = line.split(b"\t", 3)
            stamp = int(stamp)
            if stamp < last or op not in (b"ins", b"edit", b"del"):
                raise ValueError(f"Invalid chronological trace at event {total+1}")
            last = stamp
            total += 1
            if op == b"ins":
                live.add(page)
            elif op == b"del":
                live.remove(page)
    count = len(live)
    if count < 100:
        raise ValueError("Need at least 100 live pages to select a 1% sample")
    keep = set(heapq.nsmallest(count//100, live,
                               key=lambda page: (hashlib.sha256(b"enwiki/" + page).digest(), page)))
    del live
    h = hashlib.sha256()
    temp = trace.with_suffix(".partial")
    events = 0
    with full.open("rb") as f, temp.open("wb") as out:
        for line in f:
            if line.startswith(b"#") or not line.strip():
                continue
            if line.split(b"\t", 3)[2] in keep:
                out.write(line)
                h.update(line)
                events += 1
    if (full.stat().st_size, full.stat().st_mtime_ns) != (source["size"], source["mtime_ns"]):
        raise ValueError("Trace changed during selection")
    stats = dict(source=source, full_events=total, full_live=count,
                 articles=len(keep), events=events, base_events=events*4//5,
                 replay_events=events-events*4//5, sha256=h.hexdigest())
    temp.replace(trace)
    save(meta, stats)
    return trace, stats


def reuse_ranges(full):
    """Seed a new import with completed, manifest-keyed ranges from traces/."""
    old = bench.ROOT / "traces" / (full.name + ".parts")
    dest = full.parent / (full.name + ".parts")
    if not old.is_dir() or old.resolve() == dest.resolve():
        return
    count = 0
    for src in old.iterdir():
        if not re.fullmatch(r"[a-f0-9]{64}\.tsv", src.name) or src.is_symlink() or not src.is_file():
            continue
        target = dest / src.name
        if target.exists():
            continue
        dest.mkdir(parents=True, exist_ok=True)
        # An interruption must never leave a partial range under a final name.
        with tempfile.TemporaryDirectory(dir=dest) as scratch:
            temp = Path(scratch) / src.name
            shutil.copyfile(src, temp)
            temp.replace(target)
        count += 1
    if count:
        print(f"Reused {count} completed ranges from {old}", flush=True)


def history_root():
    # The benchmark checkout contains the data volume, even when the runner
    # itself is invoked from an extracted source bundle elsewhere.
    root = os.getenv("TRACES") or "~/two-server-uokvs/data-store"
    return Path(root).expanduser().resolve()


def paths():
    root = history_root()
    date = os.environ.get("ENWIKI_DATE", DATE)
    return dict(full=Path(os.getenv("ENWIKI_TRACE") or root / f"enwiki-{date}.tsv").expanduser().resolve(),
                sample=root / f"scale-{date}/one-percent.tsv",
                smoke=bench.SAMPLES / "enwiki-64.tsv")


def decoder():
    tools = Path.home() / ".local/share/enwiki-7zip"
    os.environ["PATH"] += os.pathsep + str(tools / "usr/bin")
    if any(shutil.which(tool) for tool in ("7zz", "7z", "bsdtar")):
        return
    if not shutil.which("apt-get"):
        raise SystemExit("Install 7zz, 7z or bsdtar for the Wikipedia import.")
    # Extract locally so no system package configuration hooks run.
    tools.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(["apt-get", "download", "7zip"], cwd=tmp, check=True)
        package, = Path(tmp).glob("7zip_*.deb")
        subprocess.run(["dpkg-deb", "-x", package, tools], check=True)


def prepare(check=False):
    date = os.environ.get("ENWIKI_DATE", DATE)
    files = paths()
    full, cache = files["full"], files["sample"].parent
    print(f"Wikipedia history {full}, sample directory {cache}", flush=True)
    if not full.is_file():
        if os.environ.get("ENWIKI_TRACE"):
            raise SystemExit(f"Missing explicit ENWIKI_TRACE {full}")
        if os.environ.get("ENWIKI_FORMAT", "7z") == "7z":
            decoder()
        if check:
            subprocess.run([sys.executable, "-B", bench.SAMPLES / "prepare_history.py", full, "--check"],
                           check=True)
            return
        if shutil.which("pgrep") and subprocess.run(
                ["pgrep", "-u", str(os.getuid()), "-f", "[/]samples/prepare_history[.]py([[:space:]]|$)"],
                stdout=subprocess.DEVNULL).returncode == 0:
            raise SystemExit("Another history importer is running. Wait for it to finish before resuming.")
        reuse_ranges(full)
        bench.generate("prepare_history.py", full)
    with full.open("rb") as f:
        header = f.readline().decode().strip()
    if not header.startswith(f"# enwiki {date} mediawiki_content_history SHA256SUMS="):
        raise SystemExit("Expected the complete dated English history TSV from enwiki_trace.py")
    if check:
        print("History already exists at", full)
        return
    trace, stats = sample(full, cache)
    if stats["full_live"] < 1_000_000:
        raise SystemExit("Input appears to be a subset, not a full English snapshot")
    print(f"{stats['articles']:,} sampled articles out of {stats['full_live']:,} live, "
          f"{stats['events']:,} sampled events", flush=True)
    return full, trace, dict(stats, header=header)
