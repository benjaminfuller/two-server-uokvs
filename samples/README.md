# English Wikipedia, 64 articles

Run this from the `twoserver-impl` directory of the extracted bundle.

```sh
ONLY=enwiki-64 ./run_server.sh
```

The trace is included. The script builds the release binary and checks the
trace digest. It uses Python 3's standard library for verification. Cargo
may need to download dependencies. See the [build requirements](../README.md#english-wikipedia-history).
Results are under `results/<host>-<date>/evaluate_enwiki_64.csv`.

## What the run measures

The original sequential 2PC walk, the one-server BFS implementation with
FrodoPIR and the 14-round four-wave controller share the same events,
payloads and queries. The default class-group run uses 8,157-byte payloads,
eight two-server candidates, four one-server candidates, and single-stage
reads. Each implementation verifies a live chunk after each batch.

The event range is December 2010 through November 2026. The first 3,920
of 4,901 events leave 62 articles live. Replay starts on 15 February 2022
and includes 979 edits and two inserts. The 981 events produce 32 scheduled
batches of 31 slots. With the default payload the one-server run recorded
894 real writes, including 661 replacements, and 98 padding slots. Some
edits generate multiple log appends. Entries can remain pending at the end.

This sample is intended to measure consecutive updates on a small table.
The sample alone uses the following workload parameters.

* Schedule a batch every 100 appends and make a keyword eligible after one
  pending change. The most frequently changed keyword in this suffix has
  eight changes. A threshold of 203 would test only padding.
* Reserve 32 extra document rows per peak live row. This provides 15,360
  spare rows for 12,546 new rows, keeping the replay in one ValMap epoch.
  The untouched full-history configuration uses 20% spare space.

This comparison measures ValMap updates and reads. It does not measure
rebuild frequency or the keyword distribution of all English Wikipedia.
The sampled pages come from a single range of page IDs and survived through
the snapshot. There are no document deletions in the measured suffix.

## Provenance

The source is [one Wikimedia English history file](https://dumps.wikimedia.org/other/mediawiki_content_history/enwiki/2026-12-01/xml/bzip2/enwiki-2026-12-01-p29836467p29848702.xml.bz2)
from Wikipedia contributors. Its size is 48,294,124 bytes. The source file's
SHA-256 matches [the snapshot manifest](https://dumps.wikimedia.org/other/mediawiki_content_history/enwiki/2026-12-01/xml/bzip2/SHA256SUMS).
Page IDs in the third column identify the articles. For attribution and
revision history use `https://en.wikipedia.org/w/index.php?curid=ID&action=history`.
The TSV contains derived keyword differences and event metadata.

Of the 527 main-namespace pages whose last visible revision was neither
blank nor a redirect, select the 64 with the lowest SHA-256 digest of
`enwiki/<decimal page ID>`. Use their public histories and the same event
conversion as the full benchmark, then order by time, page ID and within-page
revision sequence before splitting. The tokenizer skips hidden text and
begins indexing a page when it first contains a recognized keyword.

To reproduce the TSV, install the sibling checkout's Python requirements
(the bundled file used NLTK 3.10.4). With the verified source file available,
run the following from `twoserver-impl`.

```sh
python3 samples/rebuild_enwiki_64.py /path/to/enwiki-2026-12-01-p29836467p29848702.xml.bz2 > regenerated.tsv
cmp samples/enwiki-64.tsv regenerated.tsv
```

## Parallel benchmark

Use `./run_parallel.py auto` from the parent directory. If the ignored
`samples/enwiki-parallel.tsv.gz` is missing, the runner downloads the five
pinned XML ranges, verifies each SHA-256 digest and generates the trace.
Use `./run_parallel.py prepare` to run just this step and verify every
sample. Temporary files are removed after conversion. The compressed
TSV contains 5,632 complete eligible page histories. The manifest
`enwiki-parallel.json` records the inputs, checksums, sizes and expected
counts. The runner extracts nested subsets by whole article, checks
each uncompressed data digest and applies the chronological 80/20 split
again for each size. All sizes use the same small-trace parameters as
the 64-page example. Larger samples can trigger a log or document rebuild.

| Articles | Events | Replay events | Batches per complete run | Real writes |
| ---: | ---: | ---: | ---: | ---: |
| 1,200 | 114,762 | 22,953 | 1,241 | 32,729 |
| 2,535 | 207,311 | 41,463 | 2,236 | 56,989 |
| 4,745 | 350,968 | 70,194 | 3,210 | 84,323 |
| 5,120 | 360,985 | 72,197 | 3,502 | 95,151 |
| 5,632 | 376,610 | 75,322 | 4,692 | 113,672 |

Wikipedia contributors supplied the underlying public revision histories
in the [December 2026 snapshot](https://dumps.wikimedia.org/other/mediawiki_content_history/enwiki/2026-12-01/xml/bzip2/).
Each source filename and SHA-256 digest is listed in the manifest.
For authorship, replace ID in
`https://en.wikipedia.org/w/index.php?curid=ID&action=history`
with the third TSV column. The generated data consists of derived event
metadata and keyword changes. The subsets span five specific page-ID
ranges, with many recent pages entering from the final range. They are
not a random sample of Wikipedia.

To reuse previously downloaded sources, run
`ENWIKI_DUMP_DIR=/path/to/xml ./run_parallel.py prepare`.
The generator processes the verified XML files in manifest order using
`enwiki_trace.convert` with `changes_only=False`. Keep articles still
indexed at the end of their history. Within each file, order by the SHA-256
digest of `enwiki/<decimal page ID>`. Concatenate the five lists and take
the first 5,632 articles. Sort their events by time, page ID, then revision
sequence and serialize as in the 64-page example without headers. The
manifest hashes the uncompressed data, including final line breaks.

## Extending to 30,000 articles

`./run_30k.py prepare` reuses the 5,632-article cache or builds it if
missing. It then takes another 24,368 whole indexed articles from disjoint
ranges in `enwiki-30000.json`, using the same snapshot, final-state
filter and within-range SHA-256 ordering. The additional ranges were
chosen for small download size among ranges spanning more than 30,000
page IDs and starting between 29 and 79 million. The generator stops
after the group of ranges containing the last selected article. It checks
the exact distinct article count and performs one stable global sort by
timestamp and numeric page ID. The resulting 80% cutoff can differ from
the cutoff for the 5,632-article run.

The 22 candidate ranges total at most 8.01 GB of compressed XML for a
single pass, plus 823.5 MB if the original cache is absent. The actual
download depends on how many ranges are required. The generator verifies
each XML file against the pinned SHA-256 digest and removes it after
conversion. Set `ENWIKI_DUMP_DIR` to use local files instead. With the
default two jobs, up to two additional ranges are processed concurrently.

The sorted TSV, provenance and reusable converted ranges are stored under
`traces/enwiki-30000/` in a directory keyed by the recipe digest. Rerun
`prepare` after an interruption to reuse completed ranges. The runner
checks the cached trace digest before benchmarking. Generated data and
results stay out of Git.
