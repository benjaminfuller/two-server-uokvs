"""Build the complete chronological TSV using the verified range importer."""
import argparse
import os
from pathlib import Path
import tempfile

from rebuild_enwiki_parallel import enwiki_trace, prepare_tokenizer


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", type=Path)
    parser.add_argument("--check", action="store_true", help="Count reusable ranges without importing")
    args = parser.parse_args()
    target = args.target
    if target.is_file() and args.check:
        print(f"History already exists at {target}")
        return
    date = os.environ.get("ENWIKI_DATE", "2026-12-01")
    jobs = int(os.environ.get("ENWIKI_JOBS", "48"))
    minimum = int(os.environ.get("ENWIKI_MIN_REUSED", "0"))
    if jobs < 1 or minimum < 0:
        raise ValueError("Use positive ENWIKI_JOBS and nonnegative ENWIKI_MIN_REUSED")
    previous = None
    local = os.environ.get("ENWIKI_DUMP_DIR")
    if local:
        source = Path(local).expanduser()
        manifest = (source / "SHA256SUMS").read_text()
        old = source.parent / "bzip2" / "SHA256SUMS"
        if source.name == "7z" and old.is_file():
            previous = old.read_text()
    else:
        fmt = os.environ.get("ENWIKI_FORMAT", "7z")
        if fmt not in ("7z", "bzip2"):
            raise ValueError("ENWIKI_FORMAT must be 7z or bzip2")
        base = f"{enwiki_trace.BASE}/{date}/xml/"
        source = f"{base}{fmt}/"
        manifest = enwiki_trace.download(source + "SHA256SUMS")
        if fmt == "7z":
            previous = enwiki_trace.download(base + "bzip2/SHA256SUMS")
    if enwiki_trace.groups(manifest)[0] != date:
        raise ValueError("ENWIKI_DATE and source manifest disagree")
    options = dict(previous=previous, minimum=minimum, keep=True, fast=True)
    if args.check:
        enwiki_trace.build(target, source, manifest, jobs, check_only=True, **options)
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target.parent) as scratch:
        prepare_tokenizer(scratch)
        enwiki_trace.build(target, source, manifest, jobs, **options)


if __name__ == "__main__":
    main()
