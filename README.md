# Two-server UOKVS experiments

## Roost and both single-server posting policies

For a fresh comparison on the cached 1% English Wikipedia history, run

    ./run.py rebuild --compare-policies --threads 96

For the bundled 64-page functional check, add `--smoke` and use four workers.
The comparison uses delegated posting keys. All three measurements use
the same in-memory snapshot, shuffled updates, selected current versions
and Rayon worker pool. Execution order rotates by epoch. Every policy
reads one live chunk by PIR after each batch. DocMap is checked once on
the common workload. No archived timings or class-group build are needed.

| CSV name | Placement | Padding and retirement |
|---|---|---|
| one-server | FrodoPIR, four candidates | Free snapshot fillers, use dummy slots and retire replaced versions immediately |
| one-keep | FrodoPIR, four candidates | Retain snapshot fillers, insert fresh fillers and keep superseded versions until rebuilding |
| optimized | Roost, eight candidates | Retain all physical entries until rebuilding |

Both single-server policies use the same 16-row stash and hint updates.
The comparison uses the library's padded snapshot encoding for both.
It differs from older saved reuse timings which lacked padded setup
and a recorded worker count. The single-server hint is charged once.
Each layout starts from 83,886 padded slots in 262,144 buckets. Keep
and Roost add 31 physical entries per batch regardless of replacements.
The owner frees the padding after setup in reuse. The reported cost
includes all 11 subsequent rebuilds across 11,437 batches. The 10,514
batch prefix is also reported for comparison to the historical walk.

Read `report.md`, `lan.md` and `wan.md` in the printed directory.
Local timings are measured. LAN (1 ms, 10 Gbit/s) and WAN (80 ms,
100 Mbit/s) are projections of those same measurements. The raw
per-epoch files are in `rebuild/`. No result is accepted after an
overflow, failed lookup or mismatched workload.

The trace has a single owner. The Rust test
`delegated_read_survives_another_owners_eviction_and_rebuild` separately
checks two independent owners sharing one placement table. The test
requires an actual cross-owner eviction and verifies the old grant
still reads the current record before and after a rebuild. Neither
experiment measures a distributed deployment or the full encrypted log.

## Full English Wikipedia, optimized placement only

Use the cached December 2026 history on the benchmark server.

```sh
./run.py rebuild --full --threads 96 --hours 24
```

The runner checks the file size and header. The default input is
`~/two-server-uokvs/data-store/enwiki-2026-12-01.tsv`. To select an
existing copy, pass `--trace PATH` or set `ENWIKI_TRACE`. No imports,
pilots or baseline runs are started. Preview with `--dry-run`.

The first 80% of edits form the base. Replay proceeds chronologically
from the cutoff, with one verified parallel ValMap lookup per batch and
parallel DocMap trials for 1, 10, 100 and 1,000 documents. Each batch
represents 1,000 log appends. The owner supplies a fresh padded map every
10 million appends. We reserve all 310,000 physical slots for those 10,000
batches before choosing the snapshot size under the 45% load limit.

| Run | Buckets | Padded snapshot entries | ValMap row array alone |
| --- | ---: | ---: | ---: |
| `--full --hours 24` (default for full) | 8,388,608 | 3,464,870 | 64 GiB |
| `--full --until-end` | 16,777,216 | 4,194,300 | 128 GiB |

The second command removes the deadline and provides additional space
for later snapshots. The different table size changes the cost of a
read. Both modes stop with an error if the public snapshot capacity is
exceeded. The row array excludes the history, logical index, auxiliary
state and DocMap replicas.

The clock starts after compilation and includes loading the history,
building the base, folding, rebuilding and checking reads. Follow
`rebuild/comparison.log` in the printed result directory. Counters in
`rebuild/verified.csv` are cumulative within each epoch. At a deadline
we include only batches whose checked row was flushed, including the
completed portion of the last epoch. A setup counts once its first
batch is verified. A deadline before the first verified batch produces
no timing report. Progress files cannot restore an encrypted table.
The manifest distinguishes a timed prefix from a complete replay.

## Estimated latency

All Wikipedia timing reports include estimated latency alongside measured
local times. The defaults are `--rtt-ms 1 --gbps 10`. For a different
network, change these options on the benchmark or recalculate from
saved files without rerunning the experiments.

```sh
./run.py report RESULTS_DIR --rtt-ms 20 --gbps 1
```

We add propagation time and aggregate bytes times eight divided by the
link rate. This assumes one shared bottleneck, symmetric delays, and no
overlap between computation and transfers. We charge one owner round
trip per ordinary batch or rebuild, plus half a round trip for each
simultaneous interserver exchange. Each ValMap lookup costs one round
trip. DocMap uses one per pass. A write includes online owner, control,
record and hint delta traffic. The amortized estimate adds every later
rebuild and excludes initialization. For the two saved baselines we model
publication of each encrypted table replica including its auxiliary rows,
plus one-server client state. For optimized placement we count padded
owner submissions and all sequential placement exchanges. No queueing,
framing or offline dealer traffic is included.

These estimates never delay execution or determine the 24-hour cutoff.
An asterisk marks a propagation-only estimate on an older result missing
byte counts. The saved model is in `network.json`. Read summaries include
`estimated_latency_ms`. The optimized summary separates
`estimated_write_ms`, `estimated_write_with_rebuild_ms` and
`estimated_read_ms`.

## Four exchanges between rebuilds on the 1% sample

Run only the optimized four-round placement on the cached 1% English
Wikipedia history. The report reuses the original naïve and one-server
measurements.

```sh
./run.py rebuild --threads 96
```

The runner checks the sample digest and never starts a download. Use
`--trace PATH` to point to the same TSV elsewhere. For a short optimized
check, `./run.py rebuild --smoke --threads 8` forces one rebuild on 64
bundled articles. The fixture uses a shorter epoch and has no saved
baseline comparison or numerical overflow guarantee.

We start with the first 80% of edits and run the remaining 11,437
complete batches once. Each batch includes a verified parallel ValMap
lookup. Parallel DocMap trials share this replay. The runner saves the
counters after batch 10,514, partway through an epoch, and keeps going.
The report compares all three layouts on those 10,514 batches with ten
rebuilds, then optimized and one-server on 11,437 batches with eleven
rebuilds. It checks epoch sizes, writes, replacements and live counts
against the saved results. No pilot or time limit applies.

`samples/enwiki-rebuild-baselines.json` contains the relevant columns
from the original matched and complete replays, two read-only results
and the SHA256 digests of the source files. The original output directories
are unnecessary. The walk used 96 workers. One-server used its own worker
pool of unrecorded size. The older replay did not record the read mode.
The report shows the separate 100-query parallel read measurements on
the initial snapshot independently of the replay totals.

Every million appends the owner folds the posting lists. We rebuild each
encrypted ValMap from the resulting chunks. For optimized placement we
shuffle and pad each snapshot to 83,886 entries in 262,144 buckets.
Between snapshots all 31 slots consume space, even a replacement or filler.
The owner tracks live versions. The servers see the physical moves and
receive no retirement requests. An old key can still read a retired
version during the epoch. Each read requests eight positions and the
56-row buffer in one round.

See `results/enwiki-rebuild-*/report.md` and `rebuild-summary.csv`.
`rebuild/{comparison,matched}.csv` contains only the new optimized
measurements. `rebuild/baselines.json` holds a copy of the saved inputs
for offline reporting. Amortized write time counts every rebuild after
setup exactly once. Total ValMap time also counts initialization and reads. For optimized
placement, each rebuild takes 2,706 sequential groups of four exchanges,
giving 14.41 exchanges per ordinary batch including rebuilds. The initial
setup and owner submissions are separate. The report counts traffic and
rounds analytically and measures local work with a single replicated
database image. It excludes network latency, shared trace processing
(including folding postings and common input derivation), and the
additional check of every optimized snapshot entry. The benchmark uses
reproducible seeds and keeps reference data locally. It implements the
owner-supplied snapshot construction, with no private server compaction.

## Reproducing the earlier 14-round experiments

Run the earlier Wikipedia update and read experiments from the repository root.

```sh
./run.py paper --threads 96
```

The runner builds once and runs two workloads. Each uses the first 80% of
its chronological edits as the base and replays the remaining 20%. Both
measure parallel reads during replay.

| Workload | Data | Comparison |
| --- | --- | --- |
| `baseline` | Deterministic 1% sample of English Wikipedia | Original 2PC walk, one-server UOKVS and four waves on the same updates |
| `continuous` | Full English Wikipedia | As many consecutive four-wave batches as fit in 24 hours |

**A missing full trace can trigger a multi-terabyte import.** Preview the
configuration with `./run.py paper --dry-run`. For a local check, `./run.py smoke`
runs four batches on 64 bundled articles, including all three ValMaps and
DocMap retrieval. It uses eight workers by default.

## Setup

Place the matching `updatable-okvs` checkout (branch `two-server-lib`) at
`../updatable-okvs`. Use stable Rust with Cargo, Python 3.10+ and GNU sort.
On Ubuntu install `build-essential`, `cmake`, `pkg-config`, `libgmp-dev`,
`libssl-dev`, `python3-venv` and `git`. The runner sets `RUSTC_BOOTSTRAP=1`
for portable SIMD and builds with `-C target-cpu=native`.

The data directory defaults to `$HOME/two-server-uokvs/data-store`. Set
`TRACES` to use another volume, `ENWIKI_TRACE` for an existing complete dated
TSV, or `ENWIKI_DUMP_DIR` for a local export with SHA256SUMS. The importer
reuses completed ranges and the cached 1% sample.

```sh
./run.py prepare --check
./run.py prepare
```

Preparation is optional when running `paper`. To repeat just one workload,
use `./run.py paper --stages baseline` or `./run.py paper --stages continuous`.

## What a read measures

**ValMap.** Each write batch includes a checked PIR lookup of a live chunk,
preferring a newly written version. Both two-server layouts evaluate their
DPF shares concurrently and open candidate and auxiliary records in parallel.
The one-server baseline runs batched FrodoPIR in the same worker pool.
The default ValMap read uses one request.

**DocMap.** Both workloads sample the live index during the same edit replay.
The evaluator builds the document database at the first sampled edit boundary,
applies subsequent row changes and repacks, and releases it after sampling.
At each of the first five eligible checkpoints it retrieves 1, 10, 100 and
1,000 documents. A checkpoint follows an edit after at least one more batch
interval of log appends. The benchmark checks the result IDs against the
reference index and every returned row against the current database.

DocMap is shared across placement layouts and measured once per history.
Its timer includes DPF key generation, concurrent server evaluation and
reconstruction. It excludes keyword selection, indexing and verification.
The ValMap and DocMap samples use different queries. Their timings describe
individual operations and should not be added to estimate a whole search.

```sh
./run.py paper --sizes 1,10,100 --docmap-queries 5 --buckets 4096
```

Each document row represents a 1,024-byte chunk with a simulated ciphertext
aligned to 1,064 bytes. Three replicas distribute requests over buckets.
A pass queries every nonempty bucket with padding. An overflow needs another
pass. If no keyword matches the requested number of documents exactly, a
seeded selection takes that many documents from the closest larger result.
The raw CSV records both the requested and actual match counts.

## Results

Each run creates `results/paper-YYYYMMDD-HHMMSS/` under the configurable
`OUT_ROOT`. Start with `report.md`, which updates after each workload.
`manifest.json` records the invocation, inputs and completed workloads.
`machine.txt` records build and host information.

| File | Meaning |
| --- | --- |
| `baseline/matched.csv` | Equal prefixes for all layouts, including write and ValMap read times |
| `baseline/comparison.csv` | Total work by layout and epoch |
| `continuous/verified.csv` | Consecutive checked batches flushed during replay |
| `continuous/summary.json` | Verified prefix, appends, real writes and buffer peaks |
| `{baseline,continuous}/docmap.csv` | Per-query document counts, batch positions, scans, bytes and times |
| `{baseline,continuous}/docmap-summary.csv` | Means grouped by result size |

To regenerate tables from new or previously saved runs, use
`./run.py report RESULTS_DIR [MORE_DIRS ...]`. This works offline.
Older runs retain their recorded read modes.

The baseline uses encrypted pilots and a 20% reserve to pick a matched walk
prefix under a soft 24-hour target. The one-server and four-wave methods
complete the sample even if they exceed the target. Use `--baseline-hours`
or `--naive-batches` to change planning. The full-history run has a separate
`--hours` deadline covering scans, setup, document sampling, rebuilds, writes
and reads. Only complete checked batches count. A progress log cannot resume
a partially evaluated encrypted table.

## Reproduction notes

<details>
<summary>Input selection, caching and smaller experiments</summary>

The default source is the December 2026 English Wikipedia public revision
history. The importer checks each compressed range against the dated manifest.
It converts public main-namespace revisions to posting deltas and externally
sorts events. Hidden text and pages absent from the export are unavailable.
The 1% sample keeps every event for the lowest SHA-256 ranks of
`enwiki/<page ID>` among final live articles, rounding the sample size down.

Remote import uses one downloader and 48 converters by default. Set
`ENWIKI_JOBS` to adjust conversion parallelism. A 429 pauses downloads for
at least 60 seconds and honors a longer Retry-After. The 7z reader accepts
`7zz`, `7z` or `bsdtar`. On Ubuntu the runner can extract 7zip locally under
`~/.local/share/enwiki-7zip`. Set `ENWIKI_FORMAT=bzip2` for bzip2.
Use `ENWIKI_MIN_REUSED` to require a minimum number of existing ranges.
For a local 7z export, retain the matching `../bzip2/SHA256SUMS` when reusing
older bzip2 conversions. Keep one importer per host.

| Command | Purpose |
| --- | --- |
| `./run.py sweep prepare` | Verify or generate the nested 527–5,632 article samples |
| `./run.py sweep estimate` | Calibrate a smaller three-way replay |
| `./run.py subset auto` | Run 30,000 articles under a time limit |
| `./run.py suite sim` | Run placement simulations |
| `./run.py suite bench` | Run primitive microbenchmarks |
| `./run.py suite evaluate` | Check one synthetic write batch |
| `./run.py bounds` | Compute the four-wave placement schedule |
| `python3 -B -m unittest discover -s tests` | Test the experiment runner |

The `valmap` and `docmap` commands remain available for diagnostics on a cached
80% base without repeating writes. Neither is a stage of `paper`.
Use `./run.py --help` to list commands.

### Bundled trace provenance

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


The [nested sample manifest](samples/enwiki-parallel.json) pins the original five
ranges. The [30,000-article recipe](samples/enwiki-30000.json) adds 24,368
articles from disjoint ranges. Both sort whole histories before splitting.
The derived traces and compressed cache stay outside Git.

</details>

<details>
<summary>Placement, record sizes and interpretation of counters</summary>

| Variant | Write path | One search request |
| --- | --- | --- |
| `naive` | Original sequential 2PC random walk, ten steps, 64 stash slots, 32-slot ring and its original merge schedule | Eight DPF candidates per chunk and 96 auxiliary records once |
| `one-server` | Owner BFS, 20 expansions, 16 stash slots, re-encryption of all accessed buckets and stash, incremental PIR database updates | Four candidates per chunk through FrodoPIR or Spiral and 16 stash records once |
| `waves` | Four waves of 87 lanes. Each real lane tries at most one new candidate per wave. One arithmetic mark check per wave, with equality, arbitration, compaction and routing in garbled circuits | Eight DPF candidates per chunk and 56 pending records once |

Both two-server variants use the same record representation, candidate
count and mark capacity. The current-version keys are derived before
measurement. One request includes the auxiliary records even for a direct
hit. No response determines a second request. The Rust evaluator option
`--one-s 8` makes the candidate counts equal.

Each paper workload schedules 31 slots per 1,000 log appends and uses a flush
threshold of ten. A single edit can generate several appends. Public ValMap
rebuilds occur every million appends for the sample and every ten million
for the full history. DocMap repacks preserve pending postings.

[The four-wave evaluator](mkse2/src/eval/wave.rs) defaults to **14 online
rounds per batch** with a semi-honest dealer. A round permits simultaneous
messages. Four waves require five circuits because the final addresses
still need resolution. Each circuit takes two rounds. One batched arithmetic
exchange precedes each of the four resolution circuits.

| Rounds | Work completed |
| --- | --- |
| 1–2 | Filter buffer deletions and open wave 1. |
| 3–5 | Check marks at the first addresses, resolve wave 1 and open wave 2. |
| 6–8 | Resolve wave 2 in the same way and open wave 3. |
| 9–11 | Resolve wave 3 and open wave 4. |
| 12–14 | Resolve wave 4, compact, update shared metadata and produce the final shuffled routing. Overlap both record transfers with this stage. |

* `write_rounds` counts online server-to-server dependencies for the
  measured batches including ring merges. The one-server owner still
  communicates. `owner_bytes`, `control_bytes` and `record_bytes` separate
  submission, interserver control and the two record passes. Add the last
  two to compare interserver traffic.
* `gc_inputs`, `gc_ands` and `gc_dealer_bytes` describe the streamed
  garbling, labels, masks and routing correlations. The total
  `gc_dealer_bytes` includes the arithmetic preprocessing reported in
  `field_dealer_bytes`. Count it once. For waves, `wave_rounds_per_batch`
  records the selected schedule even in a setup-only row. The walk reports its
  arithmetic and bitwise triples, daBits and edaBits as counts. A zero
  in the GC column for the walk says nothing about the cost of generating
  those correlations.
* `read_rounds` counts single-stage lookups, one per nonempty query batch.
  `checked` counts verified chunk values. Read uploads and downloads include
  both DPF servers where applicable. Frodo's packed hint deltas and
  database-dependent client state are separate columns.
* Times are seconds on one machine. Write time includes simulation of
  both parties and preprocessing, record encoding and shuffles. Read
  time includes trial decryption. `read_server_s` uses the mean server time
  for DPF. Wall time varies with hardware and other activity. These are
  local measurements with protocol traffic counted from message formats.
  No sockets, network delay or OT-based dealer replacement are included.

## Record encoding and scope

The one-server record has 35 bytes of nonce, metadata and check overhead.
For the two-server record, a keyed digest and length precede the payload.
Each 29-byte chunk is reversibly encoded in a Ristretto point using an
even counter and a fixed high byte. R2 adds a fixed-base pad per point.
The experimental class-group KEM stores a ciphertext of the pad scalar and
an independent encryption of zero under the same key. A pass adds a fresh
scalar to the pad and ciphertext, blinds the ciphertext with a power of
the zero encryption, and updates that zero encryption independently.
The four serialized forms occupy 2,432 bytes. At the default payload
the one-server record is 8,192 bytes and the class-group record is
11,456 bytes. The two-server bandwidth comparison includes this expansion.

This is a reproducible research benchmark with seeded coins and a trusted
dealer. The shared-state checker can reconstruct internal state. The new
garbling, key privacy and rerandomization require independent security
analysis. No production security claim follows from the functional tests.

The additional `read_server_wall_s` field measures the server phase including
overlap. The report divides cumulative times by the total number of checked
batches across all epochs.

</details>

<details>
<summary>Buffer sizing and rebuild-free experiments</summary>

The scale runner retains 56 readable slots and eight deletion marks per
bucket per candidate index. The conditional calculation below bounds only
**placement buffer overflow in one epoch**. It assumes fresh independent
uniform positions conditional on past probes, choices independent of unseen
positions, no candidate reuse by a version, atomic batches, and exact
deletions before placement. It excludes mark overflow, tag collisions,
log capacity and protocol security. An experiment spanning several epochs
must account for each epoch separately.

For each power-of-two table size m from 2^16 through 2^25, the runner caps
live versions at n = floor(0.45 m), including unplaced versions. Setup
uses groups of up to 31, followed by at most B = floor(m/31) update batches.
It charges all 31 slots against the budget even for dummy inputs. Table
sizing uses the full epoch in advance, including any unmeasured suffix.

## Calculation

Run `./run.py bounds` to evaluate [the placement bounds](experiments/bounds.py). Write ρ = 0.45.
In a wave, resolve contenders in lane order with higher probe age winning.
A loser waits until the next wave. This gives one loser for each occupied
probe, even with several contenders at one bucket.

* A movable input produces another movable item with conditional probability
  at most ρ in each wave. The item can change identity. After four waves
  the number still movable at any boundary is dominated by a sum of
  independent Binomial(31, ρ^(4j)) variables for cohort ages j ≥ 1.
  Convolve 256 cohorts and bound older survivors by their expected count.
* At most n + 31B free hits occur over the epoch. After i free hits the
  occupied probability is at most min(i/m, ρ). Bound total attempts by
  independent geometric waiting times for these hits. Use their generating
  functions at 1.002 and round failure probabilities up in groups of 1,024.
* A loss at age at least r requires both contenders to have age at least r.
  It must repeat a position in the subsequence of probes of age at least r.
  Membership is decided before exposing a position. Pad this stream with
  fresh addresses to a deterministic length h. On paths with at most h
  such probes, the losses bound the next level's attempts. No conditioning
  on the eventual length is needed.
* Split h at b = min(h, floor(−m log(1−ρ))). For the prefix, repeats equal
  b − m plus the number of empty buckets. Any j fixed buckets are all empty
  with probability (1−j/m)^b ≤ ((1−1/m)^b)^j, so the empty-count generating
  function for z ≥ 1 is bounded by the binomial one with m trials and
  probability (1−1/m)^b. For b ≤ m, another bound uses repeat probabilities
  at most (i−1)/m on probe i and the arithmetic-geometric mean inequality
  to replace them by (b−1)/(2m). For the suffix use Binomial(h−b, ρ).
  Add the two upper quantiles to bound losses at this level.

The attempt bound and two tails for each of eight levels use 10^−15 each.
The last loss bound e reserves slots for exhausted items. For capacity q
add 17 × 10^−15 to the movable tail at q + 1 − e multiplied by
ceil(n/31) + B boundaries. The smallest q meeting 2^−40 in this calculation
is reported as sufficient. The implementation continues to use all 56.

## Real-history check

With 65,536 buckets the calculation allows 2,114 post-setup batches and
19 slots suffice under the assumptions. In the 5,632-article clear replay
at threshold 10, 18 placement seeds completed 469 batches each. Of 10,442
real writes, 10,014 replaced an old version, growing live chunks from
22,085 to 22,513. The largest buffer held four items during setup and
three during replay. No exhausted version remained at a checked boundary.
The maximum mark count was five of eight. This shorter trace ended at
34.35% load. Its observed peaks do not establish a smaller safe capacity.

## Rebuild-free Wikipedia replay

The [wave_horizon example](mkse2/examples/wave_horizon.rs) replays a
chronological TSV with the four-wave placement reference. It retains
actual chunk versions, replacement targets, shuffled slot order and
padding. The workload seed stays at 1. Placement seeds change the
candidate hashes, tags and padding coins. No edits are repeated.

```sh
export RUSTC_BOOTSTRAP=1 RUSTFLAGS='-C target-cpu=native'
cargo build --release --locked -p mkse2 --example wave_horizon
driver=target/release/examples/wave_horizon
trace=results/enwiki-parallel-20261221-064037/enwiki-5632.tsv
"$driver" --trace "$trace" --loads 45,50,55,60,65,70,75,76,77,78,79,80,85,90 --mu 65536 > base.csv
"$driver" --trace "$trace" --build-frac 0 --loads 45,55,60,65,70,71,72,73,74,75,77,80,85,90 > full-history.csv
"$driver" --trace "$trace" --build-frac 0 --b 50 --loads 55,60,65,70,72,75 > frequent.csv
"$driver" --trace "$trace" --b 1000 --theta 10 --mu 65536 > threshold10.csv
```

Use the path to the extracted TSV from your run. The defaults are
18 seeds, an 80% base, 100 appends per batch and a flush threshold of 1.
Both runs with `--build-frac 0` start empty. The load targets express
the ratio of final live chunks to buckets as percentages.
Each percentage sets the table size by rounding up the required number
of buckets, with no power-of-two padding. The optional `--mu` adds a
specific table size. The load grows during replay. Use `--counts-only`
with the same workload options for cumulative writes and live chunks by
batch. `--seeds` sets the number of placement trials. Use
`RAYON_NUM_THREADS` to limit concurrent trials and memory.

The experiment disables scheduled ValMap rebuilds, permits DocMap repacks
and measures the pending postings needed in snapshots. The pending log
can grow, especially with a larger flush threshold. This experiment
measures placement only and excludes encryption, PIR, and network costs.
The model stops at the first failure. Only fully completed batches count
toward `complete_writes`, which excludes setup and dummy slots.
`replay_peak` and `mark_peak` include the failing attempt.
`exhausted_peak` counts pending versions that have tried all eight
candidates, measured after successful batches. Every complete run checks
all final live versions. Completion establishes only the observed duration.

</details>

<details>
<summary>Historical simulation and microbenchmark results</summary>

Full-size run: `results/ben-20261210-1214/` on `ben`, an AMD Ryzen Threadripper
PRO 9995WX (96 cores; benchmarks are single-threaded), at commit bf0ea25.
Simulations use mu = 2^20 buckets, alpha = 10, load 0.5, and 4·mu operations,
split evenly among inserts, version-in-key updates, deletes and dummies. They
rebuild every mu operations unless noted, and use s = 4 except in the stash
grid. The small runs from the 2-core cloud VM (mu = 65,536) agree with
everything below.

## Revealed addresses are uniform

Chi-square over 256 bins, per operation type, seeds 1–3:

| Type | p-values (seeds 1, 2, 3) |
| --- | --- |
| Insert | 0.78, 0.39, 0.33 |
| Update (version in key) | 0.14, 0.72, 0.70 |
| Delete | 0.83, 0.15, 0.39 |
| Dummy | 0.14, 0.23, 0.45 |
| Consecutive pairs (16×16) | 0.51, 0.79, 0.042 |

- **Uniformity.** One of 15 tests falls below 0.05, which is what chance predicts.
- **Fixed count.** Every one of the 4.2 million operations per run revealed exactly alpha addresses.
- **No update linkage.** About 10.5 million addresses per run came from updates. Of these, 36, 40 and 45 hit the old version's candidates, against 40 expected by chance (s/mu = 3.8e-6) and 41, 41 and 50 for a random-position control.

## Kill marks are safe, and t = 8 is ample

| Run | Kills | Safety violations | Mean marks per field at a visit | P(field > 2) | P(field > 4) | Most marks seen |
| --- | --- | --- | --- | --- | --- | --- |
| even mix, no sweep | 2.10M | 0 | 0.041 | 5.8e-5 | 5.6e-8 | 5 |
| even mix, 10 sweep visits/op | 2.10M | 0 | 0.022 | 1.0e-5 | 0 | 4 |
| 80% of operations kill a key | 2.94M | 0 | 0.057 | 1.4e-4 | 2.3e-7 | 6 |

Each run covers about 1.8 × 10^8 field visits (3.5 × 10^8 with sweep).

## Stash: kill marks are essential, and productive padding pays off at s ≥ 6

Stash mean (max). "Tombstones" leave dead items in place until the rebuild:

| s | Epoch | Tombstones | Tombstones + productive | Kill marks | Kill marks + productive |
| --- | --- | --- | --- | --- | --- |
| 4 | mu | 22,047 (105,720) | 19,825 (99,055) | 4,535 (10,986) | 4,435 (10,897) |
| 4 | mu/2 | 5,119 (15,045) | 4,484 (12,823) | 2,531 (4,873) | 2,403 (4,687) |
| 6 | mu | 11,130 (73,494) | 4,171 (45,172) | 379 (1,097) | 186 (751) |
| 6 | mu/2 | 1,142 (4,652) | 152 (655) | 205 (415) | 63 (188) |
| 8 | mu | 10,003 (67,114) | 909 (21,319) | 211 (383) | 5.7 (51) |
| 8 | mu/2 | 995 (4,059) | 2.5 (52) | 146 (248) | 1.1 (52) |

- **Dead items.** They hold about 4% of buckets under kill marks, against 12% (epoch mu/2) to 22% (epoch mu) under tombstones. Tombstones also roughly double the moves per operation (1.2–1.6, against 0.7–0.9).
- **s = 4 is not viable** under this churn. Too many items exhaust their states.
- **Recommended setting: s = 8 with kill marks and productive padding.** The stash stays at a mean of 1–6 items and never exceeds 52, so 64 stash slots would have sufficed. The maximum of about 52 appears regardless of epoch and is most likely set right after a rebuild.

## Relay padding (paper Table 3)

mu = 20,000 and mu = 2^20 agree to within 3%:

| s | Natural: stash/op | Displacement: stash/op | Displacement: moves/op |
| --- | --- | --- | --- |
| 4 | 0.036 | 0.150 | 1.03 |
| 8 | 0.0022 | 0.111 | 2.52 |
| 16 | 0 | 0.043 | 4.60 |

## Microbenchmarks (one core)

| What | Threadripper | Cloud Xeon 2.3 GHz | Earlier estimate |
| --- | --- | --- | --- |
| Fixed-base refresh, 256 elements (R2 pad; client decryption) | 2.52 ms | 2.9–3.0 ms | part of 5–25 ms |
| Hash-to-curve + variable-base refresh, 256 elements (S-A) | 8.61 ms | 12.9–14.1 ms | 13 ms |
| DPF write, 8 KB outputs, per 16 GB of share | 4.2 core-s | 8.5–9.4 core-s | 16 core-s |
| DPF read, 8 KB rows, 16 GB | 0.03 s expansion + 0.32 s scan | 0.06 + 0.71 s | 1 s |

- **What the DPF read scan touches.** Each server XORs only the rows whose control bit is set, about half of them. The quoted GB/s is over the whole database.
- **Not yet measured:** the class-group KEM, the 2PC walk, and the two-pass shuffle.

## Landing ring (mu = 2^20)

The visible stash is rewritten every B operations and at every rebuild. Each
operation writes r = 2 ring slots, and removals are deferred to the rewrite.
σ is the largest live stash at any rewrite, i.e. the stash capacity the run
needed. Runs use 4·mu operations, kill marks and productive padding (at most
one productive walk per operation with the ring). The ring rows are from the
cloud VM after a fix that counts the stash a rebuild leaves; the no-ring
column is from `results/ben-20261210-1214`.

| s | Epoch | σ, ring | Refreshed per op per server, ring (B = 32) | Without ring (α + σ) | Reader download, ring (σ + rB) | Without ring |
| --- | --- | --- | --- | --- | --- | --- |
| 6 | mu | 762 | 35.8 | 761 | 826 | 751 |
| 6 | mu/2 | 176 | 17.5 | 198 | 240 | 188 |
| 8 | mu | 58 | 13.8 | 61 | 122 | 51 |
| 8 | mu/2 | 66 | 14.1 | 62 | 130 | 52 |

- **Cost for other B.** Refreshes per operation are α + r + σ/B: at s = 8, 15.6 for B = 16 and 12.9 for B = 64.
- **Ring capacity.** No operation produced more than one leftover, so r = 2 never overflowed.
- **Safety.** No deleted item was placed back (resurrections = 0).
- **When it helps.** The ring cuts refreshes 21× (s = 6, epoch mu), 11× (s = 6, epoch mu/2) and 4.4× (s = 8). It adds rB slots per read.
- **Earlier ring runs.** The "live stash at a rewrite" in `results/ben-20261210-1324` misses the stash a rebuild leaves, so it understates σ and shrinks as B grows. Ignore that column there; the other columns are valid.

## Productive padding at ring merges (mu = 2^20, container, 2 cores)

`sim stash` with kill marks, the landing ring (B = 32), epoch mu, 4 mu operations.
"Per op" is productive padding inside every operation (one walk at most);
"merge walks W" runs productive walks only at each ring merge, with a budget of
W * alpha addresses. Sources = records each server refreshes per operation in
the record shuffle (per-op productive padding must take all sigma stash records
as sources, because the moved item comes from a secret stash slot).

| s | epoch | productive padding | live stash at a rewrite: mean / max | shuffle sources per op |
| --- | --- | --- | --- | --- |
| 8 | mu | none | 211 / 383 | 27.0 |
| 8 | mu | per op | 6.1 / 58 | 74.8 |
| 8 | mu | merge walks 1 | 5.2 / 52 | 16.9 |
| 8 | mu | merge walks 2 | 5.4 / 50 | 17.2 |
| 8 | mu | merge walks 4 | 5.1 / 57 | 18.0 |
| 8 | mu/2 | per op | 0.7 / 66 | 83.1 |
| 8 | mu/2 | merge walks 1 | 0.9 / 54 | 17.0 |
| 6 | mu | per op | 183 / 762 | 800.8 |
| 6 | mu | merge walks 1 | 182 / 702 | 37.3 |
| 6 | mu/2 | per op | 56 / 176 | 196.5 |
| 6 | mu/2 | merge walks 1 | 61 / 168 | 20.6 |

- One merge walk (alpha addresses every 32 operations) keeps the stash where per-operation productive padding keeps it, at a fraction of the shuffle cost. More merge walks do not help: stash inflow is about 7e-4 items per operation.
- Without productive walks inside operations, an operation's only possible leftover is its own item, so one ring slot per operation (r = 1) suffices; no run had more than one.

The 2PC walk at mu = 2^18 (`mkse2 walk-bench`, s = 8, sigma = 64, B = 32,
both servers' compute on this container): with per-op productive padding (r = 2),
154 record refreshes per operation (718 ms) plus 6.5 amortized at merges; with
one merge walk (r = 1), 24 per operation (73 ms) plus 6.6 at merges (21 ms).
The kill-mark DPFs (s full-domain evaluations per operation, 280-420 ms) are
now the largest cost; 2PC compute is under 1 ms and 227 rounds per operation
plus 22 amortized at merges.

</details>
