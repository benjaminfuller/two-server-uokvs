"""Reproduce the bundled trace from a locally downloaded Wikimedia history shard.

Run with the path to the .xml.bz2 file. Prints TSV to stdout.
Requires the sibling checkout's data/requirements.txt and NLTK data.
"""
import argparse
import hashlib
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "updatable-okvs" / "data"))
from enwiki_trace import articles
from wiki_trace import is_removed, page_events

SHARD = "enwiki-2026-12-01-p29836467p29848702.xml.bz2"
DIGEST = "c6aae26a68d93448d27b2dccac848c654252532f253270353602959d8eb8092c"


def select(path, scratch):
    candidates = []
    for doc, revisions in articles([path], scratch):
        last = None
        for _, _, last in revisions:
            pass
        if last is not None and not is_removed(last):
            candidates.append(doc)
    # Sample whole pages, independently of edit count, before the time split.
    candidates.sort(key=lambda doc: hashlib.sha256(f"enwiki/{doc}".encode()).digest())
    return set(candidates[:64])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("shard", type=Path)
    path = parser.parse_args().shard
    if hashlib.sha256(path.read_bytes()).hexdigest() != DIGEST:
        parser.error(f"expected the verified Wikimedia shard {SHARD}")
    with tempfile.TemporaryDirectory() as scratch:
        keep = select(path, scratch)
        events = []
        for doc, revisions in articles([path], scratch):
            if doc in keep:
                events.extend(page_events((doc, revisions, False)))
    if len({event[3] for event in events}) != 64:
        raise ValueError("expected 64 indexed articles")
    events.sort(key=lambda e: (e[0], e[3], e[1]))
    print(f"# enwiki-subset 2026-12-01 pages=64 source={SHARD}")
    print("# t\top\tdoc\towner\tlen\tadded\tremoved")
    for t, _, op, doc, owner, size, add, rem in events:
        print(t, op, doc, owner, size, add, rem, sep="\t")


if __name__ == "__main__":
    main()
