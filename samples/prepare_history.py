"""Build the complete chronological TSV using the existing verified range importer."""
import os
from pathlib import Path
import sys
import tempfile

from rebuild_enwiki_parallel import enwiki_trace, prepare_tokenizer


def main():
    os.umask(0o077)
    target = Path(sys.argv[1])
    target.parent.mkdir(parents=True, exist_ok=True)
    date = os.environ.get("ENWIKI_DATE", "2026-12-01")
    jobs = int(os.environ.get("ENWIKI_JOBS", "2"))
    if jobs < 1:
        raise ValueError("ENWIKI_JOBS must be positive")
    local = os.environ.get("ENWIKI_DUMP_DIR")
    if local:
        source = Path(local)
        manifest = (source / "SHA256SUMS").read_text()
    else:
        source = f"{enwiki_trace.BASE}/{date}/xml/bzip2/"
        manifest = enwiki_trace.download(source + "SHA256SUMS")
    if enwiki_trace.groups(manifest)[0] != date:
        raise ValueError("ENWIKI_DATE and source manifest disagree")
    with tempfile.TemporaryDirectory(dir=target.parent) as scratch:
        prepare_tokenizer(scratch)
        enwiki_trace.build(target, source, manifest, jobs)


if __name__ == "__main__":
    main()
