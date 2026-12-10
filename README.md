# twoserver-impl

Simulations and microbenchmarks that check the claims and cost estimates of the
two-server, multi-owner UOKVS paper (`../twoserver/main.tex`). This is
validation code, not a prototype of the protocols: the simulator runs the
placement process in the clear, which is exactly what a placement server, or
the two servers jointly in 2PC, would compute.

## Build and run

```
cargo build --release
./run_server.sh                # full sizes (mu = 2^20); about 10 GB of RAM
BIG=1 ./run_server.sh          # benchmarks at a 16 GB database; about 40 GB of RAM
ONLY=sim ./run_server.sh       # simulations only (ONLY=bench: benchmarks only)
ONLY=ring ./run_server.sh      # only the landing-ring grid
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
| `sim stash` | Kill marks against tombstones-until-rebuild, and productive padding on or off: stash size, moves, and the share of buckets held by dead items. With `ring=B`, the landing ring: the visible stash is rewritten every B operations, each operation writes `ring_r` ring slots, and removals are deferred. Reports leftovers per operation, the live stash at each rewrite (the stash capacity needed), refreshes per operation, and a check that no deleted item is placed back (`resurrections` must be 0). |
| `sim relay` | Table 3: single-server relay with displacement padding against the natural walk. |
| `bench ddh` | Re-encryption per 8 KB bucket (256 Ristretto elements): fixed-base refresh (the R2 pad, also client decryption) and the hash-to-curve plus variable-base refresh of the item-key-share variant (S-A). |
| `bench dpf-write` | Server cost of one DPF write in the linear-OKVS alternative: full-domain expansion with 8 KB outputs. |
| `bench dpf-read` | Server cost of one two-server DPF read: control-bit expansion plus XOR scan. Answers are verified. |
| `bench check` | DPF correctness. |

Every command takes `key=value` arguments; run a binary with no arguments for
the list. Common simulator keys: `mu s alpha load ops epoch seed productive
killmarks sweep mix=insert,update,delete,dummy ring ring_r`.

## Not measured here

The class-group KEM (no maintained Rust crate), the 2PC walk itself (an
MPC-friendly PRF in garbled circuits), and the two-pass shuffle. Their costs in
the paper remain estimates.

## Layout

- `sim/src/table.rs`: cuckoo table with random-walk eviction, invalidation, padding, productive padding, kill marks or tombstones, and epoch rebuilds.
- `sim/src/relay.rs`: the single-server relay experiment.
- `bench/src/dpf.rs`: a Boyle-Gilboa-Ishai DPF with a fixed-key AES PRG and long outputs.
- `RESULTS.md`: results of the small runs so far.
