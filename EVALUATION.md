# Executed ValMap comparison

The `mkse2 evaluate` driver uses the same insertion order, old version
keys, replacement payloads, sampled queries and candidate hash for all
three tables. Each search goes to that variant's own updated ciphertexts.
A successful check recovers the bytes of the requested live version.

| Variant | Write path | One search request |
| --- | --- | --- |
| `naive` | Original sequential 2PC random walk, ten steps, 64 stash slots, 32-slot ring and its original merge schedule | Eight DPF candidates per chunk and 96 auxiliary records once |
| `one-server` | Owner BFS, 20 expansions, 16 stash slots, re-encryption of all accessed buckets and stash, incremental PIR database updates | Four candidates per chunk through FrodoPIR or Spiral and 16 stash records once |
| `waves` | Four waves of 87 lanes. Each real lane tries at most one new candidate per wave. One arithmetic mark check per wave, with equality, arbitration, compaction and routing in garbled circuits | Eight DPF candidates per chunk and 56 pending records once |

Both two-server variants use the same record representation, candidate
count and mark capacity. The current-version keys are derived before
measurement. One request includes the auxiliary records even for a direct
hit. No response determines a second request. The one-server option
`--one-s 8` makes the candidate counts equal.

## English Wikipedia at scale

Use the two sibling source trees in the server archive and the dependencies
in [the build instructions](README.md#english-wikipedia-history).
From `twoserver-impl` on the host with the large disk, run

```sh
./resume_enwiki.sh
```

On a restart, first set `ENWIKI_MIN_REUSED` to the number of completed
ranges in the old log. For example, after 806 completed ranges, run

```sh
export ENWIKI_MIN_REUSED=806
./resume_enwiki.sh --check
# After the check succeeds, stop the old importer in its terminal with Ctrl+C.
./resume_enwiki.sh 2>&1 | tee -a scale.log
```

The check reads the checksum manifests and counts existing range files
without downloading history shards. It also checks for a 7z decoder. The
launcher uses 7zz, 7z or bsdtar. If none is available it downloads the Ubuntu
7zip package with apt-get and extracts it under `~/.local/share/enwiki-7zip`
without changing system packages. To use a preinstalled decoder directly,
`./run_scale.py auto` has the same import defaults.

The importer compares the ordered page and revision identifiers in the
two manifests for the same snapshot. It recognizes existing bzip2 results
by their original filenames, derived from the exact ordered source names
and checksums. Completed TSVs are assumed intact. Old runs saved no
independent checksum for converted files. Only finished ranges count.
It verifies new archives before streaming XML, retains converted TSVs
even after merging, and skips both old and new completed ranges on
restart. Conversions use whole Unicode word runs, the existing NLTK word
and stop lists and the relevant contraction exclusions. Set `ENWIKI_JOBS`
to change the default 48 converters. One file downloads at a time. A 429 pauses the shared transfer slot for at least 60 seconds,
honoring a longer Retry-After. Use one importer per host and resume from
the same directory to reuse completed ranges. Set `ENWIKI_USER_AGENT`
to a descriptive client identifier with operator contact information
as requested by [Wikimedia](https://dumps.wikimedia.org/).

The default import is the December 2026 public English Wikipedia revision
history. It checks compressed ranges against the dated SHA256SUMS, converts
main-namespace revisions to posting deltas, and externally sorts them.
Hidden text and deleted pages absent from public dumps are unavailable.
The default `~/two-server-uokvs/data-store` holds downloaded shards during
conversion, completed ranges, external sort files, the final TSV and the
1% sample. Set `TRACES` to override this directory. On restart, the runner
copies completed ranges from the checkout's original `traces/` directory,
leaving existing files intact. Stop any earlier importer before restarting.
Use `ENWIKI_TRACE` for an existing complete, dated importer TSV,
or `ENWIKI_DUMP_DIR` for a local export. When using a local 7z directory
with existing bzip2 results, keep the previous manifest at
`../bzip2/SHA256SUMS` relative to that directory. The default remote
import uses 7z. Set `ENWIKI_FORMAT=bzip2` to use the old remote format.
Run `./run_scale.py prepare` alone to prefetch or resume the import.
Run `baseline` or `continuous` separately to repeat only that experiment.
Output goes to `$OUT_ROOT/enwiki-scale-<timestamp>` under `results` by default.

1. **Three-way comparison.** Take the lowest SHA-256 ranks of
   `enwiki/<page ID>` among final live documents, rounding 1% down. Keep
   every event for those pages, including temporary removals. The original
   2PC walk, one-server BFS with FrodoPIR, and four-wave method see matched
   updates and queries. A clear preflight and encrypted pilots choose the
   original walk prefix, targeting 24 hours with a 20% reserve. The target
   is soft. If the two complete methods alone consume the budget, still
   run them and up to 100 matched walk batches. Use `--baseline-hours`
   or `--naive-batches` to adjust planning. Compare `baseline/matched.csv`
   for equal prefixes and `baseline/comparison.csv` for total work.
2. **Full history.** Run only the 14-round four-wave method. Its separate
   24-hour wall clock starts when launching the evaluator, including trace
   scans, setup, scheduled rebuilds, writes and reads. Use `--hours` to
   change it. The evaluator flushes `continuous/verified.csv` after each
   checked batch. A timeout counts only the consecutive complete prefix.
   No verified batch means no throughput result. Placement and read failures
   propagate. `continuous/summary.json` records the verified totals and
   per-epoch peaks. This is a measurement log, not a restart checkpoint.

Each run splits its own chronologically sorted events once, 80% for setup
and 20% for replay. Both use 8,157-byte payloads, threshold 10, 31 padded
slots per 1,000 log appends, 8 candidates for each two-server method, and
one checked ValMap lookup per batch. Appends, edits, real writes and
replacements are distinct counts. A partial final batch is excluded.
The runs measure ValMap operations locally, without DocMap PIR or network
delay. DocMap repacks preserve pending postings. Public ValMap rebuilds
occur every million appends on the sample and every ten million on the
full trace. See [the placement bound](WAVE_BOUND.md) for the assumptions
behind `bounds.json` and the separate observed peaks in each report.

## 30,000-article comparison

Run from `twoserver-impl` with the matching `../updatable-okvs` checkout.
Use the build dependencies below. The preparation step can run at low
priority during another benchmark, though it still uses CPU, disk and network.

```sh
ENWIKI_JOBS=1 nice -n 15 ./run_30k.py prepare
```

Wait for preparation and the previous benchmark to finish before starting
the timed run. The default uses 96 workers and a 24-hour wall-clock limit.

```sh
./run_30k.py auto
```

Use `./run_30k.py estimate` for calibration alone. Each invocation of
`auto` recalibrates. Use `--naive-batches 1000` to impose an additional
ceiling on the original walk. The runner accepts `--hours` and `--threads`.
If the trace is missing, preparation is included in the clock for `auto`
or `estimate`. Running `prepare` separately keeps it outside that budget.

The [input recipe](samples/README.md#extending-to-30000-articles) retains
the original 5,632 histories. After global chronological sorting, the first
80% of events become the base and the remaining 20% are replayed. The
parameters match the smaller comparison, including 100 appends per interval,
31 slots, 8,157-byte values, one checked read per batch, seed 1 and 14 rounds
per four-wave batch. A batch can contain multiple writes or padding.

The results directory is `results/enwiki-30000-*` or a new directory under
`OUT_ROOT`. Use these files to interpret the run.

* `history.json` records the trace digest, event counts and added page ranges.
* `workload.csv` records the exact batch counts and table sizes for each
  epoch. The `--plan-only` pass also runs the seeded plaintext reference for
  the naive walk. If it overflows, the report retains the failure reason and
  number of complete batches before it. A shortened run does not establish
  that the walk would succeed for the full trace.
* `pilot.csv` measures the first eight batches of **each** epoch, or all
  batches in shorter epochs. The evaluator sizes the tables from the full
  epoch before applying `--pilot-per-epoch`.
* `plan.json` records the measured rates and chosen lengths. The runner
  deducts elapsed time, reserves 20% of what remains and charges all setup
  costs. It budgets the complete one-server and four-wave runs first. It
  allocates the remaining time to a contiguous naive prefix across epochs,
  stopping before any observed walk overflow. If even one shared batch
  cannot fit alongside both full runs, it stops after calibration.
* `comparison.csv` contains each method's actual coverage. Compare times
  and bytes on the identical prefix in `matched.csv`. A successful run
  verifies batch counts, reads and the four-wave round count. If the wall
  clock expires the runner stops its own process group with exit code 124.
  Treat any results from that interrupted run as incomplete.

## Parallel evaluation

Use the matching sibling checkout and the build dependencies below.
With an empty cache, the runner downloads five verified Wikimedia history
ranges (823 MB total) and generates `samples/enwiki-parallel.tsv.gz`.
Run `./run_parallel.py prepare` separately to download and verify all
sample sizes before starting the timed run. This mode requires Python
3.10+ and the sibling data scripts and skips the Rust build.

The generator uses the current Python interpreter or `PYTHON` if set.
If NLTK or tqdm is missing it sets up `traces/.enwiki-venv` and installs
the sibling data requirements. If NLTK cannot find or trust the installed
resources, the generator downloads fresh copies into its private temporary
directory. It leaves the account's NLTK cache and permissions unchanged.
To use existing XML files, set `ENWIKI_DUMP_DIR` to their
directory. `ENWIKI_JOBS` sets the number of concurrent conversions
(two with downloads, five with local files). Once the trace exists the
runner verifies it with the standard library and skips data downloads.

```sh
./run_parallel.py auto --threads 96 --hours 24
./run_parallel.py estimate --threads 96
./run_parallel.py 4745 --threads 96
```

These are separate runs. A number skips calibration and runs all three methods in full. Both `auto` and
`estimate` first run four encrypted batches on the full 80% base for each
distinct bucket count. For each size, the estimate sums one setup cost per
epoch and the measured combined write and read seconds times the epoch's
number of batches. It includes trace preparation in setup. The runner
subtracts elapsed data preparation, build and calibration time, then keeps 20% of the remaining
budget in reserve. `auto` picks the largest sample for which four waves
can replay the entire suffix and both baselines can run at least 100 batches.
It fills the cheaper baseline first and allocates the remaining time to
the slower one. The budget is a forecast and does not interrupt a run.
Use `--full-only` to require every batch on all three methods, or set
`--min-baseline-batches N` to change the minimum. The estimates charge all
three setups at each epoch, even if one method stops before a rebuild.

The results directory under `results/` (or `OUT_ROOT`) contains pilot CSVs,
the forecast in `plan.json`, the replay log and two result files.
`comparison.csv` gives each method's actual coverage. Use `matched.csv`
for timing and byte comparisons over exactly the same batches. The
evaluator snapshots counters at the shared boundary without restarting
the methods that continue. Direct `evaluate` users can pass
`--naive-batches N --one-batches M --matched-out PATH` with a fresh output
path. A zero or omitted limit means unlimited. These limits span epochs
and are applied after the full workload determines the table sizes.

The [nested samples](samples/README.md#parallel-benchmark) use the same
small-trace log parameters as the 64-article example, with 100 appends per
interval, a threshold of one and 32 spare document rows per peak live row.
Each variant sees the same chronological split, payload size (8,157 bytes)
and verified single-stage read per batch. The two-server variants use eight
candidates. The one-server BFS baseline keeps four and FrodoPIR.

The evaluator reuses one Rayon pool across the two-server variants and
epochs. `--record-threads N` sets the pool size, also recorded in the CSV.
The direct class-group evaluator defaults to the available logical CPU count
capped at 96. The day runner defaults to 96. Use one worker for a serial
reference. The one-server backend retains its existing thread settings.
Workers hold independent BICYCL contexts and exchange only serialized data.
The evaluator draws all record randomness in input order and synchronizes
after each shuffle pass. Small passes also split independent class-group
powers within each ciphertext. No walk steps or waves are reordered.

Deletion keys are generated in the original order, including all dummy
operations. Each worker adds one party's shares into a disjoint range of
at most 2,048 buckets in one candidate field. The four-wave controller
accumulates all 31 contributions to a range before reading marks. The
original walk completes each deletion before its next placement. Both
evaluate the full DPF domain and preserve the mark capacity and wire format.
The serial path uses the original full-domain evaluation. The original
walk's merge now transfers the spare dummy source to a vacated stash slot
so that the shuffle routes each source at most once.

## Run

The sibling checkout must include the `MkseLog` capture and history reader.
Use a C++ toolchain, CMake, GMP with its C++ library and OpenSSL for the
optional [BICYCL bindings](https://docs.rs/bicycl-rs/0.2.5/bicycl_rs/).
The server script sets Homebrew search paths on macOS.

```sh
# One measured batch of 31 replacements at 57/128 initial occupancy
ONLY=evaluate ./run_server.sh

# Download and execute all three on the full chronological 80/20 split
./run_enwiki.sh

# Use an existing English history, with no cutoff on measured batches
ENWIKI_TRACE=/data/enwiki.tsv ./run_enwiki.sh

# Run just the full MKSE accounting experiment with the same cutoff
ONLY=enwiki-mkse ENWIKI_TRACE=/data/enwiki.tsv ./run_server.sh

# Faster check on a small fixture, with an explicitly exposed KEM scalar
RUSTC_BOOTSTRAP=1 cargo build --release --locked -p mkse2
target/release/mkse2 evaluate --trace fixture.tsv --build-frac 0.8 \
  --b 20 --theta 1 --batches 0 --bytes 125 --kem scalar --checks 0 --out checked.csv
```

The script's two evaluation modes default to `EVAL_KEM=class-group`.
For a direct build use `--features mkse2/class-group` and select
`--kem class-group` explicitly. Without this feature the direct command
defaults to `scalar`, which is only for debugging. The CSV identifies the
mode. The ordinary `compare` and `mkse` commands retain their original
record-cost models and the clear four-wave reference.

The default four-wave batch takes 14 online rounds. The original 10-round
circuit and an 18-round alternative remain selectable for experiments via
`--wave-rounds 10|14|18`. The 14-round schedule stores one extra 8-byte
additive tag share per bucket at each server. See [PLACEMENT.md](PLACEMENT.md)
for the round schedule. Reads still take one request.

The full English history is an unusually large server job. Preprocessing
depends on the number of address bits as well as the mark capacity.
Gates are processed as a stream. The evaluator holds one epoch of inputs,
the live corpus and the current variant's whole table. The two-server
kill DPFs scan the domain, and PIR scans the database on every checked
batch. Check the resource requirements on a smaller trace before running
the full corpus. No sampled cost is extrapolated by `evaluate`.

## Trace semantics

The chronological split uses `floor(0.8 * number_of_events)`. The reader
folds the prefix into live posting lists and document lengths, saves the
file position and resumes immediately after the cutoff. Later insertions,
edits, deletes and reinserts go through the existing MKSE log. Replaying
a revision can append several log records. Revisions that change no
keywords count toward the cutoff. The evaluator captures actual flushed
chunks, including superseded keys, in the owner's shuffled order. A
batch has 31 slots including dummy writes. Pending log entries remain
in the log until flushed or folded into a rebuild.

Each CSV row covers one variant in one ValMap epoch. The evaluator
initializes from committed chunks at the cutoff and reinitializes from
the new committed chunks before the first measured batch after a rebuild.
A base-only row can occur when the first rebuild precedes the first batch.
Epochs that contain no measured batch between rebuilds are skipped.
Setup includes placement, record encryption and PIR initialization.
Reading and parsing the trace, generating the log, private joint rebuilds,
DocMap retrieval and log search are outside this ValMap comparison. The
separate `mkse` command exercises the full log and DocMap workload.

The configurable runners are `ONLY=evaluate` and `ONLY=enwiki-evaluate`.
The full suite and `./run_enwiki.sh` fix the English comparison at all
variants, unlimited batches and 14 rounds, even when the pilot settings
`EVAL_VARIANT`, `EVAL_BATCHES` or `EVAL_WAVE_ROUNDS` are exported.

| Setting | Effect |
| --- | --- |
| `EVAL_WAVE_ROUNDS` | Four-wave controller with 10, 14 (default) or 18 rounds per batch. |
| `EVAL_RECORD_THREADS` | Worker count for class-group records, ciphertext checks and deletion scans. The CLI option is `--record-threads`. |
| `EVAL_BATCHES` | Defaults to one synthetic batch or zero for all scheduled trace batches. A positive trace limit samples the beginning of the suffix after the same full base. |
| `EVAL_B`, `EVAL_THETA` | Log appends per interval and flush threshold. The English evaluator defaults to 3,000 and 203 with 31 slots. The direct CLI defaults to 20 and 1 for small fixtures. |
| `EVAL_CHECKS` | Live chunks to retrieve together after each batch. Defaults to one, preferring a newly written chunk. Zero checks every live chunk. |
| `EVAL_MU`, `EVAL_LOAD` | Power-of-two bucket count and requested load. Synthetic runs default to 128 buckets and 0.45. Trace runs round the peak live count divided by the requested load up to a power of two, minimum 64. |
| `EVAL_PIR`, `EVAL_ONE_S` | One-server PIR backend (`frodo` or `spiral`) and candidate count. |
| `EVAL_VARIANT`, `EVAL_SEED`, `EVAL_T`, `EVAL_BYTES` | Default to all three, seed 1, eight marks and 8,157 payload bytes. Reducing mark capacity changes the algorithm's overflow risk. |

For a bounded fixture `--max-events N` truncates the trace **before** the
split and uses the in-memory workload's DocMap sizing. This can change
the frequency of rebuilds. Leave it unset for streamed English history.

## Interpreting the CSV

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

## Small run, 18 December 2026

One synthetic batch replaced 31 of 57 live versions at 128 buckets with
seed 1. The original ring merged once. Both two-server tables used the
class-group KEM, eight candidates and eight marks. Each variant verified
one updated chunk through PIR. Byte counts below sum the two directions
where relevant. The owner upload excludes hint distribution.

| Variant | Interserver layers | Owner upload | Online control + record transfers | Download for one chunk |
| --- | ---: | ---: | ---: | ---: |
| Original walk | 7,882 | 819,392 B | 15,205,286 B | 1,283,072 B |
| One-server BFS with FrodoPIR | 0 | 9,396,224 B | 0 B | 247,584 B |
| Four waves, default | 14 | 814,370 B | 16,046,720 B | 824,832 B |
| Four waves, previous controller | 10 | 814,370 B | 101,259,474 B | 824,832 B |

For this batch the 14-round controller used 363,920 AND gates and
39,099,158 bytes of dealer output, including 4,382,712 bytes of arithmetic
correlations. Its online total includes 6,080,000 control bytes and
9,966,720 record bytes. The previous 10-round circuit used 104,038,184
AND gates and 6,840,351,408 bytes of dealer output. Moving the mark
polynomial into arithmetic and using a smaller compaction network reduced
dealer output about 175-fold on this example. The four extra rounds
leave candidate count and query download unchanged.

The original walk used 76,247 field triples, 51,420 word AND triples,
21,475 daBits and 2,776 edaBits. The one-server hint required 37,516,864
bytes of client state and 5,931,261 bytes of packed deltas. This small run
does not establish a crossover at any particular RTT or database size.

A separate check used the 283-event English history fixture with the scalar
KEM, 1,885 appends per interval and threshold 1. All three initialized from
226 events and replayed 57. The two measured batches contained 31 and 29
real writes. Each table verified one live value per batch. At 2,048 and
1,024 buckets the 14-round controller consumed 43,930,394 and 42,722,588
dealer bytes respectively. With the full-run interval of 3,000 and threshold
203, that small fixture schedules only one all-padding batch. The lower
threshold exercises actual writes. These figures cover the fixture only.
