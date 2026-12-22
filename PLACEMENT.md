# Placement comparisons

## Placement-only baselines

The **naïve** baseline is the original sequential two-server random walk
in [walk.rs](mkse2/src/walk.rs) and [apply.rs](mkse2/src/apply.rs).
The **one-server** baseline uses the sibling library's actual UOKVS with
owner-side BFS. This section describes the fast `compare` command.
[The executed comparison](EVALUATION.md) runs all three with PIR and includes
the garbled four-wave controller.

```sh
RUSTC_BOOTSTRAP=1 cargo run --release --locked -p mkse2 -- compare mu=1024 load=0.45 batches=32 seed=1 L=256
```

This synthetic run started with 460 live items and replaced 992 versions.
Every replacement used a kill slot. The original two-server code counted
the following online message layers with both parties in one process.

| Component | Times run | Rounds per invocation | Mean rounds per replacement |
| --- | ---: | ---: | ---: |
| Walk including kill processing | 992 | 227 | 227 |
| Apply the walk to records | 992 | 4 | 4 |
| Ring merge including its shuffle | 31 | 721 | 22.53 |
| Total | | | **253.53** |

The serial cost averaged 7,859.47 rounds per 31 replacements. This counts
actual merges, including the ring offset left by setup. Short runs can have
different averages. The paper reports 253 rounds on a different workload,
the Wikipedia replay. The driver follows `walk-bench` for lazy record
initialization and compares final shared placement and marks with the
original plaintext reference. Use `walk-check` for ciphertext checks.

The one-server path had 21 padded bucket probes per replacement, zero
server-to-server messages and a peak stash of zero. The comparison checks
owner placement and final lookups. It excludes client PIR, encryption and
owner upload time. The two-server simulation retains the existing KEM
placeholder. Round counts exclude setup, preprocessing and owner submission.

## Four-wave placement reference

[The model](mkse2/src/waves.rs) uses 31 new slots and 56 buffer
slots. Each wave opens 87 addresses. Each movable item consumes one unused
candidate in a fixed order independent of its values. Other slots touch
uniform padding addresses. All 87 decisions to attempt a candidate precede
any resolution. An incoming item wins if it has consumed at least as many
candidates as the resident. Later real contenders win ties. The loser waits
in that lane until the next wave. An exhausted loser stays in the buffer
until deletion or rebuild. Only the final wave must fit the 56-slot cap.

The model checks deleted versions in the buffer before the first wave and
uses exact per-field tag lists for bucket kills. A ninth mark in a field
halts the model. The first visit clears the marks, including a padding visit.
A repeat uses the updated occupant. A private implementation needs to hide
activity, age, winner, source, and buffer occupancy.

Reads stay single-stage. Query eight candidates per chunk in one DPF pass
and download the 56 records once per search. With 8 KiB records, that costs
448 KiB plus 128 KiB per chunk across the two servers. A one-chunk lookup
downloads 576 KiB before the log, documents and unimplemented KEM overhead.
Four waves consume 348 padded probes per batch, including dummy probes.

The small run above peaked at four pending items. With
`variant=waves mu=1048576 load=0.75 batches=33825 seed=1`, the peak was
29 and all 786,432 live versions were found. These are single-seed checks.
They give no bound on failure probability.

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

## Executed online depth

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

[The arithmetic check](mkse2/src/eval/hybrid.rs) uses an extra additive
share of each resident tag, costing eight bytes per bucket per server.
The servers open masked power sums, tag and selector together for all
87 lanes. Preprocessed coefficients let them evaluate the selected
mark polynomial locally as two additive shares. The circuit tests equality
to zero, resolves collisions and refreshes the resident tag shares.
Repeated addresses consume their marks once. Later lanes at the same
address use the preceding resolution. The final circuit compacts the
pending items with a fixed network.

`--wave-rounds 10` keeps the original fully garbled mark check and
compaction circuit. `--wave-rounds 18` converts the XOR-shared tag and
selects the power sums in an additional round per wave, avoiding the
persistent arithmetic copy. All three use eight candidates, four waves
and the same single-stage search.

The implementation uses a dealer and two evaluators. For background on
preprocessed garbling see [Boyle et al., Appendix C.1](https://www.microsoft.com/en-us/research/wp-content/uploads/2021/01/FSS.pdf#page=37).
For each bit the dealer shares a fresh mask and independently shares each
of the two wire labels in masked order. First the servers exchange masked
input shares. They then exchange only the share of the selected label.
Both evaluate the same half-gates circuit. Public results have an output
translation bit. For secret outputs the dealer splits that translation
bit and one evaluator XORs in the active label's low bit. Each circuit
receives fresh masks and labels. Duplicate indicators are circuit inputs.

The dealer samples one private permutation per server and shares the
composed image of each of 435 source indices. The controller carries the
nine-bit image with each item. Only the final shuffled index is decoded
for each destination. The source list uses one copy of each distinct
bucket with dummy records for repeats. In the default schedule both parties
have the complete public address list after round 11. They can run the
two record transfers during rounds 12 and 13. The existing walk still runs its original
four-layer routing control. The round counts assume trusted
preprocessing. Privacy requires separate analysis.

### A bandwidth-heavy seven-layer option

One could move all input-choice messages for the table to layer 1. Use two
independent garblings of the whole controller, evaluated incrementally in
opposite directions. Preserve intermediate wire labels within each garbling.
For each bit of each evaluator's table share, including the current batch's
DPF updates, preprocess an independent random OT. In layer 1 the evaluator
sends its share bit XOR the random OT choice. The sender can later use that
correction to transfer a label for any designated input wire in one message.
Each row's correlations are used only on its first touch. Repeats use the
prior in-circuit state. The sender supplies labels for its own shares directly.

Layer 2 delivers the batch inputs and yields wave 1. Layers 3 through 5 deliver
the first three sets of selected row inputs and yield waves 2 through 4. Layer 6
delivers the last row inputs and completes control. Record transfers take
layers 6 and 7. At a million buckets (2^20), the choice corrections for marks
alone are 2 × 2^20 × 8 × 8 × 61 bits, or **976 MiB per batch**. This seven-layer schedule remains
a proposal. Neither schedule is a lower bound.
