//! Cuckoo table with random-walk eviction and the invalidation discipline,
//! shared by every design: the placer (a placement server, or two servers in
//! 2PC) runs exactly this process.
//!
//! Every operation reveals exactly `alpha` bucket addresses:
//!  * a walk step evaluates a fresh state of the token it carries and reveals
//!    that position;
//!  * a padding step reveals a uniform bucket, or, with productive padding,
//!    starts a walk for a stash item at one of its fresh states.
//!
//! Deletion and the old version of a version-in-key update use either
//!  * kill marks: the owner writes a mark at every candidate of the key (by DPF,
//!    so nothing is revealed); a visit to a bucket detects a dead occupant, frees
//!    the slot, and clears the bucket's marks; or
//!  * tombstones: the dead item stays where it is, and keeps being moved, until
//!    the next rebuild.

use crate::stats::{chi2_pvalue, chi2_uniform, two_prop_z};
use rand::{rngs::SmallRng, Rng, SeedableRng};
use std::fmt::Write;

const NONE: u32 = u32::MAX;
const STASH: u32 = u32::MAX - 1;
const GONE: u32 = u32::MAX - 2;
const TRANSIT: u32 = u32::MAX - 3;
const HIST: usize = 64;

#[derive(Clone)]
pub struct Cfg {
    pub mu: usize,
    pub s: usize,
    pub alpha: usize,
    pub load: f64,
    pub ops: usize,
    pub epoch: usize,
    pub productive: bool,
    pub killmarks: bool,
    pub sweep: usize,
    pub seed: u64,
    /// Weights of insert, update (version in key), delete, dummy.
    pub mix: [f64; 4],
    /// Landing ring: if > 0, the visible stash is rewritten only every `ring`
    /// operations; in between, each operation writes `ring_r` ring slots with
    /// its leftovers or dummies, and removals from the stash are deferred.
    pub ring: usize,
    pub ring_r: usize,
    /// With the ring: at each rewrite of the visible stash, run productive
    /// walks with a budget of `merge_walks * alpha` revealed addresses (stash
    /// items go back into the table there, where every stash record is
    /// rewritten anyway). 0 = none.
    pub merge_walks: usize,
    /// Fraction of items that are never deleted or updated (like the chunks
    /// of rarely updated keywords); deletes and updates pick among the rest.
    pub cold: f64,
    /// Print a progress line every `trace` operations (0 = never).
    pub trace: usize,
    /// Stop the run once the stash holds more than this many items (0 = never).
    pub stop_stash: usize,
}

impl Cfg {
    pub fn describe(&self) -> String {
        format!(
            "mu={} s={} alpha={} load={} ops={} epoch={} productive={} killmarks={} sweep={} seed={} mix={:?} ring={} ring_r={} merge_walks={} cold={}",
            self.mu, self.s, self.alpha, self.load, self.ops, self.epoch,
            self.productive as u8, self.killmarks as u8, self.sweep, self.seed, self.mix, self.ring, self.ring_r, self.merge_walks, self.cold
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpKind {
    Insert = 0,
    Update = 1,
    Delete = 2,
    Dummy = 3,
}
const KINDS: [OpKind; 4] = [OpKind::Insert, OpKind::Update, OpKind::Delete, OpKind::Dummy];

/// Address statistics, for the uniformity experiment.
struct Addr {
    bins: usize,
    hist: [Vec<u64>; 4],
    pairs: Vec<u64>,
    last: Option<usize>,
    per_op: Vec<u32>,
    wrong_count: u64,
    /// Linkage: hits of an update's revealed addresses in the old version's
    /// candidate set, against a control (an insert's addresses in a random
    /// live item's candidate set).
    upd_hits: u64,
    upd_n: u64,
    ctl_hits: u64,
    ctl_n: u64,
}

#[derive(Default)]
struct Stats {
    ops: u64,
    stash_entries: u64,
    stash_drained: u64,
    stash_sum: u64,
    stash_max: usize,
    moves: u64,
    exhausted: u64,
    rebuilds: u64,
    dead_sum: u64,
    occupied_sum: u64,
    kills: u64,
    kills_in_stash: u64,
    kills_detected: u64,
    safety_violations: u64,
    /// Number of marks in a field, over every field of every visited bucket.
    field_hist: Vec<u64>,
    /// Number of marks in the occupant's own field, at each visit of an
    /// occupied bucket.
    occ_hist: Vec<u64>,
    /// Stash entries (leftover tokens) per operation.
    leftover_hist: Vec<u64>,
    /// Landing ring: operations whose leftovers exceed ring_r, and the number
    /// of live stash items at each rewrite of the visible stash.
    ring_overflow: u64,
    boundaries: u64,
    boundary_live_sum: u64,
    boundary_live_max: usize,
    merge_moves: u64,
    deferred_dead_dropped: u64,
    resurrections: u64,
}

pub struct Sim {
    cfg: Cfg,
    rng: SmallRng,
    smask: u32,
    cand: Vec<u32>,
    used: Vec<u32>,
    cur: Vec<u8>,
    loc: Vec<u32>,
    killed: Vec<bool>,
    occ: Vec<u32>,
    stash: Vec<u32>,
    marks: Vec<Vec<u32>>,
    alive: Vec<u32>,
    alive_pos: Vec<u32>,
    cold: Vec<bool>,
    dead_in_table: usize,
    since_rebuild: usize,
    addr: Option<Addr>,
    kind: OpKind,
    op_reveals: Vec<u32>,
    op_entries: i64,
    prod_walks: usize,
    st: Stats,
}

impl Sim {
    pub fn new(cfg: Cfg) -> Self {
        let mu = cfg.mu;
        let s = cfg.s;
        Sim {
            rng: SmallRng::seed_from_u64(cfg.seed),
            smask: if s == 32 { u32::MAX } else { (1u32 << s) - 1 },
            cand: Vec::new(),
            used: Vec::new(),
            cur: Vec::new(),
            loc: Vec::new(),
            killed: Vec::new(),
            occ: vec![NONE; mu],
            stash: Vec::new(),
            marks: if cfg.killmarks { vec![Vec::new(); mu * s] } else { Vec::new() },
            alive: Vec::new(),
            alive_pos: Vec::new(),
            cold: Vec::new(),
            dead_in_table: 0,
            since_rebuild: 0,
            addr: None,
            kind: OpKind::Dummy,
            op_reveals: Vec::new(),
            op_entries: 0,
            prod_walks: 0,
            st: Stats { field_hist: vec![0; HIST], occ_hist: vec![0; HIST], leftover_hist: vec![0; 16], ..Default::default() },
            cfg,
        }
    }

    // ----- items -----

    /// A new item; it is cold with probability `cold` if `may_be_cold` (a fresh
    /// key), never if it replaces an updated item (a new version of a hot key).
    fn new_item_c(&mut self, may_be_cold: bool) -> u32 {
        let id = self.used.len() as u32;
        for _ in 0..self.cfg.s {
            let p = self.rng.gen_range(0..self.cfg.mu as u32);
            self.cand.push(p);
        }
        self.used.push(0);
        self.cur.push(0);
        self.loc.push(GONE);
        self.killed.push(false);
        let c = may_be_cold && self.cfg.cold > 0.0 && self.rng.r#gen::<f64>() < self.cfg.cold;
        self.cold.push(c);
        self.alive_pos.push(self.alive.len() as u32);
        self.alive.push(id);
        id
    }

    fn fresh_candidates(&mut self, x: u32) {
        let s = self.cfg.s;
        for j in 0..s {
            self.cand[x as usize * s + j] = self.rng.gen_range(0..self.cfg.mu as u32);
        }
        self.used[x as usize] = 0;
    }

    fn new_item(&mut self) -> u32 {
        self.new_item_c(true)
    }

    fn remove_alive(&mut self, x: u32) {
        let i = self.alive_pos[x as usize] as usize;
        let last = *self.alive.last().unwrap();
        self.alive.swap_remove(i);
        if last != x {
            self.alive_pos[last as usize] = i as u32;
        }
    }

    fn random_alive(&mut self) -> Option<u32> {
        if self.alive.is_empty() {
            return None;
        }
        // a random item that is not cold (rejection sampling)
        for _ in 0..10_000 {
            let x = self.alive[self.rng.gen_range(0..self.alive.len())];
            if !self.cold[x as usize] {
                return Some(x);
            }
        }
        None
    }

    fn cands(&self, x: u32) -> Vec<u32> {
        let s = self.cfg.s;
        self.cand[x as usize * s..(x as usize + 1) * s].to_vec()
    }

    // ----- revealed addresses -----

    fn reveal(&mut self, p: u32) {
        self.op_reveals.push(p);
        if let Some(a) = self.addr.as_mut() {
            let b = p as usize * a.bins / self.cfg.mu;
            a.hist[self.kind as usize][b] += 1;
            let b16 = p as usize * 16 / self.cfg.mu;
            if let Some(l) = a.last {
                a.pairs[l * 16 + b16] += 1;
            }
            a.last = Some(b16);
        }
    }

    /// A revealed access to bucket p: detect a dead occupant and clear marks.
    fn visit(&mut self, p: u32) {
        if !self.cfg.killmarks {
            return;
        }
        let s = self.cfg.s;
        let base = p as usize * s;
        for j in 0..s {
            let c = self.marks[base + j].len();
            self.st.field_hist[c.min(HIST - 1)] += 1;
        }
        let y = self.occ[p as usize];
        if y != NONE {
            let f = base + self.cur[y as usize] as usize;
            self.st.occ_hist[self.marks[f].len().min(HIST - 1)] += 1;
            if self.killed[y as usize] {
                if self.marks[f].contains(&y) {
                    self.occ[p as usize] = NONE;
                    self.loc[y as usize] = GONE;
                    self.dead_in_table -= 1;
                    self.st.kills_detected += 1;
                } else {
                    self.st.safety_violations += 1;
                }
            }
        }
        for j in 0..s {
            self.marks[base + j].clear();
        }
    }

    // ----- placement -----

    fn pick_fresh(&mut self, x: u32) -> Option<usize> {
        let free = !self.used[x as usize] & self.smask;
        if free == 0 {
            return None;
        }
        let k = self.rng.gen_range(0..free.count_ones());
        let mut f = free;
        for _ in 0..k {
            f &= f - 1;
        }
        Some(f.trailing_zeros() as usize)
    }

    /// Random walk carrying `tok`; returns the token left over when the budget
    /// runs out or the token has no fresh state.
    fn walk(&mut self, mut tok: u32, budget: &mut usize, record: bool) -> Option<u32> {
        let s = self.cfg.s;
        while *budget > 0 {
            let Some(j) = self.pick_fresh(tok) else {
                self.st.exhausted += 1;
                return Some(tok);
            };
            self.used[tok as usize] |= 1 << j;
            let p = self.cand[tok as usize * s + j];
            if record {
                self.reveal(p);
            }
            *budget -= 1;
            self.visit(p);
            let y = self.occ[p as usize];
            if self.cfg.killmarks && self.killed[tok as usize] {
                // Safety: a dead item must never be placed back into the table.
                self.st.resurrections += 1;
            }
            self.occ[p as usize] = tok;
            self.loc[tok as usize] = p;
            self.cur[tok as usize] = j as u8;
            if y == NONE {
                return None;
            }
            self.st.moves += 1;
            tok = y;
            self.loc[y as usize] = TRANSIT;
        }
        Some(tok)
    }

    fn to_stash(&mut self, x: u32) {
        self.loc[x as usize] = STASH;
        self.stash.push(x);
        self.st.stash_entries += 1;
        self.op_entries += 1;
    }

    /// Spend the rest of an address budget: productive walks (at most
    /// `prod_cap` of them), then uniform addresses.
    fn pad(&mut self, budget: &mut usize, prod_cap: usize) {
        while *budget > 0 {
            if self.prod_walks < prod_cap {
                // A live stash item with a fresh state, if any. Under kill
                // marks the placer knows which stash items are dead.
                let movable: Vec<usize> = (0..self.stash.len())
                    .filter(|&i| {
                        let z = self.stash[i] as usize;
                        (!self.used[z] & self.smask) != 0 && !(self.cfg.killmarks && self.killed[z])
                    })
                    .collect();
                if !movable.is_empty() {
                    let i = movable[self.rng.gen_range(0..movable.len())];
                    let z = self.stash.swap_remove(i);
                    self.loc[z as usize] = TRANSIT;
                    self.prod_walks += 1;
                    match self.walk(z, budget, true) {
                        Some(t) => {
                            if t != z {
                                self.st.stash_drained += 1;
                            }
                            self.to_stash(t);
                            if t == z {
                                self.st.stash_entries -= 1; // it never left
                                self.op_entries -= 1;
                            }
                        }
                        None => self.st.stash_drained += 1,
                    }
                    continue;
                }
            }
            let p = self.rng.gen_range(0..self.cfg.mu as u32);
            self.reveal(p);
            self.visit(p);
            *budget -= 1;
        }
    }

    fn kill(&mut self, y: u32) {
        self.killed[y as usize] = true;
        self.remove_alive(y);
        self.st.kills += 1;
        let l = self.loc[y as usize];
        if l == STASH {
            if self.cfg.killmarks && self.cfg.ring == 0 {
                // The 2PC compares the tag against every stash entry now.
                let i = self.stash.iter().position(|&z| z == y).unwrap();
                self.stash.swap_remove(i);
                self.loc[y as usize] = GONE;
                self.st.kills_in_stash += 1;
            }
            return;
        }
        assert!(l < TRANSIT, "killed item must be placed");
        self.dead_in_table += 1;
        if self.cfg.killmarks {
            let s = self.cfg.s;
            for j in 0..s {
                let p = self.cand[y as usize * s + j] as usize;
                self.marks[p * s + j].push(y);
            }
        }
    }

    // ----- operations -----

    fn op(&mut self, kind: OpKind) {
        self.kind = kind;
        self.op_reveals.clear();
        self.op_entries = 0;
        self.prod_walks = 0;
        let mut budget = self.cfg.alpha;
        let mut link: Option<(Vec<u32>, bool)> = None;
        match kind {
            OpKind::Insert => {
                // Control: s uniformly random positions, independent of the walk.
                let ctl: Vec<u32> = (0..self.cfg.s).map(|_| self.rng.gen_range(0..self.cfg.mu as u32)).collect();
                link = Some((ctl, false));
                let x = self.new_item();
                if let Some(t) = self.walk(x, &mut budget, true) {
                    self.to_stash(t);
                }
            }
            OpKind::Update => {
                if let Some(y) = self.random_alive() {
                    link = Some((self.cands(y), true));
                    self.kill(y);
                }
                let x = self.new_item_c(false);
                if let Some(t) = self.walk(x, &mut budget, true) {
                    self.to_stash(t);
                }
            }
            OpKind::Delete => {
                if let Some(y) = self.random_alive() {
                    self.kill(y);
                }
            }
            OpKind::Dummy => {}
        }
        let prod_cap = if !self.cfg.productive {
            0
        } else if self.cfg.ring > 0 {
            self.cfg.ring_r.saturating_sub(1)
        } else {
            usize::MAX
        };
        self.pad(&mut budget, prod_cap);
        for _ in 0..self.cfg.sweep {
            let p = self.rng.gen_range(0..self.cfg.mu as u32);
            self.visit(p); // sweep visits check marks only; they write nothing
        }
        if let Some(a) = self.addr.as_mut() {
            if self.op_reveals.len() != self.cfg.alpha {
                a.wrong_count += 1;
            }
            a.per_op.push(self.op_reveals.len() as u32);
            a.last = None;
            if let Some((set, is_update)) = link {
                let hits = self.op_reveals.iter().filter(|p| set.contains(p)).count() as u64;
                let n = self.op_reveals.len() as u64;
                if is_update {
                    a.upd_hits += hits;
                    a.upd_n += n;
                } else {
                    a.ctl_hits += hits;
                    a.ctl_n += n;
                }
            }
        }
        // per-op stats
        let e = self.op_entries.max(0) as usize;
        self.st.leftover_hist[e.min(15)] += 1;
        if self.cfg.ring > 0 && e > self.cfg.ring_r {
            self.st.ring_overflow += 1;
        }
        self.st.ops += 1;
        if self.cfg.ring > 0 && self.st.ops % self.cfg.ring as u64 == 0 {
            self.ring_boundary();
        }
        self.st.stash_sum += self.stash.len() as u64;
        self.st.stash_max = self.st.stash_max.max(self.stash.len());
        self.st.dead_sum += self.dead_in_table as u64;
        self.st.occupied_sum += (self.alive.len() + self.dead_in_table) as u64;
        self.since_rebuild += 1;
        if self.since_rebuild >= self.cfg.epoch {
            self.rebuild();
        }
    }

    fn choose_kind(&mut self) -> OpKind {
        let m = self.cfg.mix;
        let tot: f64 = m.iter().sum();
        let mut r = self.rng.r#gen::<f64>() * tot;
        let mut k = OpKind::Dummy;
        for (i, w) in m.iter().enumerate() {
            if r < *w {
                k = KINDS[i];
                break;
            }
            r -= w;
        }
        // Keep the load near its target.
        let target = self.cfg.load * self.cfg.mu as f64;
        let n = self.alive.len() as f64;
        match k {
            OpKind::Insert if n >= target * 1.02 => OpKind::Delete,
            OpKind::Delete if n <= target * 0.98 => OpKind::Insert,
            _ => k,
        }
    }

    /// Rewrite the visible stash: merge the ring, drop deferred dead items, and
    /// record how many live items the stash must hold.
    fn ring_boundary(&mut self) {
        let mut kept = Vec::with_capacity(self.stash.len());
        for z in std::mem::take(&mut self.stash) {
            if self.killed[z as usize] && self.cfg.killmarks {
                self.loc[z as usize] = GONE;
                self.st.deferred_dead_dropped += 1;
            } else {
                kept.push(z);
            }
        }
        self.stash = kept;
        if self.cfg.merge_walks > 0 {
            // productive walks at the rewrite; leftovers return to the stash
            let mut budget = self.cfg.merge_walks * self.cfg.alpha;
            self.prod_walks = 0;
            let before = self.st.moves;
            self.pad(&mut budget, usize::MAX);
            self.st.merge_moves += self.st.moves - before;
        }
        let live = self.stash.len();
        self.st.boundaries += 1;
        self.st.boundary_live_sum += live as u64;
        self.st.boundary_live_max = self.st.boundary_live_max.max(live);
    }

    /// Re-place every live item under fresh candidates (a new epoch). Dead
    /// items are dropped.
    fn rebuild(&mut self) {
        self.st.rebuilds += 1;
        self.since_rebuild = 0;
        self.occ.iter_mut().for_each(|o| *o = NONE);
        for m in self.marks.iter_mut() {
            m.clear();
        }
        for z in std::mem::take(&mut self.stash) {
            self.loc[z as usize] = GONE;
        }
        self.dead_in_table = 0;
        let items = self.alive.clone();
        let saved = self.addr.take();
        for x in items {
            self.fresh_candidates(x);
            let mut b = self.cfg.alpha;
            if let Some(t) = self.walk(x, &mut b, false) {
                self.loc[t as usize] = STASH;
                self.stash.push(t);
            }
        }
        self.addr = saved;
        // A rebuild also rewrites the visible stash: it must hold what the
        // rebuild leaves there.
        if self.cfg.ring > 0 {
            self.st.boundary_live_max = self.st.boundary_live_max.max(self.stash.len());
        }
    }

    // ----- drivers -----

    pub fn fill(&mut self) {
        let target = (self.cfg.load * self.cfg.mu as f64) as usize;
        while self.alive.len() < target {
            self.op(OpKind::Insert);
        }
    }

    pub fn run_ops(&mut self, n: usize) {
        for i in 0..n {
            let k = self.choose_kind();
            self.op(k);
            if self.cfg.stop_stash > 0 && self.stash.len() > self.cfg.stop_stash {
                println!("stopped ops={} stash={} (more than stop_stash = {})", i + 1, self.stash.len(), self.cfg.stop_stash);
                break;
            }
            if self.cfg.trace > 0 && (i + 1) % self.cfg.trace == 0 {
                let ex = self.alive.iter().filter(|&&x| (!self.used[x as usize] & self.smask) == 0).count();
                let used: u64 = self.alive.iter().map(|&x| (self.used[x as usize] & self.smask).count_ones() as u64).sum();
                println!(
                    "trace ops={} stash={} stash_max_so_far={} exhausted_items={:.4} mean_states_used={:.2} rebuilds={}",
                    i + 1, self.stash.len(), self.st.stash_max, ex as f64 / self.alive.len().max(1) as f64,
                    used as f64 / self.alive.len().max(1) as f64, self.st.rebuilds
                );
            }
        }
    }

    pub fn reset_stats(&mut self) {
        self.st = Stats { field_hist: vec![0; HIST], occ_hist: vec![0; HIST], leftover_hist: vec![0; 16], ..Default::default() };
    }

    pub fn collect_addresses(&mut self, bins: usize) {
        self.addr = Some(Addr {
            bins,
            hist: std::array::from_fn(|_| vec![0; bins]),
            pairs: vec![0; 256],
            last: None,
            per_op: Vec::new(),
            wrong_count: 0,
            upd_hits: 0,
            upd_n: 0,
            ctl_hits: 0,
            ctl_n: 0,
        });
    }

    // ----- reports -----

    pub fn report_uniformity(&self) -> String {
        let a = self.addr.as_ref().expect("addresses not collected");
        let mut o = String::new();
        let _ = writeln!(o, "operations: {}  operations with a revealed-address count other than alpha: {}", a.per_op.len(), a.wrong_count);
        let _ = writeln!(o, "per-type uniformity of revealed addresses ({} bins):", a.bins);
        let _ = writeln!(o, "{:<8} {:>12} {:>10} {:>10}", "type", "addresses", "chi2/df", "p-value");
        for k in KINDS {
            let h = &a.hist[k as usize];
            let n: u64 = h.iter().sum();
            if n == 0 {
                continue;
            }
            let (c, df) = chi2_uniform(h);
            let _ = writeln!(o, "{:<8} {:>12} {:>10.4} {:>10.4}", format!("{k:?}"), n, c / df as f64, chi2_pvalue(c, df));
        }
        let (c, df) = chi2_uniform(&a.pairs);
        let _ = writeln!(o, "consecutive-address pairs (16x16 cells): chi2/df={:.4} p={:.4}", c / df as f64, chi2_pvalue(c, df));
        let exp = self.cfg.s as f64 / self.cfg.mu as f64;
        let ru = a.upd_hits as f64 / a.upd_n.max(1) as f64;
        let rc = a.ctl_hits as f64 / a.ctl_n.max(1) as f64;
        let _ = writeln!(
            o,
            "update linkage: share of an update's addresses that hit the old version's candidates = {:.3e} ({} of {}); \
             control (an insert's addresses vs s random positions) = {:.3e} ({} of {}); s/mu = {:.3e}; z(update vs control) = {:.2}",
            ru, a.upd_hits, a.upd_n, rc, a.ctl_hits, a.ctl_n, exp, two_prop_z(a.upd_hits, a.upd_n, a.ctl_hits, a.ctl_n)
        );
        o
    }

    pub fn report_stash(&self) -> String {
        let st = &self.st;
        let n = st.ops.max(1) as f64;
        let mut o = String::new();
        let _ = writeln!(o, "ops={} rebuilds={}", st.ops, st.rebuilds);
        let _ = writeln!(
            o,
            "stash: mean={:.2} max={} entries/op={:.4} drained/op={:.4}",
            st.stash_sum as f64 / n, st.stash_max, st.stash_entries as f64 / n, st.stash_drained as f64 / n
        );
        let _ = writeln!(o, "moves/op={:.3} exhausted-token events/op={:.4}", st.moves as f64 / n, st.exhausted as f64 / n);
        let _ = writeln!(
            o,
            "dead items occupying buckets: mean={:.1} ({:.2}% of buckets); occupied load mean={:.4}",
            st.dead_sum as f64 / n,
            100.0 * st.dead_sum as f64 / n / self.cfg.mu as f64,
            st.occupied_sum as f64 / n / self.cfg.mu as f64
        );
        let lh = &st.leftover_hist;
        let tot: u64 = lh.iter().sum();
        let maxl = lh.iter().rposition(|&c| c > 0).unwrap_or(0);
        let _ = writeln!(
            o,
            "leftovers per op: P(0)={:.6} P(1)={:.3e} P(2)={:.3e} P(>2)={:.3e} max={}",
            lh[0] as f64 / tot.max(1) as f64,
            lh[1] as f64 / tot.max(1) as f64,
            lh[2] as f64 / tot.max(1) as f64,
            lh[3..].iter().sum::<u64>() as f64 / tot.max(1) as f64,
            maxl
        );
        if self.cfg.ring > 0 {
            let b = self.cfg.ring;
            let r = self.cfg.ring_r;
            let sigma = st.boundary_live_max;
            let _ = writeln!(
                o,
                "ring B={} r={}: ops with more than r leftovers={} rewrites={} live stash at a rewrite mean={:.2} max={} dead dropped at rewrites={} resurrections={}",
                b, r, st.ring_overflow, st.boundaries,
                st.boundary_live_sum as f64 / st.boundaries.max(1) as f64, sigma,
                st.deferred_dead_dropped, st.resurrections
            );
            let _ = writeln!(
                o,
                "with sigma={sigma}: record-shuffle sources per op per server = {:.2} (alpha + 1 + r{} + (sigma + rB{})/B); reader downloads sigma + rB = {} slots; productive moves at rewrites per op = {:.3}",
                {
                    let a = self.cfg.alpha as f64;
                    let per_op = a + 1.0 + r as f64 + if self.cfg.productive { sigma as f64 } else { 0.0 };
                    let merge = (sigma + r * b + self.cfg.merge_walks * self.cfg.alpha) as f64;
                    per_op + merge / b as f64
                },
                if self.cfg.productive { " + sigma, for the per-op productive walk" } else { "" },
                if self.cfg.merge_walks > 0 { " + the merge walks' addresses" } else { "" },
                sigma + r * b,
                st.merge_moves as f64 / n
            );
        }
        o
    }

    pub fn report_marks(&self) -> String {
        let st = &self.st;
        let mut o = String::new();
        let _ = writeln!(
            o,
            "kills={} in-stash={} detected-at-visit={} still-pending={} safety-violations={}",
            st.kills, st.kills_in_stash, st.kills_detected, self.dead_in_table, st.safety_violations
        );
        let fv: u64 = st.field_hist.iter().sum();
        let ov: u64 = st.occ_hist.iter().sum();
        let mean_f = st.field_hist.iter().enumerate().map(|(i, c)| i as f64 * *c as f64).sum::<f64>() / fv.max(1) as f64;
        let _ = writeln!(o, "field visits={} mean marks per field at a visit={:.4e}", fv, mean_f);
        let _ = writeln!(o, "{:>3} {:>14} {:>14}", "t", "P(field>t)", "P(occ-field>t)");
        for t in 0..=12 {
            let tail_f: u64 = st.field_hist[t + 1..].iter().sum();
            let tail_o: u64 = st.occ_hist[t + 1..].iter().sum();
            let _ = writeln!(
                o,
                "{:>3} {:>14.4e} {:>14.4e}",
                t,
                tail_f as f64 / fv.max(1) as f64,
                tail_o as f64 / ov.max(1) as f64
            );
            if tail_f == 0 && tail_o == 0 {
                break;
            }
        }
        let max_f = st.field_hist.iter().rposition(|&c| c > 0).unwrap_or(0);
        let _ = writeln!(o, "largest marks count seen in a field: {}", max_f);
        o
    }
}
