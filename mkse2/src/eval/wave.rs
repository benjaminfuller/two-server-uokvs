//! The first circuit opens addresses. Each of four waves performs a batched
//! mark check and one more circuit. Under the default schedule this costs
//! 2 + 4 * (1 + 2) online layers. The last circuit opens shuffled indices.
use super::{
    field::{self, F},
    gc::*,
    hybrid,
};
use crate::{
    reads::nbits,
    walk::{OpIn, PItem},
    waves::{self, K, PROBES, Q, S, WAVES},
};
use bench::{dpf, fp};
use rand::{Rng, rngs::StdRng, seq::SliceRandom};
use std::{collections::HashSet, time::Instant};

const W: usize = K + Q;
const N: usize = W + PROBES;
const RID: usize = 9; // ceil(log2(435))
const TAG: usize = 1 + S;
const ADDR: usize = TAG + F;

#[derive(Clone, Default)]
struct Shared {
    real: Share,
    age: Share,
    tag: Share,
    cand: [Share; S],
    route: Share,
    active: Share,
}
impl Shared {
    fn from(x: &PItem, rng: &mut StdRng) -> Self {
        Self {
            real: split(x.real as u64, rng),
            age: split(x.used, rng),
            tag: split(x.tag, rng),
            cand: std::array::from_fn(|j| split(x.cand[j], rng)),
            ..Default::default()
        }
    }
    fn input(&self, c: &mut Circuit, b: usize) -> Word {
        let mut v = c.input(self.real, 1);
        v.extend(c.input(self.age, S));
        v.extend(c.input(self.tag, F));
        for &x in &self.cand {
            v.extend(c.input(x, b));
        }
        v.extend(c.input(self.route, RID));
        v.extend(c.input(self.active, 1));
        v
    }
    fn store(c: &mut Circuit, v: &[Bit], b: usize) -> Self {
        Self {
            real: c.output(&v[..1]),
            age: c.output(&v[1..TAG]),
            tag: c.output(&v[TAG..ADDR]),
            cand: std::array::from_fn(|j| c.output(&v[ADDR + j * b..ADDR + (j + 1) * b])),
            route: c.output(route(v)),
            active: c.output(&v[v.len() - 1..]),
        }
    }
    fn check(&self, x: &PItem, b: usize) {
        let get = |s: Share, w: usize| (s[0] ^ s[1]) & ((1 << w) - 1);
        assert_eq!(get(self.real, 1) == 1, x.real);
        if x.real {
            assert_eq!(get(self.tag, F), x.tag);
            assert_eq!(get(self.age, S), x.used);
            for j in 0..S {
                assert_eq!(get(self.cand[j], b), x.cand[j]);
            }
        }
    }
}
fn route(x: &[Bit]) -> &[Bit] {
    &x[x.len() - 1 - RID..x.len() - 1]
}
fn exchange(c: &mut Circuit, take: Bit, x: &mut [Bit], y: &mut [Bit]) {
    for (a, b) in x.iter_mut().zip(y) {
        let d = c.and(take, *a ^ *b);
        *a = *a ^ d;
        *b = *b ^ d;
    }
}

// First unused candidate in unary age order. Inactive lanes open fresh padding.
fn advance(c: &mut Circuit, x: &mut [Bit], b: usize, pad: Share) -> usize {
    let mut addr = c.input(pad, b);
    let active = c.and(x[0], c.not(x[S]));
    *x.last_mut().unwrap() = active;
    for j in (0..S).rev() {
        let take = c.and(x[j], c.not(x[j + 1]));
        let take = c.and(active, take);
        x[j + 1] = x[j + 1] ^ take;
        addr = c.select(take, &x[ADDR + j * b..ADDR + (j + 1) * b], &addr);
    }
    c.reveal(&addr)
}

// Stable compaction. The r-th live item starts d slots after its target,
// where d is the number of preceding dummies. Move by low bits of d first.
// After stage s its position is r + d rounded DOWN to a multiple of 2^(s+1)
// (round d only). These positions are strictly increasing among live items.
fn compact(c: &mut Circuit, rows: &mut [Word]) {
    let mut skipped = [Bit::default(); 7];
    let len = rows[0].len();
    for x in rows.iter_mut() {
        x.extend(skipped);
        let mut carry = c.not(x[0]);
        for b in &mut skipped {
            (*b, carry) = (*b ^ carry, c.and(*b, carry));
        }
    }
    for j in 0..7 {
        let stride = 1 << j;
        for i in stride..rows.len() {
            let (left, right) = rows.split_at_mut(i);
            let take = c.and(right[0][0], right[0][len + j]);
            exchange(c, take, &mut left[i - stride], &mut right[0]);
        }
    }
    for x in rows {
        x.truncate(len);
    }
}

/// Fixed before setup, including across all rebuilds. Only the default
/// schedule needs a persistent additive sharing of each bucket's tag.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Schedule {
    Garbled,
    #[default]
    Hybrid,
    Convert,
}

impl Schedule {
    fn field_rounds(self) -> u64 {
        match self {
            Self::Garbled => 0,
            Self::Hybrid => 1,
            Self::Convert => 2,
        }
    }

    pub(super) fn rounds(self) -> u64 {
        2 + WAVES as u64 * (self.field_rounds() + 2)
    }
}

pub struct Controller {
    schedule: Schedule,
    buckets: Vec<Shared>,
    field_tags: Vec<hybrid::Additive>,
    buffer: Vec<Shared>,
    marks: [Vec<u64>; 2],
    t: usize,
    prg: dpf::Prg,
}
pub struct Plan {
    pub perms: [Vec<usize>; 2],
    pub sources: Vec<Option<usize>>,
    pub dest: Vec<usize>,
    pub tau: Vec<usize>,
    pub stats: Stats,
    pub owner_bytes: u64,
    pub dpf_s: f64,
}
impl Controller {
    pub(super) fn new(
        table: &waves::Table,
        t: usize,
        schedule: Schedule,
        rng: &mut StdRng,
    ) -> Self {
        let mu = table.buckets.len();
        assert!(mu.is_power_of_two() && mu >= 2 && (1..=8).contains(&t));
        // Setup is insert-only, with no outstanding kill marks.
        let buckets = table.buckets.iter().map(|x| Shared::from(x, rng)).collect();
        let mut buffer: Vec<_> = table.pending.iter().map(|x| Shared::from(x, rng)).collect();
        // Padding must also look like random shares to either server.
        buffer.resize_with(Q, || Shared::from(&PItem::dummy(S, 0), rng));
        Self {
            schedule,
            buckets,
            field_tags: if schedule == Schedule::Hybrid {
                table
                    .buckets
                    .iter()
                    .map(|x| hybrid::initial(x.tag, rng))
                    .collect()
            } else {
                vec![]
            },
            buffer,
            t,
            prg: dpf::Prg::new(),
            marks: std::array::from_fn(|_| vec![0; mu * S * t]),
        }
    }
    fn kill(&mut self, ops: &[OpIn], rng: &mut StdRng) {
        let (mu, t) = (self.buckets.len(), self.t);
        let mut keys = Vec::with_capacity(ops.len() * S);
        for op in ops {
            let beta: Vec<_> = (1..=t)
                .map(|k| {
                    op.kill
                        .as_ref()
                        .map_or(0, |(_, tag)| fp::pow(*tag, k as u64))
                })
                .collect();
            for j in 0..S {
                let a = op
                    .kill
                    .as_ref()
                    .map_or_else(|| rng.gen_range(0..mu as u64), |(pos, _)| pos[j]);
                keys.push(dpf::keygen_fp(&self.prg, a, &beta, nbits(mu), rng));
            }
        }
        crate::marks::apply(&self.prg, &keys, &mut self.marks, mu, t);
    }

    fn clear_marks(&mut self, c: &mut Circuit, p: usize, x: &mut Word) {
        let mut ps = vec![vec![Bit::default(); F]; self.t];
        for j in 0..S {
            let cur = if j == S - 1 {
                x[S]
            } else {
                x[1 + j] ^ x[2 + j]
            };
            for (k, power) in ps.iter_mut().enumerate() {
                let i = (j * self.buckets.len() + p) * self.t + k;
                let [a, b] = self.marks.each_mut().map(|m| std::mem::take(&mut m[i]));
                let left = c.input([a, 0], F);
                let right = c.input([0, b], F);
                let val = field::add(c, &left, &right);
                *power = c.select(cur, &val, power);
            }
        }
        let kill = field::marked(c, &ps, &x[TAG..ADDR]);
        x[0] = c.and(x[0], c.not(kill));
    }

    pub fn batch(
        &mut self,
        ops: &[OpIn],
        reference: &mut waves::Table,
        rng: &mut StdRng,
    ) -> Result<Plan, &'static str> {
        assert_eq!(ops.len(), K);
        let mu = self.buckets.len();
        let b = nbits(mu) as usize;
        let mut stats = Stats::default();
        let time = Instant::now();
        self.kill(ops, rng);
        let dpf_s = time.elapsed().as_secs_f64();
        let owner_bytes =
            (2 * K * (S * (17 + 18 * b + 8 * self.t) + (1 + 2 * F + S * b).div_ceil(8))) as u64;
        let mut lanes: Vec<_> = ops
            .iter()
            .map(|op| {
                Shared::from(
                    &op.insert
                        .as_ref()
                        .map_or_else(|| PItem::dummy(S, 0), |(a, t)| PItem::new(a.clone(), *t, 0)),
                    rng,
                )
            })
            .collect();
        let mut order: Vec<_> = (0..Q).collect();
        let mut reference_rng = rng.clone();
        order.shuffle(rng);
        lanes.extend(order.iter().map(|&i| self.buffer[i].clone()));
        let pads: Vec<Vec<_>> = (0..WAVES)
            .map(|_| (0..W).map(|_| rng.gen_range(0..mu)).collect())
            .collect();
        let secret_pads: Vec<Vec<_>> = pads
            .iter()
            .map(|row| row.iter().map(|&p| split(p as u64, rng)).collect())
            .collect();
        let kill_tags: Vec<_> = ops
            .iter()
            .map(|op| split(op.kill.as_ref().map_or(0, |(_, h)| *h), rng))
            .collect();

        // One permutation per server. The dealer also provides only XOR shares
        // of the composition, so a record carries a masked 9-bit source ID.
        let perms: [Vec<_>; 2] = std::array::from_fn(|_| {
            let mut v: Vec<_> = (0..N).collect();
            v.shuffle(rng);
            v
        });
        let labels: Vec<_> = perms[0]
            .iter()
            .map(|&i| split(perms[1][i] as u64, rng))
            .collect();
        stats.dealer += ((N * 2 * RID + PROBES * b).div_ceil(8) * 2) as u64;
        let mut c = Circuit::new(rng, &mut stats);
        let kills: Vec<_> = kill_tags.iter().map(|&x| c.input(x, F)).collect();
        let mut addresses = vec![0; W];
        for (i, x) in lanes.iter_mut().enumerate() {
            x.route = labels[if i < K { i } else { K + order[i - K] }];
            let mut v = x.input(&mut c, b);
            if i >= K {
                for h in &kills {
                    let hit = c.equal(h, &v[TAG..ADDR]);
                    v[0] = c.and(v[0], c.not(hit));
                }
            }
            addresses[i] = advance(&mut c, &mut v, b, secret_pads[0][i]);
            *x = Shared::store(&mut c, &v, b);
        }
        c.finish();

        let mut sources = Vec::with_capacity(PROBES);
        let mut dest = Vec::new();
        let mut tau = Vec::new();
        let mut touched = HashSet::new();
        for w in 0..WAVES {
            let last = w + 1 == WAVES;
            let mut sorted: Vec<_> = (0..W).collect();
            sorted.sort_unstable_by_key(|&i| (addresses[i], i));
            let mut zeros = vec![];
            let mut pads = vec![];
            if self.schedule != Schedule::Garbled {
                // All marks are consumed before the wave touches residents.
                // A duplicate gets a zero row. Its provisional result is
                // discarded by the in-circuit mux in favor of the prior winner.
                let before = stats.dealer;
                for &i in &sorted {
                    let p = addresses[i];
                    let mut row = hybrid::Row::default();
                    for (j, powers) in row.iter_mut().enumerate() {
                        for (k, power) in powers[..self.t].iter_mut().enumerate() {
                            let ix = (j * mu + p) * self.t + k;
                            *power = self.marks.each_mut().map(|m| std::mem::take(&mut m[ix]));
                        }
                    }
                    let age = self.buckets[p].age;
                    let z = if self.schedule == Schedule::Hybrid {
                        pads.push(hybrid::pad(rng, &mut stats));
                        hybrid::with_field_tag(
                            &row,
                            self.field_tags[p],
                            age,
                            self.t,
                            rng,
                            &mut stats,
                        )
                    } else {
                        hybrid::from_xor_tag(
                            &row,
                            self.buckets[p].tag,
                            age,
                            self.t,
                            rng,
                            &mut stats,
                        )
                    };
                    zeros.push(z);
                }
                stats.field_dealer += stats.dealer - before;
                // All 87 independent probes exchange their masks in parallel.
                stats.rounds += self.schedule.field_rounds();
            }
            let mut c = Circuit::new(rng, &mut stats);
            if last {
                // Earlier destinations untouched by the last wave also need
                // a translation. Pad to the public maximum before decoding.
                let mut earlier: Vec<_> = touched
                    .iter()
                    .copied()
                    .filter(|p| !addresses.contains(p))
                    .collect();
                earlier.sort_unstable();
                for j in 0..w * W {
                    let v = earlier
                        .get(j)
                        .map_or([0, 0], |&p: &usize| self.buckets[p].route);
                    let r = c.input(v, RID);
                    let a = c.reveal(&r);
                    if let Some(&p) = earlier.get(j) {
                        dest.push(p);
                        tau.push(a);
                    }
                }
            }
            let mut prev = vec![Bit::default(); ADDR + S * b + RID + 1];
            let mut next = vec![0; W];
            let mut losers = vec![vec![]; W];
            for (j, &i) in sorted.iter().enumerate() {
                let p = addresses[i];
                let first = touched.insert(p);
                if first {
                    self.buckets[p].route = labels[W + sources.len()];
                }
                sources.push(first.then_some(p));
                let mut x = lanes[i].input(&mut c, b);
                let mut fresh = self.buckets[p].input(&mut c, b);
                if self.schedule != Schedule::Garbled {
                    let hit = hybrid::hit(&mut c, zeros[j]);
                    fresh[0] = c.and(fresh[0], c.not(hit));
                }
                let repeat = j > 0 && addresses[sorted[j - 1]] == p;
                let repeat = c.input([repeat as u64, 0], 1)[0];
                let mut y = c.select(repeat, &prev, &fresh);
                if self.schedule == Schedule::Garbled {
                    self.clear_marks(&mut c, p, &mut y);
                }
                let ge = c.ge(&x[1..TAG], &y[1..TAG]);
                let better = c.or(c.not(y[0]), ge);
                let wins = c.and(*x.last().unwrap(), better);
                exchange(&mut c, wins, &mut x, &mut y);
                let end = j + 1 == W || addresses[sorted[j + 1]] != p;
                let resident = Shared::store(&mut c, &y, b);
                if self.schedule == Schedule::Hybrid {
                    let newtag = hybrid::tag_out(&mut c, &y[TAG..ADDR], pads[j]);
                    if end {
                        self.field_tags[p] = newtag;
                    }
                }
                if end {
                    self.buckets[p] = resident;
                }
                if last {
                    // Only the final resident of an address gets decoded.
                    let publish = c.input([end as u64, 0], 1)[0];
                    let r = c.select(publish, route(&y), &[Bit::default(); RID]);
                    let a = c.reveal(&r);
                    if end {
                        dest.push(p);
                        tau.push(a);
                    }
                    losers[i] = x;
                } else {
                    next[i] = advance(&mut c, &mut x, b, secret_pads[w + 1][i]);
                    lanes[i] = Shared::store(&mut c, &x, b);
                }
                prev = y;
            }
            addresses = next;
            if last {
                // Stable oblivious compaction of 87 lanes into 56 slots.
                if self.schedule != Schedule::Garbled {
                    compact(&mut c, &mut losers);
                } else {
                    for i in 0..W {
                        for j in (i + 1..W).rev() {
                            let (l, r) = losers.split_at_mut(j);
                            let take = c.and(c.not(l[j - 1][0]), r[0][0]);
                            exchange(&mut c, take, &mut l[j - 1], &mut r[0]);
                        }
                    }
                }
                let overflow = c.reveal(&losers[Q][..1]) != 0;
                for (slot, x) in self.buffer.iter_mut().zip(losers) {
                    *slot = Shared::store(&mut c, &x, b);
                    tau.push(c.reveal(route(&x)));
                }
                if overflow {
                    return Err("buffer-overflow");
                }
            }
            c.finish();
        }
        assert_eq!(stats.rounds, self.schedule.rounds());
        assert_eq!(tau.iter().collect::<HashSet<_>>().len(), tau.len());
        assert_eq!(dest.len(), touched.len());
        // The checker alone reconstructs shares. It replays identical padding
        // coins and the public pending shuffle using the independent model.
        reference.batch_with_pads(ops, &mut reference_rng, Some(&pads), self.t)?;
        for &p in &dest {
            self.buckets[p].check(&reference.buckets[p], b);
            if self.schedule == Schedule::Hybrid && reference.buckets[p].real {
                let [a, b] = self.field_tags[p];
                assert_eq!(fp::add(a, b), reference.buckets[p].tag);
            }
        }
        for (i, x) in self.buffer.iter().enumerate() {
            x.check(reference.pending.get(i).unwrap_or(&PItem::dummy(S, 0)), b);
        }
        Ok(Plan {
            perms,
            sources,
            dest,
            tau,
            stats,
            owner_bytes,
            dpf_s,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    #[test]
    fn compaction_patterns() {
        let mut rng = StdRng::seed_from_u64(123);
        let mut st = Stats::default();
        for n in 0..=W {
            let mut live: Vec<usize> = (0..W).map(|i| usize::from(i < n)).collect();
            live.shuffle(&mut rng);
            let mut c = Circuit::new(&mut rng, &mut st);
            let mut rows: Vec<_> = live
                .iter()
                .enumerate()
                .map(|(i, &b)| c.input([((i << 1) + b) as u64, 0], 8))
                .collect();
            compact(&mut c, &mut rows);
            let vals: Vec<_> = rows.iter().map(|x| c.reveal(x)).collect();
            let expect: Vec<_> = (0..W).filter(|&i| live[i] != 0).collect();
            assert_eq!(vals[..n].iter().map(|x| x >> 1).collect::<Vec<_>>(), expect);
            for i in 0..W {
                assert_eq!(vals[i] & 1, usize::from(i < n));
            }
            assert_eq!(vals.iter().map(|x| x >> 1).collect::<HashSet<_>>().len(), W);
            c.finish();
        }
    }
    #[test]
    fn collisions_replacements_and_padding() {
        for schedule in [Schedule::Hybrid, Schedule::Convert, Schedule::Garbled] {
            replay_collisions(schedule);
        }
    }

    fn replay_collisions(schedule: Schedule) {
        let mut rng = StdRng::seed_from_u64(9);
        let mut table = waves::Table::new(32);
        let mut ctrl = Controller::new(&table, 2, schedule, &mut rng);
        let candidate = |id: u64| {
            (
                (0..S)
                    .map(|j| (id / 2 + j as u64 * 5) % 32)
                    .collect::<Vec<_>>(),
                id,
            )
        };
        let mut counts = vec![];
        for i in 0..3 {
            let ops: Vec<_> = (1..=K as u64)
                .map(|j| OpIn {
                    no_kill_slot: false,
                    insert: (j < 23).then(|| candidate(24 * i + j)),
                    kill: (i > 0 && j < 23).then(|| candidate(24 * (i - 1) + j)),
                })
                .collect();
            let plan = ctrl.batch(&ops, &mut table, &mut rng).unwrap();
            assert_eq!(plan.stats.rounds, schedule.rounds());
            assert_eq!(plan.sources.len(), PROBES);
            counts.push((plan.stats.inputs, plan.stats.ands));
            for x in ops {
                if let Some((pos, h)) = x.insert {
                    assert!(table.contains(&pos, h));
                }
            }
        }
        assert_eq!(counts[0], counts[1]);
        assert_eq!(counts[1], counts[2]);
    }
}
