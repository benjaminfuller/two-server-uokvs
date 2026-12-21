//! Applying a walk to the replicated records: the two-pass shuffle.
//!
//! A record is L Ristretto points c_i = m_i + sigma G_i (the DDH half of the
//! R2 refresh: the public generators G_i make it a seed-homomorphic PRG) plus
//! a KEM of sigma. A server refreshes a record without any key by adding
//! delta G_i to every point and updating the KEM homomorphically to
//! sigma + delta.
//!
//! PLACEHOLDER: the KEM is a class-group encryption in the design and is not
//! implemented. Here `Record::kem` holds sigma in the clear, so that the tests
//! can decrypt every record; its cost is not measured. Everything else (the
//! L fixed-base multiplications per refresh, the shuffle, the permutation
//! reveal) is real.
//!
//! One application: the walk gives, for every destination (each distinct
//! bucket it revealed, then each ring slot), a secret one-hot over the
//! sources (the old records of those buckets, the new item's record, the
//! stash records, dummy records for empty ring slots). Server 0 permutes the
//! source list with its secret pi_0 and refreshes every record, then server 1
//! does the same with pi_1. A permutation correlation from the dealer turns the
//! shared one-hot rows into shares of the rows permuted by pi_0 and then pi_1,
//! which are opened: each row now names the position, in the doubly shuffled
//! list, of its destination's record. That position is uniform and
//! independent of the walk, because neither server knows the other's
//! permutation.

use crate::mpc::{Mpc, A, B};
use bench::fp;
use curve25519_dalek::ristretto::{RistrettoBasepointTable, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use crate::walk::{OpOut, RefTable, WCfg};
use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
use std::collections::HashMap;
use std::time::Instant;

#[derive(Clone)]
pub struct Record {
    /// PLACEHOLDER for the class-group KEM of sigma: sigma in the clear
    pub kem: Scalar,
    pub c: Vec<RistrettoPoint>,
}

pub struct Gens {
    pub tables: Vec<RistrettoBasepointTable>,
}

impl Gens {
    pub fn new(l: usize) -> Self {
        let mut rng = StdRng::seed_from_u64(0x9e37);
        Gens { tables: (0..l).map(|_| RistrettoBasepointTable::create(&RistrettoPoint::random(&mut rng))).collect() }
    }
    pub fn l(&self) -> usize {
        self.tables.len()
    }
}

/// The plaintext points of an item (a stand-in for its value): derived from
/// its tag, so that a test can recognize which item a record holds.
pub fn content(tag: u64, l: usize) -> Vec<RistrettoPoint> {
    (0..l)
        .map(|i| {
            let mut u = [0u8; 64];
            u[..8].copy_from_slice(&tag.to_le_bytes());
            u[8..16].copy_from_slice(&(i as u64).to_le_bytes());
            u[16] = 0xa5;
            RistrettoPoint::from_uniform_bytes(&u)
        })
        .collect()
}

pub fn encrypt(g: &Gens, m: &[RistrettoPoint], rng: &mut StdRng) -> Record {
    let sigma = Scalar::random(rng);
    Record { kem: sigma, c: m.iter().zip(&g.tables).map(|(mi, t)| mi + t * &sigma).collect() }
}

/// Key-free refresh: sigma -> sigma + delta.
pub fn refresh(g: &Gens, r: &mut Record, rng: &mut StdRng) {
    let delta = Scalar::random(rng);
    for (ci, t) in r.c.iter_mut().zip(&g.tables) {
        *ci += t * &delta;
    }
    r.kem += delta;
}

/// What a reader does after fetching a record (with the KEM opened).
pub fn decrypt(g: &Gens, r: &Record) -> Vec<RistrettoPoint> {
    r.c.iter().zip(&g.tables).map(|(ci, t)| ci - t * &r.kem).collect()
}

#[derive(Clone, Debug, Default)]
pub struct ApplyCost {
    pub sources: usize,
    pub dests: usize,
    /// record refreshes, both servers together
    pub refreshes: usize,
    /// record bytes sent between the servers
    pub record_bytes: u64,
    /// one-hot rows: conversion, two permutation passes and the opening
    pub ctl_bytes: u64,
    pub rounds: u32,
    pub refresh_s: f64,
    pub other_s: f64,
}

/// Shares of v permuted by `perm` (held by `holder`), from a dealer
/// permutation correlation: the other party sends v_other - a; the holder
/// computes perm(v_holder + that) + (perm(a) - b); the other's new share is b.
fn perm_pass(m: &mut Mpc, rows: &[Vec<A>], perm: &[usize], holder: usize, cost: &mut ApplyCost) -> Vec<Vec<A>> {
    let n = perm.len();
    let other = 1 - holder;
    rows.iter()
        .map(|v| {
            let a: Vec<u64> = (0..n).map(|_| m.zero_a().s[0]).collect();
            let b: Vec<u64> = (0..n).map(|_| m.zero_a().s[0]).collect();
            let d = v.iter().map(|x| x.d).max().unwrap_or(0);
            let mut out = vec![A::public(0); n];
            for i in 0..n {
                let z = fp::sub(v[i].s[other], a[i]);
                let hv = fp::add(v[i].s[holder], z);
                let pi = perm[i];
                let mut sh = [0u64; 2];
                sh[holder] = fp::sub(fp::add(hv, a[i]), b[pi]);
                sh[other] = b[pi];
                out[pi].s = sh;
            }
            cost.ctl_bytes += 8 * n as u64;
            // one message: outputs are available one round after the row
            let dd = m.after(d);
            out.iter_mut().for_each(|x| x.d = dd);
            out
        })
        .collect()
}

/// Apply one walk (or ring merge) to the records: `sources[i]` is the record
/// of source `cols[i]` (an index of the walk's source layout), `dest` the
/// shared one-hot source of each destination over that layout. Returns the
/// records of the destinations, in order.
pub fn apply(m: &mut Mpc, g: &Gens, sources: Vec<Record>, cols: &[usize], dest: &[Vec<B>], rng: &mut StdRng) -> (Vec<Record>, ApplyCost) {
    assert_eq!(sources.len(), cols.len());
    let n = sources.len();
    let (p0,p1,tau,mut cost)=routing(m,cols,dest,rng);
    // records: server 0 permutes and refreshes, then server 1
    let tr = Instant::now();
    let mut list = sources;
    for perm in [&p0, &p1] {
        let mut next: Vec<Option<Record>> = vec![None; n];
        for (i, mut r) in list.into_iter().enumerate() {
            refresh(g, &mut r, rng);
            next[perm[i]] = Some(r);
        }
        list = next.into_iter().map(|r| r.unwrap()).collect();
        cost.refreshes += n;
        cost.record_bytes += (n * g.l() * 32) as u64;
    }
    cost.refresh_s = tr.elapsed().as_secs_f64();
    let out = tau.iter().map(|&j| list[j].clone()).collect();
    (out, cost)
}

/// Control plane shared by the original benchmark and the serialized record evaluator.
pub(crate) fn routing(m:&mut Mpc, cols:&[usize], dest:&[Vec<B>], rng:&mut StdRng)
    -> (Vec<usize>,Vec<usize>,Vec<usize>,ApplyCost) {
    let n = cols.len();
    let mut cost = ApplyCost { sources: n, dests: dest.len(), ..Default::default() };
    m.start();
    let st0 = m.st.clone();
    let t0 = Instant::now();
    // one-hot rows as additive 0/1
    let mut bits = Vec::with_capacity(dest.len() * n);
    for row in dest {
        for &c in cols {
            bits.push(row[c / 64].bit((c % 64) as u32));
        }
    }
    let flat = m.b2a(&bits);
    let rows: Vec<Vec<A>> = flat.chunks(n).map(|c| c.to_vec()).collect();
    let mut p0: Vec<usize> = (0..n).collect();
    p0.shuffle(rng);
    let mut p1: Vec<usize> = (0..n).collect();
    p1.shuffle(rng);
    let rows = perm_pass(m, &rows, &p0, 0, &mut cost);
    let rows = perm_pass(m, &rows, &p1, 1, &mut cost);
    let flat: Vec<A> = rows.concat();
    let (open, _) = m.open_a(&flat);
    let tau: Vec<usize> = open
        .chunks(n)
        .map(|r| {
            let ones: Vec<usize> = (0..n).filter(|&i| r[i] == 1).collect();
            assert!(ones.len() == 1 && r.iter().all(|&v| v <= 1), "opened row is not one-hot");
            ones[0]
        })
        .collect();
    cost.other_s += t0.elapsed().as_secs_f64();
    let st = m.st.minus(&st0);
    cost.ctl_bytes += st.bytes;
    // the two record transfers run alongside the control rounds
    cost.rounds = m.rounds().max(2);
    (p0,p1,tau,cost)
}

/// The replicated records (identical at both servers): buckets (created on
/// first use), the visible stash, and the landing ring since the last merge.
pub struct Records {
    pub g: Gens,
    pub bk: HashMap<usize, Record>,
    pub stash: Vec<Record>,
    pub ring: Vec<Record>,
    rng: StdRng,
}

pub fn dummy_record(g: &Gens, rng: &mut StdRng) -> Record {
    let tag: u64 = rng.r#gen::<u64>() | (1 << 63);
    encrypt(g, &content(tag, g.l()), rng)
}

impl Records {
    pub fn new(l: usize, sigma: usize, seed: u64) -> Self {
        let g = Gens::new(l);
        let mut rng = StdRng::seed_from_u64(seed);
        let stash = (0..sigma).map(|_| dummy_record(&g, &mut rng)).collect();
        Records { g, bk: HashMap::new(), stash, ring: Vec::new(), rng }
    }

    /// Records matching a plaintext table (setup): live items hold their
    /// content, everything else a dummy.
    pub fn from_ref(r: &RefTable, l: usize, seed: u64) -> Self {
        let mut rec = Records::new(l, r.cfg.sigma, seed);
        let mut rng = StdRng::seed_from_u64(seed ^ 0x5eed);
        for (p, it) in r.bk.iter().enumerate() {
            if it.real {
                let e = encrypt(&rec.g, &content(it.tag, l), &mut rng);
                rec.bk.insert(p, e);
            }
        }
        for (i, it) in r.stash.iter().enumerate() {
            if it.real {
                rec.stash[i] = encrypt(&rec.g, &content(it.tag, l), &mut rng);
            }
        }
        for it in &r.ring {
            let e = if it.real { encrypt(&rec.g, &content(it.tag, l), &mut rng) } else { dummy_record(&rec.g, &mut rng) };
            rec.ring.push(e);
        }
        rec
    }

    /// Give the record ring `n` entries (dummies), to match a table whose
    /// ring already holds entries (records created on first use).
    pub fn pad_ring(&mut self, n: usize) {
        while self.ring.len() < n {
            let r = dummy_record(&self.g, &mut self.rng);
            self.ring.push(r);
        }
    }

    pub fn new_item(&mut self, tag: u64) -> Record {
        let m = content(tag, self.g.l());
        encrypt(&self.g, &m, &mut self.rng)
    }

    fn bucket(&mut self, p: usize) -> Record {
        if !self.bk.contains_key(&p) {
            let r = dummy_record(&self.g, &mut self.rng);
            self.bk.insert(p, r);
        }
        self.bk[&p].clone()
    }

    /// Apply a walk: sources are the revealed buckets' records, the new item
    /// (`new_rec`, or a dummy), the stash (only with productive padding) and r
    /// dummies. With `check`, verify that every destination received exactly
    /// the content of its source.
    pub fn apply_op(&mut self, m: &mut Mpc, cfg: &WCfg, out: &OpOut, dest: &[Vec<B>], new_rec: Option<Record>, check: bool) -> ApplyCost {
        let a = cfg.alpha;
        let mut cols = Vec::new();
        let mut src = Vec::new();
        for (k, &p) in out.dset.iter().enumerate() {
            cols.push(k);
            src.push(self.bucket(p));
        }
        cols.push(a);
        src.push(new_rec.unwrap_or_else(|| dummy_record(&self.g, &mut self.rng)));
        if cfg.productive {
            for i in 0..cfg.sigma {
                cols.push(a + 1 + i);
                src.push(self.stash[i].clone());
            }
        }
        for k in 0..cfg.r {
            cols.push(a + 1 + cfg.sigma + k);
            src.push(dummy_record(&self.g, &mut self.rng));
        }
        let before: Vec<Vec<RistrettoPoint>> = if check { src.iter().map(|r| decrypt(&self.g, r)).collect() } else { vec![] };
        let mut rng = StdRng::seed_from_u64(self.rng.r#gen());
        let (recs, cost) = apply(m, &self.g, src, &cols, dest, &mut rng);
        if check {
            for (k, row) in dest.iter().enumerate() {
                let want = one_hot(row);
                let ci = cols.iter().position(|&c| c == want).expect("destination source is not among the record sources");
                assert!(decrypt(&self.g, &recs[k]) == before[ci], "destination {k} did not receive source {want}");
            }
        }
        let nd = out.dset.len();
        for (k, r) in recs.into_iter().enumerate() {
            if k < nd {
                self.bk.insert(out.dset[k], r);
            } else {
                self.ring.push(r);
            }
        }
        cost
    }

    /// Apply a ring merge: sources are the stash records, the ring's, then
    /// those of the buckets its productive walks revealed (`dset`);
    /// destinations are the stash slots, then those buckets.
    pub fn apply_merge(&mut self, m: &mut Mpc, dset: &[usize], dest: &[Vec<B>], check: bool) -> ApplyCost {
        let sg = self.stash.len();
        let mut src = std::mem::take(&mut self.stash);
        src.extend(std::mem::take(&mut self.ring));
        for &p in dset {
            let r = self.bucket(p);
            src.push(r);
        }
        let cols: Vec<usize> = (0..src.len()).collect();
        let before: Vec<Vec<RistrettoPoint>> = if check { src.iter().map(|r| decrypt(&self.g, r)).collect() } else { vec![] };
        let mut rng = StdRng::seed_from_u64(self.rng.r#gen());
        let (recs, cost) = apply(m, &self.g, src, &cols, dest, &mut rng);
        if check {
            for (k, row) in dest.iter().enumerate() {
                assert!(decrypt(&self.g, &recs[k]) == before[one_hot(row)], "merge destination {k} did not receive its source");
            }
        }
        let mut it = recs.into_iter();
        self.stash = it.by_ref().take(sg).collect();
        for (&p, r) in dset.iter().zip(it) {
            self.bk.insert(p, r);
        }
        cost
    }

    /// The record of bucket p holds content(tag) (for a live occupant).
    pub fn holds(&self, p: usize, tag: u64) -> bool {
        self.bk.get(&p).map(|r| decrypt(&self.g, r) == content(tag, self.g.l())).unwrap_or(false)
    }
    pub fn stash_holds(&self, i: usize, tag: u64) -> bool {
        decrypt(&self.g, &self.stash[i]) == content(tag, self.g.l())
    }
}

pub fn one_hot(w: &[B]) -> usize {
    let mut src = usize::MAX;
    for (i, b) in w.iter().enumerate() {
        let v = b.val();
        if v != 0 {
            assert!(v.count_ones() == 1 && src == usize::MAX, "not one-hot");
            src = i * 64 + v.trailing_zeros() as usize;
        }
    }
    src
}
