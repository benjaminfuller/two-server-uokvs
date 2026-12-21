//! The random-walk cuckoo insertion of the full two-server design, as a
//! two-party computation, together with a plaintext reference that makes the
//! same decisions.
//!
//! One operation (the rules of `sim/src/table.rs` with kill marks, productive
//! padding and the landing ring):
//!  1. kill: the owner sends s additive DPFs that add the power sums
//!     (h, h^2, ..., h^t) of the dead key's tag h into field j of candidate
//!     bucket c_j (a zero DPF at a random point when nothing is deleted); the
//!     2PC also compares h with every stash and ring entry;
//!  2. alpha walk steps. Each step: if the carried token is real but has no
//!     fresh state, it goes to a ring slot (a leftover); if no token is real
//!     and no productive walk has run yet, the token becomes the first movable
//!     stash item in a public random order; a real token picks the first fresh
//!     state in a public random order, a dummy a random position; the position
//!     is revealed; the visited bucket's occupant is tested against the marks
//!     of its field and freed if killed, and the bucket's marks are cleared; a
//!     real token is placed and the occupant becomes the token;
//!  3. a real token left at the end is a leftover.
//! Every B operations the ring is merged into the stash (first free slot,
//! oblivious) and dead entries are dropped. Productive padding can run inside
//! each operation (`productive`) or at the merge (`merge_walks`), where the
//! stash records are rewritten anyway: walks of stash items with a budget of
//! merge_walks * alpha revealed addresses, leftovers back to the stash.
//!
//! Owners submit the s candidate positions of a new item (as shares), so the
//! 2PC never evaluates the position PRF: H(K, e, j) is computed by the owner,
//! who knows K, and travels with the item as secret-shared metadata.
//!
//! Provenance: every token carries a one-hot `src` over the operation's
//! record sources (the old records of the buckets it revealed, the new item,
//! the stash records, dummies for empty ring slots). At the end, the `src` of
//! every bucket written and every ring slot is the secret permutation the
//! record shuffle applies (`apply.rs`).

use crate::mpc::{Mpc, Stats, A, B};
use bench::{dpf, fp};
use rand::{rngs::StdRng, seq::SliceRandom, Rng};
use std::collections::HashMap;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct WCfg {
    pub mu: usize,
    pub s: usize,
    pub alpha: usize,
    /// power sums per mark field (marks a field can hold between visits)
    pub t: usize,
    /// stash capacity (at most 64: one word of bits)
    pub sigma: usize,
    /// ring slots written per operation
    pub r: usize,
    /// operations between ring merges (the landing ring has r * ring_b slots)
    pub ring_b: usize,
    /// productive padding inside each operation (at most one walk of a stash
    /// item; all stash records become shuffle sources of every operation)
    pub productive: bool,
    /// productive walks at each ring merge, with a budget of
    /// merge_walks * alpha revealed addresses (stash records are rewritten
    /// there anyway)
    pub merge_walks: usize,
}

impl WCfg {
    pub fn smask(&self) -> u64 {
        if self.s == 64 { !0 } else { (1u64 << self.s) - 1 }
    }
    /// sources of one operation: alpha revealed buckets, the new item, the
    /// stash, r dummies
    pub fn op_sources(&self) -> usize {
        self.alpha + 1 + self.sigma + self.r
    }
    /// sources of a ring merge: the stash, the ring, then the buckets its
    /// productive walks reveal
    pub fn merge_sources(&self) -> usize {
        self.sigma + self.r * self.ring_b + self.merge_steps()
    }
    pub fn merge_steps(&self) -> usize {
        self.merge_walks * self.alpha
    }
    pub fn words(&self) -> usize {
        self.op_sources().max(self.merge_sources()).div_ceil(64)
    }
    pub fn nbits(&self) -> u32 {
        (usize::BITS - (self.mu - 1).leading_zeros()).max(1)
    }
    pub fn check(&self) {
        assert!(self.s >= 2 && self.s <= 16, "s in 2..=16");
        assert!(self.sigma >= 1 && self.sigma <= 64, "sigma in 1..=64 (one word of stash bits)");
        assert!(self.r >= 1 && self.r < 63, "r in 1..63");
        assert!(self.t >= 1, "t >= 1");
        assert!(self.mu >= 2 && (self.mu as u64) < fp::P, "mu");
    }
}

/// Public randomness of one operation (both servers know it; so does the
/// reference). Positions of padding steps are dealer randomness in the 2PC;
/// the reference reads the same values.
#[derive(Clone, Debug)]
pub struct Coins {
    pub stash_order: Vec<usize>,
    pub step_order: Vec<Vec<usize>>,
    pub pad: Vec<u64>,
}

impl Coins {
    pub fn draw(cfg: &WCfg, rng: &mut StdRng) -> Coins {
        let mut so: Vec<usize> = (0..cfg.sigma).collect();
        so.shuffle(rng);
        let mut step_order = Vec::with_capacity(cfg.alpha);
        let mut pad = Vec::with_capacity(cfg.alpha);
        for _ in 0..cfg.alpha {
            let mut o: Vec<usize> = (0..cfg.s).collect();
            o.shuffle(rng);
            step_order.push(o);
            pad.push(rng.gen_range(0..cfg.mu as u64));
        }
        Coins { stash_order: so, step_order, pad }
    }
}

/// Public randomness of a ring merge's productive walks: per step, an order of
/// the stash slots, an order of the states and a padding position.
#[derive(Clone, Debug)]
pub struct MergeCoins {
    pub stash_order: Vec<Vec<usize>>,
    pub step_order: Vec<Vec<usize>>,
    pub pad: Vec<u64>,
}

impl MergeCoins {
    pub fn draw(cfg: &WCfg, rng: &mut StdRng) -> MergeCoins {
        let n = cfg.merge_steps();
        let (mut so, mut st, mut pad) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
        for _ in 0..n {
            let mut o: Vec<usize> = (0..cfg.sigma).collect();
            o.shuffle(rng);
            so.push(o);
            let mut o: Vec<usize> = (0..cfg.s).collect();
            o.shuffle(rng);
            st.push(o);
            pad.push(rng.gen_range(0..cfg.mu as u64));
        }
        MergeCoins { stash_order: so, step_order: st, pad }
    }
}

/// Public outcome of a ring merge (and, for checking, its destinations' sources).
#[derive(Clone, Debug, Default)]
pub struct MergeOut {
    pub revealed: Vec<usize>,
    pub dset: Vec<usize>,
    /// sources of the stash slots, then of the buckets of `dset`
    pub dest_src: Vec<usize>,
}

/// What the owner submits for one operation.
#[derive(Clone, Debug, Default)]
pub struct OpIn {
    /// candidate positions and tag of a new item
    pub insert: Option<(Vec<u64>, u64)>,
    /// candidate positions and tag of a key to delete
    pub kill: Option<(Vec<u64>, u64)>,
    /// this operation carries no kill slot (no kill DPFs, no stash tag check);
    /// which operations carry one is public (a per-batch budget)
    pub no_kill_slot: bool,
}

// ------------------------------------------------------------------ plaintext

#[derive(Clone, Debug, PartialEq)]
pub struct PItem {
    pub real: bool,
    pub cand: Vec<u64>,
    pub used: u64,
    pub cur: u64,
    pub tag: u64,
    pub src: usize,
}

impl PItem {
    pub fn dummy(s: usize, src: usize) -> PItem {
        PItem { real: false, cand: vec![0; s], used: 0, cur: 0, tag: 0, src }
    }
    pub fn new(cand: Vec<u64>, tag: u64, src: usize) -> PItem {
        PItem { real: true, cand, used: 0, cur: 0, tag, src }
    }
    /// The fields that matter for a live item (src is per operation).
    pub fn same_live(&self, o: &PItem) -> bool {
        self.real == o.real && (!self.real || (self.cand == o.cand && self.used == o.used && self.cur == o.cur && self.tag == o.tag))
    }
}

/// Result of one operation, in public terms plus (for checking) the
/// destinations' sources.
#[derive(Clone, Debug, Default)]
pub struct OpOut {
    pub revealed: Vec<usize>,
    /// distinct revealed buckets, in order of first reveal
    pub dset: Vec<usize>,
    /// source index of each destination: the buckets of `dset`, then the r ring slots
    pub dest_src: Vec<usize>,
    pub ring_overflow: bool,
    pub leftovers: usize,
}

pub struct RefTable {
    pub cfg: WCfg,
    pub bk: Vec<PItem>,
    pub marks: Vec<Vec<u64>>,
    pub stash: Vec<PItem>,
    pub ring: Vec<PItem>,
    pub ops: usize,
    pub mark_overflow: u64,
    pub max_marks: usize,
    pub ring_overflow: u64,
    pub stash_overflow: u64,
}

fn first_free(free: u64, order: &[usize]) -> Option<usize> {
    order.iter().copied().find(|&j| (free >> j) & 1 == 1)
}

impl RefTable {
    pub fn new(cfg: WCfg) -> Self {
        cfg.check();
        let s = cfg.s;
        RefTable {
            bk: vec![PItem::dummy(s, 0); cfg.mu],
            marks: vec![Vec::new(); cfg.mu * s],
            stash: vec![PItem::dummy(s, 0); cfg.sigma],
            ring: Vec::new(),
            ops: 0,
            mark_overflow: 0,
            max_marks: 0,
            ring_overflow: 0,
            stash_overflow: 0,
            cfg,
        }
    }

    pub fn op(&mut self, inp: &OpIn, c: &Coins) -> OpOut {
        let cf = self.cfg.clone();
        let (s, a) = (cf.s, cf.alpha);
        let smask = cf.smask();
        if let Some((cand, h)) = &inp.kill {
            for e in self.stash.iter_mut().chain(self.ring.iter_mut()) {
                if e.real && e.tag == *h {
                    e.real = false;
                }
            }
            for j in 0..s {
                self.marks[cand[j] as usize * s + j].push(*h);
            }
        }
        for (i, e) in self.stash.iter_mut().enumerate() {
            e.src = a + 1 + i;
        }
        let mut ring: Vec<PItem> = (0..cf.r).map(|k| PItem::dummy(s, a + 1 + cf.sigma + k)).collect();
        let x = if cf.productive {
            c.stash_order.iter().copied().find(|&i| self.stash[i].real && (!self.stash[i].used & smask) != 0)
        } else {
            None
        };
        let mut t = match &inp.insert {
            Some((cand, tag)) => PItem::new(cand.clone(), *tag, a),
            None => PItem::dummy(s, a),
        };
        let (mut pw, mut cnt) = (false, 0usize);
        let mut out = OpOut::default();
        let mut leftover = |t: &PItem, ring: &mut Vec<PItem>, out: &mut OpOut| {
            out.leftovers += 1;
            if cnt < cf.r {
                ring[cnt] = t.clone();
                cnt += 1;
            } else {
                out.ring_overflow = true;
            }
        };
        for k in 0..a {
            if t.real && (!t.used & smask) == 0 {
                leftover(&t, &mut ring, &mut out);
                t.real = false;
            }
            if !t.real && !pw {
                if let Some(i) = x {
                    t = self.stash[i].clone();
                    pw = true;
                }
            }
            let p = if t.real {
                let j = first_free(!t.used & smask, &c.step_order[k]).unwrap();
                t.used |= 1 << j;
                t.cur = 1 << j;
                t.cand[j] as usize
            } else {
                c.pad[k] as usize
            };
            out.revealed.push(p);
            self.visit_place(&mut t, p, &mut out.dset, 0);
        }
        if t.real {
            leftover(&t, &mut ring, &mut out);
        }
        if pw {
            self.stash[x.unwrap()].real = false;
        }
        if out.ring_overflow {
            self.ring_overflow += 1;
        }
        out.dest_src = out.dset.iter().map(|&p| self.bk[p].src).chain(ring.iter().map(|e| e.src)).collect();
        self.ring.extend(ring);
        self.ops += 1;
        out
    }

    /// Visit bucket p (kill test of its occupant, clear its marks; on the
    /// first visit of this operation its record becomes source
    /// `src_base + slot`) and place a real token there.
    fn visit_place(&mut self, t: &mut PItem, p: usize, dset: &mut Vec<usize>, src_base: usize) {
        let s = self.cfg.s;
        let mut bp = self.bk[p].clone();
        for j in 0..s {
            let n = self.marks[p * s + j].len();
            self.max_marks = self.max_marks.max(n);
            if n > self.cfg.t {
                self.mark_overflow += 1;
            }
        }
        if bp.real && bp.cur != 0 {
            let j = bp.cur.trailing_zeros() as usize;
            if self.marks[p * s + j].contains(&bp.tag) {
                bp.real = false;
            }
        }
        for j in 0..s {
            self.marks[p * s + j].clear();
        }
        if !dset.contains(&p) {
            dset.push(p);
            bp.src = src_base + dset.len() - 1;
        }
        if t.real {
            self.bk[p] = t.clone();
            *t = bp;
        } else {
            self.bk[p] = bp;
        }
    }

    fn stash_put(&mut self, t: &mut PItem) {
        match self.stash.iter().position(|z| !z.real) {
            Some(i) => std::mem::swap(&mut self.stash[i], t),
            None => self.stash_overflow += 1,
        }
    }

    /// Merge the ring into the stash (each live ring entry to the first free
    /// stash slot), then run the productive walks: a token that is not real
    /// takes the first movable stash item in the step's order; an exhausted
    /// token, and a real token at the end, go to the first free stash slot.
    /// Sources: stash slots 0..sigma, ring entries sigma.., then the revealed
    /// buckets.
    pub fn merge(&mut self, c: &MergeCoins) -> MergeOut {
        let sg = self.cfg.sigma;
        let smask = self.cfg.smask();
        for (i, e) in self.stash.iter_mut().enumerate() {
            e.src = i;
        }
        let ring = std::mem::take(&mut self.ring);
        let base = sg + ring.len();
        let mut t = PItem::dummy(self.cfg.s, 0);
        for (k, mut e) in ring.into_iter().enumerate() {
            e.src = sg + k;
            if e.real {
                self.stash_put(&mut e);
            }
            // Keep one unused source for the first vacated stash slot.
            t.src = e.src;
        }
        let mut out = MergeOut::default();
        for k in 0..self.cfg.merge_steps() {
            if t.real && (!t.used & smask) == 0 {
                self.stash_put(&mut t);
                t.real = false;
            }
            if !t.real {
                if let Some(i) = c.stash_order[k].iter().copied().find(|&i| self.stash[i].real && (!self.stash[i].used & smask) != 0) {
                    std::mem::swap(&mut t, &mut self.stash[i]);
                }
            }
            let p = if t.real {
                let j = first_free(!t.used & smask, &c.step_order[k]).unwrap();
                t.used |= 1 << j;
                t.cur = 1 << j;
                t.cand[j] as usize
            } else {
                c.pad[k] as usize
            };
            out.revealed.push(p);
            self.visit_place(&mut t, p, &mut out.dset, base);
        }
        if t.real {
            self.stash_put(&mut t);
        }
        out.dest_src = self.stash.iter().map(|e| e.src).chain(out.dset.iter().map(|&p| self.bk[p].src)).collect();
        out
    }

    pub fn stash_live(&self) -> usize {
        self.stash.iter().filter(|e| e.real).count()
    }
    pub fn live(&self) -> usize {
        self.bk.iter().filter(|e| e.real).count()
    }
}

// ------------------------------------------------------------------ shared

#[derive(Clone, Debug)]
pub struct SItem {
    pub real: B,
    pub cand: Vec<A>,
    pub used: B,
    pub cur: B,
    pub tag: A,
    pub src: Vec<B>,
}

impl SItem {
    pub fn share(m: &mut Mpc, p: &PItem, words: usize) -> SItem {
        let mut src = vec![B::public(0); words];
        src[p.src / 64] = B::public(1u64 << (p.src % 64));
        SItem {
            real: m.share_b(p.real as u64),
            cand: p.cand.iter().map(|&c| m.share_a(c)).collect(),
            used: m.share_b(p.used),
            cur: m.share_b(p.cur),
            tag: m.share_a(p.tag),
            src,
        }
    }
    /// Reconstruct (for checking only; not part of the protocol).
    pub fn open(&self) -> PItem {
        let mut src = usize::MAX;
        for (w, b) in self.src.iter().enumerate() {
            let v = b.val();
            if v != 0 {
                assert!(v.count_ones() == 1 && src == usize::MAX, "src is not one-hot");
                src = w * 64 + v.trailing_zeros() as usize;
            }
        }
        PItem {
            real: self.real.val() & 1 == 1,
            cand: self.cand.iter().map(|a| a.val()).collect(),
            used: self.used.val(),
            cur: self.cur.val(),
            tag: self.tag.val(),
            src,
        }
    }
    fn at(&self, d: u32) -> SItem {
        SItem {
            real: self.real.at(d),
            cand: self.cand.iter().map(|a| a.at(d)).collect(),
            used: self.used.at(d),
            cur: self.cur.at(d),
            tag: self.tag.at(d),
            src: self.src.iter().map(|b| b.at(d)).collect(),
        }
    }
    fn set_src(&mut self, i: usize) {
        for (w, b) in self.src.iter_mut().enumerate() {
            *b = B::public(if i / 64 == w { 1u64 << (i % 64) } else { 0 });
        }
    }
    fn arith(&self) -> Vec<A> {
        let mut v = self.cand.clone();
        v.push(self.tag);
        v
    }
    fn boolean(&self) -> Vec<B> {
        let mut v = vec![self.real, self.used, self.cur];
        v.extend_from_slice(&self.src);
        v
    }
    fn from_parts(s: usize, ar: &[A], bo: &[B]) -> SItem {
        SItem { cand: ar[..s].to_vec(), tag: ar[s], real: bo[0], used: bo[1], cur: bo[2], src: bo[3..].to_vec() }
    }
}

/// c ? x : y for whole items, many at once (one round of products).
pub fn mux_items(m: &mut Mpc, c: &[B], x: &[&SItem], y: &[&SItem]) -> Vec<SItem> {
    let s = x[0].cand.len();
    let ca = m.b2a(c);
    let (mut cv, mut xa, mut ya) = (Vec::new(), Vec::new(), Vec::new());
    let (mut cb, mut xb, mut yb) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..c.len() {
        let (ax, ay) = (x[i].arith(), y[i].arith());
        cv.extend(std::iter::repeat(ca[i]).take(ax.len()));
        xa.extend(ax);
        ya.extend(ay);
        let (bx, by) = (x[i].boolean(), y[i].boolean());
        cb.extend(std::iter::repeat(c[i]).take(bx.len()));
        xb.extend(bx);
        yb.extend(by);
    }
    let ra = m.mux_a(&cv, &xa, &ya);
    let rb = m.mux_b(&cb, &xb, &yb);
    let (na, nb) = (s + 1, x[0].boolean().len());
    (0..c.len()).map(|i| SItem::from_parts(s, &ra[i * na..(i + 1) * na], &rb[i * nb..(i + 1) * nb])).collect()
}

/// Sum over i of sel_i * item_i, for one-hot sel (shared bits).
fn select_items(m: &mut Mpc, sel: &[B], items: &[SItem]) -> SItem {
    let s = items[0].cand.len();
    let sa = m.b2a(sel);
    let (mut xs, mut ys) = (Vec::new(), Vec::new());
    let (mut cb, mut vb) = (Vec::new(), Vec::new());
    for (i, it) in items.iter().enumerate() {
        let ar = it.arith();
        xs.extend(std::iter::repeat(sa[i]).take(ar.len()));
        ys.extend(ar);
        let bo = it.boolean();
        cb.extend(std::iter::repeat(sel[i].bcast()).take(bo.len()));
        vb.extend(bo);
    }
    let pa = m.mul(&xs, &ys);
    let pb = m.and(&cb, &vb);
    let (na, nb) = (s + 1, items[0].boolean().len());
    let mut ar = vec![A::public(0); na];
    let mut bo = vec![B::public(0); nb];
    for i in 0..items.len() {
        for k in 0..na {
            ar[k] = ar[k].add(pa[i * na + k]);
        }
        for k in 0..nb {
            bo[k] = bo[k].xor(pb[i * nb + k]);
        }
    }
    SItem::from_parts(s, &ar, &bo)
}

/// Powers x^1 .. x^n of shared values (log depth).
fn powers(m: &mut Mpc, x: A, n: usize) -> Vec<A> {
    let mut p = vec![A::public(1), x];
    let mut have = 1;
    while have < n {
        let take = have.min(n - have);
        let xs: Vec<A> = (0..take).map(|_| p[have]).collect();
        let ys: Vec<A> = (1..=take).map(|i| p[i]).collect();
        let r = m.mul(&xs, &ys);
        p.extend(r);
        have += take;
    }
    p.truncate(n + 1);
    p
}

/// Kill test: zero iff the tag x is among the marks whose power sums are ps
/// (Newton's identities, then P(x) = sum_k (-1)^k e_k x^(t-k)).
fn mark_poly(m: &mut Mpc, ps: &[A], x: A) -> A {
    let t = ps.len();
    let mut e = vec![A::public(1)];
    for k in 1..=t {
        // k e_k = sum_{i=1..k} (-1)^(i-1) e_{k-i} p_i
        let xs: Vec<A> = (1..k).map(|i| e[k - i]).collect();
        let ys: Vec<A> = (1..k).map(|i| ps[i - 1]).collect();
        let pr = if xs.is_empty() { vec![] } else { m.mul(&xs, &ys) };
        let mut sum = if (k - 1) % 2 == 0 { ps[k - 1] } else { ps[k - 1].neg() };
        for (i, v) in (1..k).zip(pr) {
            sum = if (i - 1) % 2 == 0 { sum.add(v) } else { sum.sub(v) };
        }
        e.push(sum.mul_c(fp::inv(k as u64)));
    }
    let xp = powers(m, x, t);
    let xs: Vec<A> = (1..t).map(|k| e[k]).collect();
    let ys: Vec<A> = (1..t).map(|k| xp[t - k]).collect();
    let pr = m.mul(&xs, &ys);
    let mut poly = xp[t];
    for (k, v) in (1..t).zip(pr) {
        poly = if k % 2 == 0 { poly.add(v) } else { poly.sub(v) };
    }
    if t % 2 == 0 { poly.add(e[t]) } else { poly.sub(e[t]) }
}

/// Measured cost of one operation or merge.
#[derive(Clone, Debug, Default)]
pub struct Cost {
    pub rounds: u32,
    pub st: Stats,
    /// compute of both servers (and the dealer) for the 2PC, seconds
    pub mpc_s: f64,
    /// both servers' full-domain evaluation of the s kill DPFs, seconds
    pub dpf_s: f64,
    /// owner upload: item shares and kill DPF keys, bytes
    pub owner_bytes: u64,
}

pub struct SharedTable {
    pub cfg: WCfg,
    pub m: Mpc,
    pub bk: Vec<SItem>,
    /// marks[party][(j * mu + p) * t + k]: that party's share of the (k+1)-th
    /// power sum of field j of bucket p (field-major, so that a kill DPF for
    /// field j writes one contiguous array)
    pub marks: [Vec<u64>; 2],
    pub stash: Vec<SItem>,
    pub ring: Vec<SItem>,
    pub prg: dpf::Prg,
    pub ops: usize,
    pub ring_overflow: u64,
    pub stash_overflow: u64,
}

impl SharedTable {
    /// Share a plaintext table (setup).
    pub fn from_ref(r: &RefTable, seed: u64) -> Self {
        let cfg = r.cfg.clone();
        let mut m = Mpc::new(seed);
        let w = cfg.words();
        let bk = r.bk.iter().map(|p| SItem::share(&mut m, p, w)).collect();
        let (s, t) = (cfg.s, cfg.t);
        let mut marks = [vec![0u64; cfg.mu * s * t], vec![0u64; cfg.mu * s * t]];
        for (f, ms) in r.marks.iter().enumerate() {
            let (p, j) = (f / s, f % s);
            let f = j * cfg.mu + p;
            for k in 0..t {
                let v = ms.iter().fold(0u64, |acc, &h| fp::add(acc, fp::pow(h, k as u64 + 1)));
                if v != 0 {
                    let sh = m.share_a(v);
                    marks[0][f * t + k] = sh.s[0];
                    marks[1][f * t + k] = sh.s[1];
                }
            }
        }
        let stash = r.stash.iter().map(|p| SItem::share(&mut m, p, w)).collect();
        let ring = r.ring.iter().map(|p| SItem::share(&mut m, p, w)).collect();
        SharedTable { cfg, m, bk, marks, stash, ring, prg: dpf::Prg::new(), ops: r.ops, ring_overflow: 0, stash_overflow: 0 }
    }

    fn kill(&mut self, kill: &Option<(Vec<u64>, u64)>, krng: &mut StdRng, cost: &mut Cost) {
        let (s, t, mu) = (self.cfg.s, self.cfg.t, self.cfg.mu);
        let nbits = self.cfg.nbits();
        // owner: s DPF key pairs (real, or zero at random points) and shares of the tag
        let (alphas, h): (Vec<u64>, u64) = match kill {
            Some((cand, h)) => (cand.clone(), *h),
            None => ((0..s).map(|_| krng.gen_range(0..mu as u64)).collect(), fp::red(krng.r#gen::<u64>()) | 1),
        };
        let beta: Vec<u64> = if kill.is_some() { (1..=t as u64).map(|k| fp::pow(h, k)).collect() } else { vec![0; t] };
        let td = Instant::now();
        // each party adds its DPF outputs into its own shares of field j
        let keys: Vec<_> = (0..s)
            .map(|j| dpf::keygen_fp(&self.prg, alphas[j], &beta, nbits, krng))
            .collect();
        cost.owner_bytes += 2 * s as u64 * (16 + 1 + 18 * nbits as u64 + 8 * t as u64);
        crate::marks::apply(&self.prg, &keys, &mut self.marks, mu, t);
        cost.dpf_s += td.elapsed().as_secs_f64();
        let hs = self.m.share_a(h);
        cost.owner_bytes += 16;
        let n = self.stash.len() + self.ring.len();
        if n == 0 {
            return;
        }
        let diffs: Vec<A> = self.stash.iter().chain(self.ring.iter()).map(|e| e.tag.sub(hs)).collect();
        let z = self.m.is_zero(&diffs);
        let reals: Vec<B> = self.stash.iter().chain(self.ring.iter()).map(|e| e.real).collect();
        let hit = self.m.and(&z, &reals);
        for (e, hb) in self.stash.iter_mut().chain(self.ring.iter_mut()).zip(hit) {
            e.real = e.real.xor(hb);
        }
    }

    /// Visit bucket p (revealed at round dp): kill test of the occupant, clear
    /// the bucket's marks, set the source of its record on the first visit,
    /// and place a real token there (the occupant becomes the token).
    fn visit_place(&mut self, tk: &mut SItem, p: usize, dp: u32, first_seen: &mut HashMap<usize, usize>, dset: &mut Vec<usize>, src_base: usize) {
        let cf = &self.cfg;
        let s = cf.s;
        let mut bp = self.bk[p].at(dp);
        let curs: Vec<B> = (0..s).map(|j| bp.cur.bit(j as u32)).collect();
        let ca = self.m.b2a(&curs);
        let (mut xs, mut ys) = (Vec::new(), Vec::new());
        for kk in 0..cf.t {
            for j in 0..s {
                xs.push(ca[j]);
                let f = (j * cf.mu + p) * cf.t + kk;
                ys.push(A { s: [self.marks[0][f], self.marks[1][f]], d: dp });
            }
        }
        let pr = self.m.mul(&xs, &ys);
        let t = cf.t;
        let ps: Vec<A> = (0..t).map(|kk| pr[kk * s..(kk + 1) * s].iter().fold(A::public(0), |acc, v| acc.add(*v))).collect();
        let poly = mark_poly(&mut self.m, &ps, bp.tag);
        let z = self.m.is_zero(&[poly]);
        let killed = self.m.and(&[bp.real], &z)[0];
        bp.real = bp.real.xor(killed);
        let mu = self.cfg.mu;
        for j in 0..s {
            for f in (j * mu + p) * t..(j * mu + p + 1) * t {
                self.marks[0][f] = 0;
                self.marks[1][f] = 0;
            }
        }
        if !first_seen.contains_key(&p) {
            first_seen.insert(p, dset.len());
            dset.push(p);
            bp.set_src(src_base + dset.len() - 1);
        }
        let b = tk.real;
        let r = mux_items(&mut self.m, &[b, b], &[&*tk, &bp], &[&bp, &*tk]);
        let mut it = r.into_iter();
        self.bk[p] = it.next().unwrap();
        *tk = it.next().unwrap();
    }

    /// If ev: put the token into the first free stash slot (ovf if none).
    fn stash_put(&mut self, ev: B, tk: &mut SItem, ovf: &mut B) {
        let sg = self.cfg.sigma;
        let mut word = B::public(0);
        for (i, z) in self.stash.iter().enumerate() {
            word = word.xor(z.real.xor_c(1).and_c(1).shl(i as u32));
        }
        let (first, any) = self.m.first_set(&[word], sg as u32);
        let sel: Vec<B> = (0..sg).map(|i| first[0].bit(i as u32)).collect();
        let es = vec![ev; sg];
        let wr = self.m.and(&sel, &es);
        let xs: Vec<&SItem> = vec![&*tk; sg];
        let ys: Vec<&SItem> = self.stash.iter().collect();
        let next = mux_items(&mut self.m, &wr, &xs, &ys);
        // At most one slot changes. XORing the old and new sources into
        // the token returns the displaced dummy without opening a slot.
        for (old, new) in self.stash.iter().zip(&next) {
            for (i, src) in tk.src.iter_mut().enumerate() {
                *src = src.xor(old.src[i]).xor(new.src[i]);
            }
        }
        self.stash = next;
        let o = self.m.and(&[ev], &[any[0].xor_c(1)]);
        *ovf = self.m.or(&[*ovf], &o)[0];
    }

    /// One operation. Returns the public outcome, the shared destination
    /// sources (for the record shuffle) and the measured cost.
    pub fn op(&mut self, inp: &OpIn, c: &Coins, krng: &mut StdRng) -> (OpOut, Vec<Vec<B>>, Cost) {
        let cf = self.cfg.clone();
        let (s, a, w) = (cf.s, cf.alpha, cf.words());
        let smask = cf.smask();
        let mut cost = Cost::default();
        self.m.start();
        let st0 = self.m.st.clone();
        let t0 = Instant::now();
        let dpf_before = cost.dpf_s;
        if inp.no_kill_slot {
            assert!(inp.kill.is_none(), "a kill needs an operation with a kill slot");
        } else {
            self.kill(&inp.kill, krng, &mut cost);
        }
        let dpf_time = cost.dpf_s - dpf_before;

        for (i, e) in self.stash.iter_mut().enumerate() {
            e.set_src(a + 1 + i);
        }
        let mut ring: Vec<SItem> = (0..cf.r).map(|k| SItem::share(&mut self.m, &PItem::dummy(s, a + 1 + cf.sigma + k), w)).collect();

        // productive padding: the first movable stash item in the public order,
        // and its fresh-state selection for every step (both fixed for the op)
        let mut px: Option<(SItem, Vec<B>, Vec<B>)> = None; // item, sel bits, per-step one-hot e
        if cf.productive {
            let frees: Vec<B> = self.stash.iter().map(|e| e.used.not().and_c(smask)).collect();
            let (_, anyf) = self.m.first_set(&frees, s as u32);
            let reals: Vec<B> = self.stash.iter().map(|e| e.real).collect();
            let mov = self.m.and(&anyf, &reals);
            let mut word = B::public(0);
            for (q, &i) in c.stash_order.iter().enumerate() {
                word = word.xor(mov[i].and_c(1).shl(q as u32));
            }
            let (first, _) = self.m.first_set(&[word], cf.sigma as u32);
            let mut sel = vec![B::public(0); cf.sigma];
            for (q, &i) in c.stash_order.iter().enumerate() {
                sel[i] = first[0].bit(q as u32);
            }
            let x = select_items(&mut self.m, &sel, &self.stash);
            let fx = x.used.not().and_c(smask);
            let perm: Vec<B> = c.step_order.iter().map(|o| fx.permute_bits(o)).collect();
            let (fs, _) = self.m.first_set(&perm, s as u32);
            let es: Vec<B> = fs.iter().zip(&c.step_order).map(|(f, o)| f.unpermute_bits(o)).collect();
            px = Some((x, sel, es));
        }

        let mut tk = match &inp.insert {
            Some((cand, tag)) => SItem::share(&mut self.m, &PItem::new(cand.clone(), *tag, a), w),
            None => SItem::share(&mut self.m, &PItem::dummy(s, a), w),
        };
        cost.owner_bytes += 16 * (s as u64 + 1) + 16 * 3;
        let mut pw = B::public(0);
        let mut cnt = B::public(1);
        let mut ovf = B::public(0);
        let mut out = OpOut::default();
        let mut first_seen: HashMap<usize, usize> = HashMap::new();

        // leftover: write the token into the next ring slot if ev
        let leftover = |m: &mut Mpc, ev: B, tk: &SItem, ring: &mut Vec<SItem>, cnt: &mut B, ovf: &mut B| {
            let ws: Vec<B> = (0..cf.r).map(|k| cnt.bit(k as u32)).collect();
            let evs: Vec<B> = vec![ev; cf.r];
            let wk = m.and(&evs, &ws);
            let xs: Vec<&SItem> = vec![tk; cf.r];
            let ys: Vec<&SItem> = ring.iter().collect();
            let nr = mux_items(m, &wk, &xs, &ys);
            *ring = nr;
            let o = m.and(&[ev], &[cnt.bit(cf.r as u32)]);
            *ovf = m.or(&[*ovf], &o)[0];
            *cnt = m.mux_b(&[ev], &[cnt.shl(1)], &[*cnt])[0];
        };

        for k in 0..a {
            let order = &c.step_order[k];
            // exhaustion, and the fresh-state choice for the current token
            let free = tk.used.not().and_c(smask).permute_bits(order);
            let (fsel, anyf) = self.m.first_set(&[free], s as u32);
            let e_tok = fsel[0].unpermute_bits(order);
            let ev = self.m.and(&[tk.real], &[anyf[0].xor_c(1)])[0];
            leftover(&mut self.m, ev, &tk, &mut ring, &mut cnt, &mut ovf);
            tk.real = tk.real.xor(ev);
            let mut e = e_tok;
            if let Some((x, _, es)) = &px {
                let nr = tk.real.xor_c(1);
                let np = pw.xor_c(1);
                let a1 = self.m.and(&[nr], &[np])[0];
                let want = self.m.and(&[a1], &[x.real])[0];
                tk = mux_items(&mut self.m, &[want], &[x], &[&tk]).remove(0);
                e = self.m.mux_b(&[want], &[es[k]], &[e])[0];
                pw = pw.xor(want);
            }
            // position
            let ebits: Vec<B> = (0..s).map(|j| e.bit(j as u32)).collect();
            let mut ea = self.m.b2a(&ebits);
            let ra = self.m.b2a(&[tk.real]);
            let pr = self.m.mul(&ea, &tk.cand);
            let mut pc = A::public(0);
            for v in pr {
                pc = pc.add(v);
            }
            let pad = self.m.share_a(c.pad[k]);
            let pos = self.m.mux_a(&ra, &[pc], &[pad])[0];
            tk.used = tk.used.xor(e);
            tk.cur = e;
            ea.clear();
            let (pv, dp) = self.m.open_a(&[pos]);
            let p = pv[0] as usize;
            assert!(p < cf.mu, "revealed position out of range");
            out.revealed.push(p);
            self.visit_place(&mut tk, p, dp, &mut first_seen, &mut out.dset, 0);
        }
        let ev = tk.real;
        leftover(&mut self.m, ev, &tk, &mut ring, &mut cnt, &mut ovf);
        if let Some((_, sel, _)) = &px {
            let pws = vec![pw; cf.sigma];
            let rm = self.m.and(sel, &pws);
            for (e, r) in self.stash.iter_mut().zip(rm) {
                e.real = e.real.xor(r);
            }
        }
        let (o, _) = self.m.open_b(&[ovf]);
        out.ring_overflow = o[0] & 1 == 1;
        if out.ring_overflow {
            self.ring_overflow += 1;
        }
        let dest: Vec<Vec<B>> = out.dset.iter().map(|&p| self.bk[p].src.clone()).chain(ring.iter().map(|e| e.src.clone())).collect();
        self.ring.extend(ring);
        self.ops += 1;
        cost.rounds = self.m.rounds();
        cost.st = self.m.st.minus(&st0);
        cost.mpc_s = t0.elapsed().as_secs_f64() - dpf_time;
        cost.dpf_s = dpf_time;
        (out, dest, cost)
    }

    /// Merge the ring into the stash and run the productive walks (see
    /// `RefTable::merge`). Returns the public outcome, the shared sources of
    /// the stash slots and then of the revealed buckets, and the cost.
    pub fn merge(&mut self, c: &MergeCoins) -> (MergeOut, Vec<Vec<B>>, Cost) {
        let cf = self.cfg.clone();
        let (sg, s, w) = (cf.sigma, cf.s, cf.words());
        let smask = cf.smask();
        let mut cost = Cost::default();
        self.m.start();
        let st0 = self.m.st.clone();
        let t0 = Instant::now();
        for (i, e) in self.stash.iter_mut().enumerate() {
            e.set_src(i);
        }
        let ring = std::mem::take(&mut self.ring);
        let base = sg + ring.len();
        let mut ovf = B::public(0);
        let mut tk = SItem::share(&mut self.m, &PItem::dummy(s, 0), w);
        for (k, mut e) in ring.into_iter().enumerate() {
            e.set_src(sg + k);
            let ev = e.real;
            self.stash_put(ev, &mut e, &mut ovf);
            tk.src = e.src;
        }
        let mut out = MergeOut::default();
        let mut first_seen: HashMap<usize, usize> = HashMap::new();
        for k in 0..cf.merge_steps() {
            let order = &c.step_order[k];
            let free = tk.used.not().and_c(smask).permute_bits(order);
            let (fsel, anyf) = self.m.first_set(&[free], s as u32);
            let e_tok = fsel[0].unpermute_bits(order);
            let ev = self.m.and(&[tk.real], &[anyf[0].xor_c(1)])[0];
            self.stash_put(ev, &mut tk, &mut ovf);
            tk.real = tk.real.xor(ev);
            // the first movable stash item in this step's order
            let frees: Vec<B> = self.stash.iter().map(|e| e.used.not().and_c(smask)).collect();
            let (_, anys) = self.m.first_set(&frees, s as u32);
            let reals: Vec<B> = self.stash.iter().map(|e| e.real).collect();
            let mov = self.m.and(&anys, &reals);
            let mut word = B::public(0);
            for (q, &i) in c.stash_order[k].iter().enumerate() {
                word = word.xor(mov[i].and_c(1).shl(q as u32));
            }
            let (first, _) = self.m.first_set(&[word], sg as u32);
            let mut sel = vec![B::public(0); sg];
            for (q, &i) in c.stash_order[k].iter().enumerate() {
                sel[i] = first[0].bit(q as u32);
            }
            let x = select_items(&mut self.m, &sel, &self.stash);
            let fx = x.used.not().and_c(smask).permute_bits(order);
            let (fxs, _) = self.m.first_set(&[fx], s as u32);
            let ex = fxs[0].unpermute_bits(order);
            let want = self.m.and(&[tk.real.xor_c(1)], &[x.real])[0];
            let spare = tk.src.clone();
            tk = mux_items(&mut self.m, &[want], &[&x], &[&tk]).remove(0);
            let e = self.m.mux_b(&[want], &[ex], &[e_tok])[0];
            let wants = vec![want; sg];
            let rm = self.m.and(&sel, &wants);
            for (z, r) in self.stash.iter_mut().zip(rm) {
                z.real = z.real.xor(r);
                // Move the unused source into the vacated slot. Merely
                // clearing its live bit would route one ciphertext twice.
                z.src = self.m.mux_b(&vec![r; w], &spare, &z.src);
            }
            // position
            let ebits: Vec<B> = (0..s).map(|j| e.bit(j as u32)).collect();
            let ea = self.m.b2a(&ebits);
            let ra = self.m.b2a(&[tk.real]);
            let pr = self.m.mul(&ea, &tk.cand);
            let pc = pr.into_iter().fold(A::public(0), |acc, v| acc.add(v));
            let pad = self.m.share_a(c.pad[k]);
            let pos = self.m.mux_a(&ra, &[pc], &[pad])[0];
            tk.used = tk.used.xor(e);
            tk.cur = e;
            let (pv, dp) = self.m.open_a(&[pos]);
            let p = pv[0] as usize;
            assert!(p < cf.mu, "revealed position out of range");
            out.revealed.push(p);
            self.visit_place(&mut tk, p, dp, &mut first_seen, &mut out.dset, base);
        }
        let ev = tk.real;
        self.stash_put(ev, &mut tk, &mut ovf);
        let (o, _) = self.m.open_b(&[ovf]);
        if o[0] & 1 == 1 {
            self.stash_overflow += 1;
        }
        let dest: Vec<Vec<B>> = self.stash.iter().map(|e| e.src.clone()).chain(out.dset.iter().map(|&p| self.bk[p].src.clone())).collect();
        cost.rounds = self.m.rounds();
        cost.st = self.m.st.minus(&st0);
        cost.mpc_s = t0.elapsed().as_secs_f64();
        (out, dest, cost)
    }

    /// Compare with the reference: every bucket in `check` (or all), the
    /// stash, the ring, and the marks of those buckets.
    pub fn check_against(&self, r: &RefTable, check: Option<&[usize]>) -> Result<(), String> {
        let (s, t) = (self.cfg.s, self.cfg.t);
        let all: Vec<usize>;
        let ps: &[usize] = match check {
            Some(v) => v,
            None => {
                all = (0..self.cfg.mu).collect();
                &all
            }
        };
        for &p in ps {
            let got = self.bk[p].open();
            if !got.same_live(&r.bk[p]) {
                return Err(format!("bucket {p}: shared {got:?} reference {:?}", r.bk[p]));
            }
            for j in 0..s {
                for k in 0..t {
                    let f = (j * self.cfg.mu + p) * t + k;
                    let v = fp::add(self.marks[0][f], self.marks[1][f]);
                    let want = r.marks[p * s + j].iter().fold(0u64, |acc, &h| fp::add(acc, fp::pow(h, k as u64 + 1)));
                    if v != want {
                        return Err(format!("marks of bucket {p} field {j} power {k}"));
                    }
                }
            }
        }
        for (i, (x, y)) in self.stash.iter().zip(&r.stash).enumerate() {
            if !x.open().same_live(y) {
                return Err(format!("stash slot {i}: shared {:?} reference {y:?}", x.open()));
            }
        }
        if self.ring.len() != r.ring.len() {
            return Err("ring length".into());
        }
        for (i, (x, y)) in self.ring.iter().zip(&r.ring).enumerate() {
            if !x.open().same_live(y) {
                return Err(format!("ring entry {i}: shared {:?} reference {y:?}", x.open()));
            }
        }
        Ok(())
    }
}

/// Owner-side inputs for a new item: s uniform candidate positions and a
/// nonzero tag (in the protocol both are PRF outputs of the item's key).
pub fn random_item(cfg: &WCfg, rng: &mut StdRng) -> (Vec<u64>, u64) {
    let cand = (0..cfg.s).map(|_| rng.gen_range(0..cfg.mu as u64)).collect();
    let tag = fp::red(rng.r#gen::<u64>()).max(1);
    (cand, tag)
}
