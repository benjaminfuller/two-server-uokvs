"""Extend the fixed 5,632 article corpus with whole histories from verified ranges."""

from concurrent.futures import ProcessPoolExecutor
import gzip
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from rebuild_enwiki_parallel import HERE, enwiki_trace, prepare_tokenizer


def append_range(path, output, needed):
    # convert() retains page order, including ties in revision timestamps.
    # Select on final indexed state, then copy the entire selected history.
    live = set()
    with path.open("rb") as stream:
        for row in stream:
            _, op, doc, _ = row.split(b"\t", 3)
            if op == b"del":
                live.discard(doc)
            else:
                live.add(doc)
    ordered = sorted(live, key=lambda doc: hashlib.sha256(b"enwiki/" + doc).digest())
    keep = set(ordered[:needed])
    with path.open("rb") as stream:
        for row in stream:
            if row.split(b"\t", 3)[2] in keep:
                output.write(row)
    return len(keep)


def convert_range(task):
    source, filename, digest, part = task
    # Publish only completed ranges. Verify cached output before resuming.
    checksum = part.with_suffix(".sha256")
    if part.exists() and checksum.exists():
        if hashlib.sha256(part.read_bytes()).hexdigest() == checksum.read_text().strip():
            return part
    with tempfile.TemporaryDirectory(dir=part.parent) as tmp:
        staged = Path(tmp) / part.name
        enwiki_trace.convert((source, [(filename, digest)], staged))
        sha = hashlib.sha256(staged.read_bytes()).hexdigest()
        staged.replace(part)
        checksum.write_text(sha + "\n")
    return part


def assemble(manifest, base, destination, source, jobs):
    parts = destination / "parts"
    parts.mkdir(parents=True, exist_ok=True)
    if jobs < 1:
        raise ValueError("ENWIKI_JOBS must be positive")
    with tempfile.TemporaryDirectory(dir=destination) as tmp:
        scratch = Path(tmp)
        body = gzip.decompress(base.read_bytes())
        if hashlib.sha256(body).hexdigest() != manifest["base_sha256"]:
            raise ValueError("The 5,632-article trace differs from the pinned base")
        target = manifest["articles"]
        count = manifest["base_articles"]
        tasks = []
        for r in manifest["sources"]:
            name = f'{manifest["snapshot"]}-p{r["first"]}p{r["last"]}.xml.bz2'
            if Path(name).name != name or len(r["sha256"]) != 64 or not all(
                    c in "0123456789abcdef" for c in r["sha256"]):
                raise ValueError("Invalid history range")
            tasks.append((source, name, r["sha256"], parts / (r["sha256"] + ".tsv")))
        prepare_tokenizer(scratch)
        selected = scratch / "selected.tsv"
        used = []
        with selected.open("wb") as out, ProcessPoolExecutor(max_workers=jobs) as pool:
            out.write(body)
            for start in range(0, len(tasks), jobs):
                # Consume results in manifest order regardless of completion order.
                group = tasks[start:start + jobs]
                print("Preparing " + ", ".join(task[1] for task in group), flush=True)
                for task, path in zip(group, pool.map(convert_range, group)):
                    added = append_range(path, out, target - count)
                    count += added
                    used.append(dict(filename=task[1], articles=added))
                    print(f"{task[1]} added {added} articles, now {count}/{target}", flush=True)
                    if count == target:
                        break
                if count == target:
                    break
        if count != target:
            raise ValueError(f"Exhausted the verified ranges with {count}/{target} articles")
        # A single stable global sort precedes the chronological 80/20 split.
        trace = scratch / "history.tsv"
        with trace.open("wb") as out:
            subprocess.run(["sort", "-s", "-t", "\t", "-k1,1n", "-k3,3n",
                            "-T", str(scratch), str(selected)], stdout=out, check=True,
                           env=dict(os.environ, LC_ALL="C"))
        docs, digest, events = set(), hashlib.sha256(), 0
        with trace.open("rb") as stream:
            for row in stream:
                digest.update(row)
                docs.add(int(row.split(b"\t", 3)[2]))
                events += 1
        if len(docs) != target:
            raise ValueError("Duplicate or missing page IDs")
        metadata = dict(articles=target, events=events, base_events=events * 4 // 5,
                        replay_events=events - events * 4 // 5, sha256=digest.hexdigest(),
                        sources=used, base_sha256=manifest["base_sha256"])
        (scratch / "history.json").write_text(json.dumps(metadata, indent=2) + "\n")
        trace.replace(destination / "history.tsv")
        (scratch / "history.json").replace(destination / "history.json")


def main():
    os.umask(0o077)
    raw = (HERE / "enwiki-30000.json").read_bytes()
    manifest = json.loads(raw)
    destination = HERE.parent / "traces" / "enwiki-30000" / hashlib.sha256(raw).hexdigest()[:16]
    local = os.getenv("ENWIKI_DUMP_DIR")
    date = manifest["snapshot"].removeprefix("enwiki-")
    source = Path(local) if local else f"{enwiki_trace.BASE}/{date}/xml/bzip2/"
    jobs = int(os.getenv("ENWIKI_JOBS", "2"))
    print(f"Extending to 30,000 articles from {source} with {jobs} workers", flush=True)
    assemble(manifest, HERE / "enwiki-parallel.tsv.gz", destination, source, jobs)


if __name__ == "__main__":
    main()
