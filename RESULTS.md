# Results so far (small runs)

Machine: 2-core cloud VM (Intel Xeon at 2.3 GHz, 7 GB RAM). Simulations use
mu = 65,536 buckets, s = 4, alpha = 10, load 0.5, 4·mu operations, an epoch
(rebuild) every mu operations, and an even mix of inserts, version-in-key
updates, deletes and dummies, unless noted otherwise. Full-size runs:
`run_server.sh`.

## Revealed addresses are uniform

Per operation type, chi-square over 256 bins (seed 1):

| Type | Addresses | chi2/df | p-value |
| --- | --- | --- | --- |
| Insert | 653,340 | 0.94 | 0.75 |
| Update (version in key) | 655,200 | 0.92 | 0.80 |
| Delete | 656,980 | 0.94 | 0.74 |
| Dummy | 655,920 | 1.02 | 0.40 |

- **Independence.** Consecutive addresses (16×16 cells): chi2/df = 0.92, p = 0.81.
- **Fixed count.** Every operation revealed exactly alpha = 10 addresses.
- **No update linkage.** An update's addresses hit the old version's candidates no more often than chance. Across seeds 1–3, the update hit rate was 5.8e-5, 6.3e-5 and 5.0e-5, against 5.7e-5, 4.0e-5 and 6.4e-5 for a random-position control and s/mu = 6.1e-5 (z = 0.10, 1.82, −1.06).

## Kill marks are safe, and small sketches suffice

| | Sweep 0 | Sweep 10 per op |
| --- | --- | --- |
| Mean marks per field at a visit | 0.041 | 0.023 |
| P(field holds more than 2 marks) | 5.6e-5 | 1.3e-5 |
| P(field holds more than 4 marks) | 1.8e-7 | 4.6e-8 |
| Most marks seen in one field | 5 | 5 |
| Safety violations | 0 | 0 |

With 0.5 kills per operation (updates plus deletes), the mean is close to the
paper's κ/(α+r) estimate: 0.05 predicted vs 0.041 at r = 0, and 0.025 predicted
vs 0.023 at r = 10. A sketch of t = 8 marks per field is more than enough at
this scale.

## Kill marks beat tombstones, and productive padding helps once s ≥ 8

| s | Deletion | Productive padding | Stash mean (max) | Moves/op | Buckets held by dead items | Occupied load |
| --- | --- | --- | --- | --- | --- | --- |
| 4 | kill marks | on | 257 (663) | 0.66 | 4.4% | 0.54 |
| 4 | kill marks | off | 286 (701) | 0.68 | 4.3% | 0.55 |
| 4 | tombstones | on | 1,184 (5,959) | 1.34 | 21.7% | 0.71 |
| 4 | tombstones | off | 1,356 (6,594) | 1.29 | 21.6% | 0.72 |
| 8 | kill marks | on | 0.54 (4) | 0.69 | 4.4% | 0.54 |
| 8 | kill marks | off | 14.1 (29) | 0.69 | 4.4% | 0.54 |
| 8 | tombstones | on | 74 (1,722) | 2.57 | 21.8% | 0.72 |
| 8 | tombstones | off | 634 (4,364) | 1.64 | 21.7% | 0.72 |

- **Dead items under kill marks.** With kill marks, a dead item still sits in its bucket until the next visit (about 4.4% of buckets), but a walk treats it as free. Tombstones keep dead items in place and moving until the rebuild.
- **Productive padding at s = 4.** It barely helps, because most stashed items have no fresh state left.
- **Productive padding at s = 8.** It cuts the mean stash 26-fold.
- **Stash at s = 4.** Even with kill marks, the stash at s = 4 under this much churn (an epoch of mu operations) is large. The single-owner paper's stash analysis applies here unchanged; the full-size grid covers s = 6 and 8 and shorter epochs.

## Relay padding (paper Table 3), reproduced in Rust

| s | Natural: stash/op | Natural: moves/op | Displacement: stash/op | Displacement: moves/op |
| --- | --- | --- | --- | --- |
| 4 | 0.037 | 0.73 | 0.151 | 1.03 |
| 8 | 0.0022 | 0.99 | 0.111 | 2.52 |
| 16 | 0 | 1.00 | 0.043 | 4.60 |

## Microbenchmarks against the paper's estimates (one core)

| What | Measured | Paper estimate |
| --- | --- | --- |
| Fixed-base refresh, 256 elements (R2 pad; client decryption) | 2.9–3.0 ms per bucket | part of 5–25 ms (with the class-group KEM) |
| Hash-to-curve + variable-base refresh, 256 elements (S-A) | 12.9–14.1 ms per bucket | about 13 ms |
| DPF write, 8 KB outputs | 1.7–1.9 GB of share per second: 8.5–9.4 core-seconds per write at 16 GB | about 16 core-seconds |
| DPF read, 8 KB rows | expansion 0.06 s + scan 0.71 s (22 GB/s) per query at 16 GB | about 1 s |

- **Two-server DPF reads.** They are cheaper than estimated. The XOR scan dominates, and many queries can share one pass.
- **DPF writes.** They are about 1.7× cheaper than estimated, but still a full pass over the share per write.
