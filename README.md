# twoserver-impl

Simulations, microbenchmarks, and an implementation of the full two-server
design's write path, for the two-server, multi-owner UOKVS paper
(`../twoserver/main.tex`). `sim` runs the placement process in the clear;
`mkse2` runs it as a two-party computation and benchmarks the whole MKSE
system on Enron.

## Build and run

```
cargo build --release
./run_server.sh                # full sizes (mu = 2^20); about 10 GB of RAM
BIG=1 ./run_server.sh          # benchmarks at a 16 GB database; about 40 GB of RAM
ONLY=sim ./run_server.sh       # simulations only (ONLY=bench: benchmarks only)
ONLY=ring ./run_server.sh      # only the landing-ring grid
ONLY=mkse ./run_server.sh      # the 2PC walk checks and the MKSE benchmark on Enron
MU=65536 ./run_server.sh       # smaller simulations
```

Results go to `results/<host>-<date>/`, one text file per experiment, plus
`machine.txt` and `stash_summary.txt`. The stash grid runs one process per core.
All benchmark timings are single-threaded.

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

The class-group KEM of the record refresh (a placeholder carries the KEM
scalar in the clear so that tests can decrypt), the dealer (an OT- or
PCG-based offline phase; its output is counted), joint rebuilds, and network
time (rounds and bytes are reported).

## Layout

- `sim/src/table.rs`: cuckoo table with random-walk eviction, invalidation, padding, productive padding, kill marks or tombstones, and epoch rebuilds.
- `sim/src/relay.rs`: the single-server relay experiment.
- `bench/src/dpf.rs`: a Boyle-Gilboa-Ishai DPF with a fixed-key AES PRG: XOR outputs (reads, writes), additive F_p outputs (kill marks), and multi-key read passes.
- `bench/src/fp.rs`: arithmetic modulo 2^61 - 1.
- `mkse2/src/`: `mpc.rs`, `walk.rs`, `apply.rs`, `reads.rs`, `mkse.rs` (above).
- `RESULTS.md`: results of the small runs so far.
