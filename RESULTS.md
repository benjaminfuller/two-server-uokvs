# Results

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
