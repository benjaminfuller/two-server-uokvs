# Four-wave buffer sizing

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

[wave_bound.py](wave_bound.py) evaluates these bounds. Write ρ = 0.45.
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
See the [placement experiment](PLACEMENT.md) for reproduction.
