"""Generate the parallel benchmark trace from the pinned Wikimedia history ranges."""

from concurrent.futures import ProcessPoolExecutor
import gzip
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1] / "updatable-okvs" / "data"))
import enwiki_trace


def assemble(paths, sample):
    """Take whole live articles in manifest order, then sort events chronologically."""
    events = []
    remaining = sample["articles"]
    for path in paths:
        pages = {}
        with path.open("rb") as f:
            for line in f:
                timestamp, op, doc, _ = line.split(b"\t", 3)
                pages.setdefault(int(doc), []).append((int(timestamp), op, line))
        eligible = [doc for doc, rows in pages.items() if rows[-1][1] != b"del"]
        eligible.sort(key=lambda doc: hashlib.sha256(f"enwiki/{doc}".encode()).digest())
        for doc in eligible[:remaining]:
            events.extend((ts, doc, line) for ts, _, line in pages[doc])
            remaining -= 1
    # Stable sort keeps the XML reader's order for simultaneous edits on one page.
    events.sort(key=lambda row: (row[0], row[1]))
    body = b"".join(line for _, _, line in events)
    if (remaining or len(events) != sample["events"]
            or hashlib.sha256(body).hexdigest() != sample["sha256"]):
        raise ValueError("Generated trace does not match the manifest. Check the tokenizer and NLTK data.")
    return body


def rebuild(manifest, target, source, jobs):
    # Initialize NLTK resources once before the converter workers start.
    import wiki_trace  # noqa: F401
    with tempfile.TemporaryDirectory(prefix=".enwiki-build-", dir=target.parent) as scratch:
        tasks = []
        for i, shard in enumerate(manifest["sources"]):
            name = f'{manifest["snapshot"]}-p{shard["first"]}p{shard["last"]}.xml.bz2'
            if name != shard["filename"] or Path(name).name != name:
                raise ValueError("Invalid history range in manifest")
            tasks.append((source, [(name, shard["sha256"])], Path(scratch) / f"{i}.tsv"))
        with ProcessPoolExecutor(max_workers=min(jobs, len(tasks))) as pool:
            for i, _ in enumerate(pool.map(enwiki_trace.convert, tasks), 1):
                print(f"Verified and converted history range {i}/{len(tasks)}", flush=True)
        sample = max(manifest["samples"], key=lambda s: s["articles"])
        body = assemble([task[2] for task in tasks], sample)
        tmp = Path(scratch) / target.name
        tmp.write_bytes(gzip.compress(body, compresslevel=6, mtime=0))
        tmp.replace(target)
        print(f"Verified {sample['events']:,} events and saved {target}", flush=True)


def main():
    manifest = json.loads((HERE / "enwiki-parallel.json").read_text())
    date = manifest["snapshot"].removeprefix("enwiki-")
    local = os.getenv("ENWIKI_DUMP_DIR")
    source = Path(local) if local else f"{enwiki_trace.BASE}/{date}/xml/bzip2/"
    jobs = int(os.getenv("ENWIKI_JOBS", "5" if local else "2"))
    if jobs < 1:
        raise SystemExit("ENWIKI_JOBS must be positive")
    print(f"Preparing {len(manifest['sources'])} history ranges from {source}", flush=True)
    rebuild(manifest, HERE / "enwiki-parallel.tsv.gz", source, jobs)


if __name__ == "__main__":
    main()
