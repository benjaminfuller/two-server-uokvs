//! Clear placement reference only. The addresses are opened a wave at a
//! time. In a private implementation everything else stays inside 2PC.
use crate::walk::{OpIn, PItem};
use rand::{Rng, seq::SliceRandom};
use std::collections::HashMap;

pub const K: usize = 31;
pub const S: usize = 8;
pub const Q: usize = 56;
pub const WAVES: usize = 4;
const WIDTH: usize = K + Q;
pub const PROBES: usize = WIDTH * WAVES;

pub struct Table {
    pub(crate) buckets: Vec<PItem>,
    pub(crate) pending: Vec<PItem>,
    // Exact mark lists, with the same per-field limit as the 2PC walk.
    marks: HashMap<usize, [Vec<u64>; S]>,
    pub peak: usize,
    /// Largest attempted mark count for any one candidate field.
    pub mark_peak: usize,
    /// Live lanes with no candidates left in the batch that failed.
    pub exhausted_on_overflow: usize,
}

impl Table {
    pub fn new(mu: usize) -> Self {
        Self {
            buckets: vec![PItem::dummy(S, 0); mu],
            pending: vec![],
            marks: HashMap::new(),
            peak: 0,
            mark_peak: 0,
            exhausted_on_overflow: 0,
        }
    }

    // First compute the entire vector from the previous wave's outputs.
    // Candidate indices follow a fixed order independent of their values.
    fn wave(&mut self, lanes: &mut [PItem], rng: &mut impl Rng, pads: Option<&[usize]>) -> usize {
        let probes: Vec<_> = lanes
            .iter_mut()
            .enumerate()
            .map(|(i, x)| {
                let j = x.used.count_ones() as usize;
                if x.real && j < S {
                    x.cur = 1 << j;
                    x.used |= x.cur;
                    (x.cand[j] as usize, true)
                } else {
                    (
                        pads.map_or_else(|| rng.gen_range(0..self.buckets.len()), |v| v[i]),
                        false,
                    )
                }
            })
            .collect();
        // Serialize *resolution* in public lane order. The loser cannot
        // attempt another address until the next wave. Repeated positions
        // see the current winner, even after a padding touch.
        for (x, &(p, active)) in lanes.iter_mut().zip(&probes) {
            let resident = &mut self.buckets[p];
            if let Some(fields) = self.marks.remove(&p)
                && resident.real
                && fields[resident.cur.trailing_zeros() as usize].contains(&resident.tag)
            {
                resident.real = false;
            }
            if active && (!resident.real || x.used.count_ones() >= resident.used.count_ones()) {
                std::mem::swap(x, resident);
            }
        }
        probes.len()
    }

    // Inputs have already been coalesced. Delete old versions before any
    // new version is eligible to move. Pad the last setup batch as well.
    pub fn batch(&mut self, ops: &[OpIn], rng: &mut impl Rng) -> Result<(), &'static str> {
        self.batch_with_pads(ops, rng, None, 8)
    }

    pub(crate) fn batch_with_pads(
        &mut self,
        ops: &[OpIn],
        rng: &mut impl Rng,
        pads: Option<&[Vec<usize>]>,
        t: usize,
    ) -> Result<(), &'static str> {
        assert!(ops.len() <= K);
        for (cand, tag) in ops.iter().filter_map(|op| op.kill.as_ref()) {
            for x in &mut self.pending {
                if x.tag == *tag {
                    x.real = false;
                }
            }
            for (j, &p) in cand.iter().enumerate() {
                let field = &mut self.marks.entry(p as usize).or_default()[j];
                self.mark_peak = self.mark_peak.max(field.len() + 1);
                if field.len() == t {
                    return Err("mark-overflow");
                }
                field.push(*tag);
            }
        }
        let mut lanes: Vec<_> = ops
            .iter()
            .map(|op| match &op.insert {
                Some((cand, tag)) => PItem::new(cand.clone(), *tag, 0),
                None => PItem::dummy(S, 0),
            })
            .collect();
        lanes.resize_with(K, || PItem::dummy(S, 0));
        lanes.append(&mut self.pending);
        lanes.resize_with(WIDTH, || PItem::dummy(S, 0));
        lanes[K..].shuffle(rng);
        let mut probes = 0;
        for w in 0..WAVES {
            probes += self.wave(&mut lanes, rng, pads.map(|v| v[w].as_slice()));
        }
        assert_eq!(probes, PROBES);
        lanes.retain(|x| x.real);
        self.peak = self.peak.max(lanes.len());
        if lanes.len() > Q {
            self.exhausted_on_overflow = lanes.iter().filter(|x| x.used.count_ones() as usize == S).count();
            return Err("buffer-overflow");
        }
        self.pending = lanes;
        Ok(())
    }

    pub fn contains(&self, cand: &[u64], tag: u64) -> bool {
        let matches = |x: &PItem| x.real && x.tag == tag;
        self.pending.iter().any(matches) || cand.iter().any(|&p| matches(&self.buckets[p as usize]))
    }

    /// Pending versions which cannot attempt another candidate.
    pub fn exhausted(&self) -> usize {
        self.pending.iter().filter(|x| x.real && x.used.count_ones() as usize == S).count()
    }
}

/// Use every MKSE batch's actual insert and replacement counts. As in the
/// original 2PC driver, simulate independent PRF outputs and random victims.
/// Keep the simulation independent of the baseline RNGs and timing.
pub(crate) struct Replay {
    table: Table,
    live: Vec<(Vec<u64>, u64)>,
    rng: rand::rngs::StdRng,
    epoch: Option<u32>,
    next: u64,
    peak: usize,
    batches: usize,
    failed: Option<&'static str>,
}

impl Replay {
    pub fn new(mu: usize, seed: u64) -> Self {
        use rand::SeedableRng;
        Self {
            table: Table::new(mu),
            live: vec![],
            rng: rand::rngs::StdRng::seed_from_u64(seed),
            epoch: None,
            next: 1,
            peak: 0,
            batches: 0,
            failed: None,
        }
    }

    fn write(&mut self, slots: usize, inserts: usize, kills: usize) -> Result<(), &'static str> {
        let mut ops = vec![OpIn::default(); slots];
        for op in &mut ops[..kills] {
            let i = self.rng.gen_range(0..self.live.len());
            op.kill = Some(self.live.swap_remove(i));
        }
        for op in &mut ops[..inserts] {
            let cand = (0..S)
                .map(|_| self.rng.gen_range(0..self.table.buckets.len() as u64))
                .collect();
            let item = (cand, self.next);
            self.next += 1;
            op.insert = Some(item.clone());
            self.live.push(item);
        }
        for part in ops.chunks(K) {
            self.table.batch(part, &mut self.rng)?;
            self.peak = self.peak.max(self.table.peak);
        }
        Ok(())
    }

    fn apply(&mut self, b: &mkse::mkse_log::BatchOut) -> Result<(), &'static str> {
        if self.epoch != Some(b.val_epoch) {
            if self.epoch.is_some() {
                self.table = Table::new(self.table.buckets.len());
                self.live.clear();
            }
            self.epoch = Some(b.val_epoch);
            let mut remaining = b.val_before;
            while remaining > 0 {
                let count = remaining.min(K);
                self.write(count, count, 0)?;
                remaining -= count;
            }
        }
        assert_eq!(
            self.live.len(),
            b.val_before,
            "wave model lost track of live versions"
        );
        let width = b.real_ops + b.dummy_ops;
        self.write(width, b.real_ops, b.superseded)?;
        self.batches += width.div_ceil(K);
        Ok(())
    }

    pub fn observe(&mut self, b: &mkse::mkse_log::BatchOut) {
        if self.failed.is_none() {
            self.failed = self.apply(b).err();
        }
    }

    pub fn report(&self, label: &str, record_bytes: usize) {
        println!(
            "[{label}] waves backend=clear-model s={S} waves={WAVES} Q={Q} batches={} probes/batch={PROBES} peak_buffer={} buffer_bytes/search={} rounds=unmeasured status={}",
            self.batches,
            self.peak,
            Q * record_bytes,
            self.failed.unwrap_or("ok")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};

    fn item(tag: u64, age: usize) -> PItem {
        let mut x = PItem::new(vec![0; S], tag, 0);
        x.used = (1 << age) - 1;
        x.cur = (x.used + 1) >> 1;
        x
    }

    #[test]
    fn duplicate_addresses_and_exhausted_lanes() {
        let mut t = Table::new(1);
        t.buckets[0] = item(1, 3);
        let mut lanes = [
            PItem::dummy(S, 0),
            item(2, 0),
            item(3, 2),
            item(4, 2),
            item(5, 8),
        ];
        let mut rng = StdRng::seed_from_u64(0);
        assert_eq!(t.wave(&mut lanes, &mut rng, None), 5);
        assert_eq!(t.buckets[0].tag, 4);
        assert_eq!(lanes.each_ref().map(|x| x.tag), [0, 2, 1, 3, 5]);
        assert_eq!(lanes[4].used, 255);
        t.wave(&mut lanes, &mut rng, None);
        assert_eq!(t.buckets[0].tag, 3);
        assert_eq!(t.buckets[0].used, 15);
    }

    #[test]
    fn kill_in_bucket_and_buffer_then_revisit() {
        let mut t = Table::new(1);
        t.buckets[0] = item(1, 8);
        t.pending.push(item(2, 8));
        let mut ops = [OpIn::default(), OpIn::default()];
        ops[0].kill = Some((vec![0; S], 1));
        ops[1].kill = Some((vec![0; S], 2));
        ops[1].insert = Some((vec![0; S], 3));
        t.batch(&ops, &mut StdRng::seed_from_u64(1)).unwrap();
        assert!(t.marks.is_empty() && t.pending.is_empty());
        assert_eq!(t.buckets[0].tag, 3);
        assert_eq!(t.buckets[0].used, 1);
    }

    #[test]
    fn overflow_is_a_failure() {
        let mut t = Table::new(1);
        t.buckets[0] = item(1, 8);
        t.pending = (2..2 + Q as u64).map(|tag| item(tag, 8)).collect();
        assert_eq!(t.exhausted(), Q);
        let op = OpIn {
            insert: Some((vec![0; S], 100)),
            ..OpIn::default()
        };
        assert_eq!(
            t.batch(&[op], &mut StdRng::seed_from_u64(0)),
            Err("buffer-overflow")
        );
        assert_eq!(t.exhausted_on_overflow, Q);
    }

    #[test]
    fn mark_peak_includes_failed_attempt() {
        let mut t = Table::new(1);
        let ops: Vec<_> = (1..=9)
            .map(|tag| OpIn { kill: Some((vec![0; S], tag)), ..OpIn::default() })
            .collect();
        assert_eq!(t.batch(&ops, &mut StdRng::seed_from_u64(1)), Err("mark-overflow"));
        assert_eq!(t.mark_peak, 9);
    }
}
