# twoserver-impl

Simulations, microbenchmarks, and an implementation of the full two-server
design's write path, for the two-server, multi-owner UOKVS paper
(`../twoserver/main.tex`). `sim` runs the placement process in the clear;
`mkse2` runs it as a two-party computation and benchmarks the whole MKSE
system on Enron and Wikipedia.

## Build and run

For [parallel DocMap reads](DOCMAP.md) on both cached English Wikipedia traces,
run `./run_docmap.py --dataset both --threads 96`.

For the [read-only ValMap comparison](READS.md) on both cached traces,
run `./run_reads.py --dataset both`. It checks all three layouts on the 1%
sample and four waves on full English Wikipedia without replaying updates.
Use `--after /path/to/continuous` to wait for a running scale test.

For the [1% baseline followed by 24 hours on full English Wikipedia](EVALUATION.md#english-wikipedia-at-scale),
run `./resume_enwiki.sh` on the benchmark server. It defaults to 7z,
48 conversion workers and one concurrent transfer.
This imports the full public history into `~/two-server-uokvs/data-store`
and uses 96 record workers by default. Set `TRACES` to override the location.
The full importer downloads one shard at a time across all conversion
workers. A 429 pauses the download queue while other conversions continue. Restart from the same directory to reuse finished ranges.

For the [30,000-article comparison](EVALUATION.md#30000-article-comparison),
run `./run_30k.py prepare` first. Once the host is free, run
`./run_30k.py auto`. It budgets 24 hours for the complete four-wave and
one-server runs plus a timed prefix of the original walk.

For a day on the 96-core benchmark host, use `./run_parallel.py auto`.
On first use it downloads five English Wikipedia history ranges (823 MB)
and generates the cached trace. Run `./run_parallel.py prepare` ahead of
time to keep this step outside the 24-hour budget. The runner builds the
encrypted evaluator, runs short pilots and selects an English Wikipedia
subset using the measured throughput of all three variants.
Use `./run_parallel.py estimate` to stop after calibration. See the
[parallel evaluation instructions](EVALUATION.md#parallel-evaluation).

For the small English Wikipedia comparison, run `ONLY=enwiki-64 ./run_server.sh`.
It uses the [bundled 64-article trace](samples/README.md). It never invokes
the full Wikipedia downloader. Use the same build dependencies described
under [English Wikipedia history](#english-wikipedia-history).

```
RUSTC_BOOTSTRAP=1 cargo build --release
./run_server.sh                # full suite including English Wikipedia
BIG=1 ./run_server.sh          # also use a 16 GB database for the microbenchmarks
ONLY=sim ./run_server.sh       # simulations only (ONLY=bench: benchmarks only)
ONLY=ring ./run_server.sh      # only the landing-ring grid
ONLY=mkse ./run_server.sh      # the 2PC walk checks and available MKSE traces
ONLY=enwiki-64 ./run_server.sh # bundled 64 articles, 32 batches, all three variants
./run_enwiki.sh                # download the pinned English export and run all three
ONLY=enwiki ./run_server.sh    # complete three-way replay with a supplied history
ONLY=enwiki-mkse ./run_server.sh  # separate MKSE log and DocMap accounting
ONLY=evaluate ./run_server.sh  # all three ValMaps, full encryption, synthetic
ONLY=enwiki-evaluate ./run_server.sh  # configurable English replay for pilot runs
MU=65536 ./run_server.sh       # smaller simulations
```

Results go to `results/<host>-<date>/`, one text file per experiment, plus
`machine.txt` and `stash_summary.txt`. The stash grid runs one process per core.
The standalone DPF and placement microbenchmarks remain single-threaded.

## English Wikipedia history

Run from `twoserver-impl` with the matching `../updatable-okvs` source
alongside it. The server bundle contains both. On a 64-bit Linux host use
current stable Rust with Cargo, a C++ toolchain, CMake, GMP including
libgmpxx, OpenSSL development headers, Python 3.10+ with venv, and GNU sort.
The build needs network access for Cargo dependencies. For example, on
Debian or Ubuntu with Rust installed, the system packages are
`build-essential cmake pkg-config libgmp-dev libssl-dev python3 python3-venv git`.

```sh
./run_enwiki.sh
```

This builds the class-group evaluator first, downloads the
[December 2026 English history](https://dumps.wikimedia.org/other/mediawiki_content_history/enwiki/2026-12-01/xml/bzip2/),
and creates `traces/enwiki-2026-12-01.tsv`. It then executes the original
sequential 2PC walk, one-server BFS with FrodoPIR, and the 14-round four-wave
controller on the same batches. Find the per-epoch CSV in
`results/<host>-<date>/evaluate_enwiki.csv`, with separate import and replay
logs in that directory. The shell returns a failure if an import, placement
or read check fails.

```sh
# Put the trace, scratch files and results on large mounted volumes
TRACES=/scratch/history OUT_ROOT=/data/results ./run_enwiki.sh
# Reuse a prepared trace or a local export with its SHA256SUMS
ENWIKI_TRACE=/data/enwiki.tsv ./run_enwiki.sh
ENWIKI_DUMP_DIR=/data/enwiki/2026-12-01/xml/bzip2 ./run_enwiki.sh
# Run the entire server suite on the downloaded trace
ENWIKI_DATE=2026-12-01 ./run_server.sh
```

Set `ENWIKI_DATE=YYYY-MM-01` to choose a different available export.
A prepared `ENWIKI_TRACE` takes precedence. The wrapper requires this
file to exist unless a source directory or date is also specified.
The importer creates a virtual environment under `TRACES` if
`${PYTHON:-python3}` lacks NLTK or tqdm. It downloads missing tokenizer
resources on first use. The default is two workers (`ENWIKI_JOBS`).

The export involves multi-terabyte network traffic. Each worker checks
SHA-256 and discards each compressed shard after parsing. It retries
transient failures and checksum mismatches up to four times. Rerun the same
command to reuse completed ranges in `<trace>.parts/` and any finished TSV.
Allow space for converted ranges, external sort and the final TSV at once.
An interrupted evaluation starts again from the prepared trace. It holds
the live corpus, one epoch of writes and the current encrypted table in
memory. Both setup and replay can take substantial time. The small checks
in [EVALUATION.md](EVALUATION.md) give costs for a single batch.

The importer uses the Simple Wikipedia event rules on public main-namespace
revisions. A document enters the index at its first revision with a recognized
keyword. Later edits count even with unchanged keywords. Hidden text is
skipped. Blanks and redirects remove an indexed document, and later content
can reinsert it. Deleted pages absent from the
public export cannot be recovered. The earlier Simple Wikipedia
`traces/wiki.tsv` remains a separate prefix experiment.

The English run counts chronological events in the whole TSV, excluding
comments and blank lines. It applies the first `floor(0.8 * events)` to
construct the live documents, lengths and postings. This folds replacements,
deletions and reinserts into the base. A revision with no keyword change
still counts. The reader saves the byte offset immediately after that prefix.
The evaluator seeks to that offset and passes every remaining event through
the log. The split is independent of physical file size and posting count.
Each interval of 3,000 appends schedules 31 padded ValMap slots with a flush
threshold of 203. The CSV counts these batches. Edits can produce multiple
appends, and log entries can remain pending at the end of the trace.
The full comparison always runs all three variants, uses 14 rounds per
four-wave batch, and sets no event or batch limit. For a pilot run,
`ONLY=enwiki-evaluate` accepts the overrides in [EVALUATION.md](EVALUATION.md).

## Separate MKSE accounting run

`ONLY=enwiki-mkse` and the full suite include the earlier log and DocMap
experiment. Its dry run sizes the batch and deletion budgets. Set
`ENWIKI_READS=0` to omit the PIR databases and sampled reads from this
experiment. Defaults are 10,000 appends per scheduling interval
(`ENWIKI_BATCH_APPENDS`) and four searches every 50 million appends
(`ENWIKI_SEARCH_SAMPLE`, `ENWIKI_SEARCH_EVERY`), plus endpoint samples.

The original walk executes the first 512 operations in 2PC and charges
the measured mean for subsequent operations. Set `TWOPC_OPS=all` to run
every operation. The four-wave clear model takes the actual insert and
replacement counts of every scheduled batch. It generates random candidate
positions and random live deletion targets, starts fresh at ValMap rebuilds,
and splits wide batches into padded groups of 31. It reports any placement
failure separately. The search CSV retains the original measured DPF costs
and adds the modeled 56-slot download and total ValMap download. Searches
use the existing MKSE read database, with a single candidate pass.

## Executed three-way comparison

Use [the evaluation guide](EVALUATION.md) for the full cost breakdown and
example runs. The `evaluate` command feeds the same versioned payloads to
the original walk, one-server BFS and four-wave controller. Each
queries the encrypted database it updates. `ONLY=enwiki-evaluate` runs
every scheduled ValMap batch of the 20% suffix by default. It is much
more expensive than the MKSE accounting run above.

## Fast placement comparison

Use the sibling checkout described under [the MKSE benchmark](#the-two-server-mkse-benchmark-mkse2).
From this directory run

```sh
RUSTC_BOOTSTRAP=1 cargo build --release --locked -p mkse2
target/release/mkse2 compare
target/release/mkse2 compare variant=naive batches=32
target/release/mkse2 compare variant=one-server
target/release/mkse2 compare variant=waves mu=1048576 load=0.75 batches=33825
ONLY=compare ./run_server.sh  # save a 32-batch run of all three
```

`compare` defaults to `variant=all mu=1024 load=0.45 batches=2 seed=1 L=256 one_s=4`.
Each batch replaces 31 distinct live versions. All variants use the same
seeded stream of old and new keys and the same candidate hash. The setup
fill is excluded from round and probe averages. A capacity failure stops
that variant and prints its step. The other variants continue.

| Variant | Code exercised | Interpretation |
| --- | --- | --- |
| `naive` | Original `SharedTable::op`, kill DPFs, `SharedTable::merge` and both record shuffles | The roughly 250-round random walk. Eight candidates, ten steps, 64 stash slots, one ring slot per write and one productive walk every 32 writes. |
| `one-server` | One-server UOKVS `Table::remove`, `insert` and `lookup` | Owner-side BFS with invalidation, four candidates, 20 expansions and 16 stash slots. Set `one_s=8` for equal candidate counts. There is still owner work and communication. |
| `waves` | Clear four-wave Robin Hood reference | Eight candidates, one attempt per movable item per wave, 56 buffer slots, 348 padded probes per batch. No measured 2PC depth. |

For a full ring cycle use `batches=32`. For a quick depth check `L=1`
reduces the record payload. The original `walk-check`, `walk-bench` and
`mkse` commands remain available. See [the comparison notes](PLACEMENT.md)
for measured results, assumptions and candidate online schedules.

## What each experiment checks

| Command | Claim in the paper |
| --- | --- |
| `sim uniformity` | Every revealed address is uniform, for inserts, version-in-key updates, deletes and dummies alike, and consecutive addresses are independent. The 2PC walk relies on this to reveal addresses (Lemma `fresh`). Also checks that an update's addresses are no more likely than chance to hit the old version's candidates, and that every operation reveals exactly `alpha` addresses. |
| `sim marks` | Deletion without tombstones: marks per field at a visit, the overflow probability of a sketch of size `t`, and a safety check that no dead item is ever displaced without being detected (`safety-violations` must be 0). |
| `sim stash` | Kill marks against tombstones-until-rebuild, and productive padding on or off: stash size, moves, and the share of buckets held by dead items. With `ring=B`, the landing ring: the visible stash is rewritten every B operations, each operation writes `ring_r` ring slots, and removals are deferred. With `merge_walks=W` (and `productive=0`), productive walks run only at each rewrite, with W * alpha addresses. Reports leftovers per operation, the live stash at each rewrite (the stash capacity needed), refreshes per operation, and a check that no deleted item is placed back (`resurrections` must be 0). |
| `sim relay` | Table 3: single-server relay with displacement padding against the natural walk. |
| `bench ddh` | Re-encryption per 8 KB bucket (256 Ristretto elements): fixed-base refresh (the R2 pad, also client decryption) and the hash-to-curve plus variable-base refresh of the item-key-share variant (S-A). |
| `bench dpf-write` | Server cost of one DPF write in the linear-OKVS alternative: full-domain expansion with 8 KB outputs. |
| `bench dpf-read` | Server cost of one two-server DPF read: control-bit expansion plus XOR scan. Answers are verified. |
| `bench check` | DPF correctness. |

Every command takes `key=value` arguments; run a binary with no arguments for
the list. Common simulator keys: `mu s alpha load ops epoch seed productive
killmarks sweep mix=insert,update,delete,dummy ring ring_r`.

## The two-server MKSE benchmark (`mkse2`)

`mkse2` depends on the MKSE workload of updatable-okvs, branch
`two-server-lib`, which must sit next to this repository as `../updatable-okvs`
(on the server: `~/updatable-okvs` next to `~/two-server-uokvs`; on a laptop a
symlink, e.g. `ln -s MKSE/implementation ~/Research/uokvs/updatable-okvs`). Its
dependency frodo-pir needs `RUSTC_BOOTSTRAP=1` (set by `run_server.sh`). The
Enron data goes at `./data` (a symlink; ignored by git) or `DATA=...`.

| Command | What it does |
| --- | --- |
| `mkse2 walk-check` | Runs the 2PC walk and a plaintext reference side by side and checks, after every operation, the revealed positions, every bucket, the kill-mark power sums, the stash, the ring, the record sources, and that every record decrypts to its item after the shuffles. |
| `mkse2 walk-bench` | Cost of one ValMap operation at a given table size: 2PC rounds, bytes and compute, kill-DPF evaluation, record refreshes and shuffle, ring merges. |
| `mkse2 mkse --trace traces/enron.tsv ...` | The same on a timestamped event trace (inserts, edits as keyword diffs, deletions) replayed in order; build traces with `updatable-okvs/data/enron_trace.py` (Enron: Date, X-Origin, deleted-items folders with a modeled deletion delay) and `wiki_trace.py` (a Wikipedia revision-history dump). Reports where ValMap deletions come from. |
| `mkse2 mkse --data data ...` | The MKSE workload of `uokvs_bench design` (same flags; defaults: random walk, s = 8, alpha = 10) on the full two-server design: each ValMap operation runs as the 2PC walk and record shuffle (the first `--twopc-ops`, the rest charged the mean), and sampled searches read ValMap by DPF (one pass for all candidates) and DocMap by DPF over a cuckoo batch code, with every answer checked. Writes `_ops.csv`, `_search.csv` and a summary row. |

What `mkse2` implements: semi-honest two-party computation with a dealer
(`mpc.rs`; both parties in one process, every message counted, rounds measured
as the critical path); the random walk with kill marks (additive DPFs of tag
power sums, Newton's identities and an edaBit zero test at each visit), the
landing ring, and productive padding either at ring merges (default: one walk's
budget of alpha addresses per merge, one ring slot per operation) or inside
every operation (`productive=1`, which makes every stash record a shuffle
source) (`walk.rs`); the two-pass record
shuffle with a dealer permutation correlation and key-free refresh of the R2
DDH pad (`apply.rs`); DPF reads and batch codes (`reads.rs`). Owners submit
their items' candidate positions as shares, so no PRF is evaluated in 2PC.

## Not measured here

The legacy `walk-bench`, `compare` and `mkse` paths use the scalar
placeholder. `evaluate --kem class-group` measures the experimental KEM.
All runs assume a dealer. They exclude a distributed OT or PCG replacement
for it, a private joint rebuild and network latency.

## Layout

- `sim/src/table.rs`: cuckoo table with random-walk eviction, invalidation, padding, productive padding, kill marks or tombstones, and epoch rebuilds.
- `sim/src/relay.rs`: the single-server relay experiment.
- `bench/src/dpf.rs`: a Boyle-Gilboa-Ishai DPF with a fixed-key AES PRG: XOR outputs (reads, writes), additive F_p outputs (kill marks), and multi-key read passes.
- `bench/src/fp.rs`: arithmetic modulo 2^61 - 1.
- `mkse2/src/eval/`: executed sampled or full ValMap experiments, garbled controller and serialized R2 records.
- `mkse2/src/`: `mpc.rs`, `walk.rs`, `apply.rs`, `reads.rs`, `mkse.rs` (above).
- `RESULTS.md`: results of the small runs so far.
