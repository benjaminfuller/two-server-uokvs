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
