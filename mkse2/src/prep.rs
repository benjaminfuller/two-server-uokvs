//! Joint generation of the dealer's correlations by the two servers,
//! benchmarked on its own. The protocols keep their dealer; this module
//! measures what it would cost the two servers to produce the same
//! correlations themselves with standard OT-based preprocessing:
//!
//!  * 128 base OTs per direction (Chou-Orlandi over Ristretto), once;
//!  * IKNP OT extension (AES-CTR column PRGs, 128x128 bit transposes, and a
//!    tweakable correlation-robust hash from fixed-key AES);
//!  * F_p Beaver triples (p = 2^61 - 1): the two cross terms a0*b1 and a1*b0
//!    by Gilboa multiplication, 61 correlated OTs each with an 8-byte
//!    correction;
//!  * AND triples: the two cross terms from one random OT each, no correction;
//!  * daBits: one correlated OT for b0*b1 in F_p;
//!  * edaBits: 61 daBits, r = sum 2^k b_k (bits 0..60 of r; r = 2^61 - 1,
//!    which is 0 mod p, has probability 2^-61).
//!
//! Both parties run in one process, as in `mpc.rs`, so the measured time is
//! the two servers' compute together, single-threaded. Bytes are every
//! message in both directions. Rounds: the base OTs take 2 (once); after
//! that, every batch of correlations takes 2 (the extension matrices, then
//! the corrections), whatever its size, with both directions in parallel.
//! This is the semi-honest IKNP baseline; silent OT or PCGs would trade most
//! of the bytes for computation.

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
use bench::fp;
use curve25519_dalek::{ristretto::RistrettoPoint, scalar::Scalar};
use rand::{Rng, SeedableRng, rngs::StdRng};
use std::time::Instant;

type Block = GenericArray<u8, aes::cipher::consts::U16>;

/// Bits of a field element (p < 2^61).
const FB: usize = 61;
/// OTs per piece, to bound memory (2^20 OTs: 32 MB of q and t rows).
const PIECE: usize = 1 << 20;
/// Column-PRG blocks per segment (each block covers 128 OTs).
const SEG: usize = 512;

#[derive(Clone, Debug, Default)]
pub struct Cost {
    pub secs: f64,
    pub bytes: u64,
    pub ots: u64,
}

impl Cost {
    fn add(&mut self, o: &Cost) {
        self.secs += o.secs;
        self.bytes += o.bytes;
        self.ots += o.ots;
    }
}

// ---------------------------------------------------------------- primitives

#[inline]
fn blk(x: u128) -> Block {
    Block::from(x.to_le_bytes())
}
#[inline]
fn unblk(b: &Block) -> u128 {
    u128::from_le_bytes((*b).into())
}

/// In-place transpose of a 128x128 bit matrix: afterwards bit i of a[j] is
/// what bit j of a[i] was.
pub fn transpose(a: &mut [u128; 128]) {
    let mut j = 64usize;
    let mut m: u128 = (1u128 << 64) - 1;
    while j != 0 {
        let mut k = 0usize;
        while k < 128 {
            let t = ((a[k] >> j) ^ a[k + j]) & m;
            a[k] ^= t << j;
            a[k + j] ^= t;
            k = (k + j + 1) & !j;
        }
        j >>= 1;
        m ^= m << j;
    }
}

/// One AES-CTR stream per column, keyed by that column's base-OT seed.
struct ColPrg {
    aes: Vec<Aes128>,
    ctr: u64,
    buf: Vec<Block>,
}

impl ColPrg {
    fn new(seeds: &[u128]) -> Self {
        ColPrg { aes: seeds.iter().map(|s| Aes128::new(&blk(*s))).collect(), ctr: 0, buf: Vec::new() }
    }
    /// The next `nb` blocks of every column: out[i * nb + c].
    fn next(&mut self, nb: usize, out: &mut [u128]) {
        self.buf.resize(nb, Block::default());
        for (i, aes) in self.aes.iter().enumerate() {
            for c in 0..nb {
                self.buf[c] = blk((self.ctr + c as u64) as u128);
            }
            aes.encrypt_blocks(&mut self.buf);
            for c in 0..nb {
                out[i * nb + c] = unblk(&self.buf[c]);
            }
        }
        self.ctr += nb as u64;
    }
}

/// Tweakable correlation-robust hash H(i, x) = pi(pi(x) ^ i) ^ pi(x), with pi
/// fixed-key AES (Guo et al.).
struct Hash {
    pi: Aes128,
    buf: Vec<Block>,
    mid: Vec<u128>,
}

impl Hash {
    fn new() -> Self {
        Hash { pi: Aes128::new(&blk(0x5eed_0f_0a_e5)), buf: Vec::new(), mid: Vec::new() }
    }
    /// out[j] = H(base + j, xs[j] ^ (flip if any)).
    fn run(&mut self, xs: &[u128], flip: u128, base: u64, out: &mut Vec<u128>) {
        let n = xs.len();
        self.buf.clear();
        self.buf.extend(xs.iter().map(|&x| blk(x ^ flip)));
        self.pi.encrypt_blocks(&mut self.buf);
        self.mid.clear();
        self.mid.extend(self.buf.iter().map(unblk));
        for j in 0..n {
            self.buf[j] = blk(self.mid[j] ^ (base + j as u64) as u128);
        }
        self.pi.encrypt_blocks(&mut self.buf);
        out.clear();
        out.extend((0..n).map(|j| unblk(&self.buf[j]) ^ self.mid[j]));
    }
}

fn h128(p: &RistrettoPoint, i: usize) -> u128 {
    let mut h = blake3::Hasher::new();
    h.update(p.compress().as_bytes());
    h.update(&(i as u64).to_le_bytes());
    u128::from_le_bytes(h.finalize().as_bytes()[..16].try_into().unwrap())
}

/// 128 base OTs (Chou-Orlandi, semi-honest). The OT sender (the extension's
/// receiver) gets both seeds of every pair; the OT receiver (the extension's
/// sender) gets the seed selected by each bit of `delta`.
fn base_ots(delta: u128, rng: &mut StdRng) -> (Vec<(u128, u128)>, Vec<u128>, u64) {
    let y = Scalar::random(rng);
    let s = RistrettoPoint::mul_base(&y);
    let mut pairs = Vec::with_capacity(128);
    let mut chosen = Vec::with_capacity(128);
    for i in 0..128 {
        let x = Scalar::random(rng);
        let mut r = RistrettoPoint::mul_base(&x);
        if (delta >> i) & 1 == 1 {
            r += s;
        }
        chosen.push(h128(&(x * s), i));
        pairs.push((h128(&(y * r), i), h128(&(y * (r - s)), i)));
    }
    // S, then one point per OT
    (pairs, chosen, 32 + 128 * 32)
}

/// One direction of IKNP OT extension: `S` (the sender) holds `delta`; `R`
/// (the receiver) chooses. Both parties' state is here.
pub struct Ext {
    delta: u128,
    s_prg: ColPrg,
    r0: ColPrg,
    r1: ColPrg,
    hash: Hash,
    /// OTs produced so far (hash tweaks never repeat)
    idx: u64,
    g0: Vec<u128>,
    g1: Vec<u128>,
    gs: Vec<u128>,
}

impl Ext {
    pub fn setup(rng: &mut StdRng) -> (Ext, u64) {
        let delta: u128 = rng.r#gen();
        let (pairs, chosen, bytes) = base_ots(delta, rng);
        let k0: Vec<u128> = pairs.iter().map(|p| p.0).collect();
        let k1: Vec<u128> = pairs.iter().map(|p| p.1).collect();
        let e = Ext {
            delta,
            s_prg: ColPrg::new(&chosen),
            r0: ColPrg::new(&k0),
            r1: ColPrg::new(&k1),
            hash: Hash::new(),
            idx: 0,
            g0: vec![0; 128 * SEG],
            g1: vec![0; 128 * SEG],
            gs: vec![0; 128 * SEG],
        };
        (e, bytes)
    }

    /// Correlated OTs for the choice bits in `r` (bit b of r[c] is OT
    /// 128c + b): returns the sender's q and the receiver's t with
    /// t_j = q_j ^ r_j * delta. The receiver sends 16 bytes per OT.
    fn extend(&mut self, r: &[u128], q: &mut Vec<u128>, t: &mut Vec<u128>) -> u64 {
        let n = r.len();
        q.clear();
        t.clear();
        q.reserve(n * 128);
        t.reserve(n * 128);
        let mut s = 0;
        while s < n {
            let nb = SEG.min(n - s);
            self.r0.next(nb, &mut self.g0[..128 * nb]);
            self.r1.next(nb, &mut self.g1[..128 * nb]);
            self.s_prg.next(nb, &mut self.gs[..128 * nb]);
            for c in 0..nb {
                let rc = r[s + c];
                let mut tc = [0u128; 128];
                let mut qc = [0u128; 128];
                for i in 0..128 {
                    let ti = self.g0[i * nb + c];
                    // the receiver's message for column i
                    let ui = ti ^ self.g1[i * nb + c] ^ rc;
                    let d = 0u128.wrapping_sub((self.delta >> i) & 1);
                    qc[i] = self.gs[i * nb + c] ^ (ui & d);
                    tc[i] = ti;
                }
                transpose(&mut tc);
                transpose(&mut qc);
                t.extend_from_slice(&tc);
                q.extend_from_slice(&qc);
            }
            s += nb;
        }
        16 * 128 * n as u64
    }

    /// Correlated OTs with field messages: OT j adds a[j] to the parties'
    /// shares when choice bit j is set. Returns (sender shares, receiver
    /// shares) with s_j + r_j = choice_j * a_j mod p, and the bytes sent.
    fn cot_fp(&mut self, a: &[u64], choice: &[u128]) -> (Vec<u64>, Vec<u64>, u64) {
        let n = a.len();
        let (mut q, mut t) = (Vec::new(), Vec::new());
        let mut bytes = self.extend(choice, &mut q, &mut t);
        q.truncate(n);
        t.truncate(n);
        let (mut x0, mut x1, mut y) = (Vec::new(), Vec::new(), Vec::new());
        self.hash.run(&q, 0, self.idx, &mut x0);
        self.hash.run(&q, self.delta, self.idx, &mut x1);
        self.hash.run(&t, 0, self.idx, &mut y);
        self.idx += n as u64;
        let mut ss = Vec::with_capacity(n);
        let mut rs = Vec::with_capacity(n);
        for j in 0..n {
            let h0 = fp::red(x0[j] as u64);
            let h1 = fp::red(x1[j] as u64);
            // the sender's correction, 8 bytes
            let corr = fp::add(fp::sub(h0, h1), a[j]);
            let bit = (choice[j / 128] >> (j % 128)) & 1;
            let hy = fp::red(y[j] as u64);
            rs.push(if bit == 1 { fp::add(hy, corr) } else { hy });
            ss.push(fp::neg(h0));
        }
        bytes += 8 * n as u64;
        (ss, rs, bytes)
    }

    /// Random OTs with one-bit messages and random choices, packed 64 per
    /// word: (m0, m1, choice, chosen). No correction is sent.
    fn rot_bits(&mut self, words: usize, rng: &mut StdRng) -> ([Vec<u64>; 4], u64) {
        let n = words * 64;
        let choice: Vec<u128> = (0..n.div_ceil(128)).map(|_| rng.r#gen()).collect();
        let (mut q, mut t) = (Vec::new(), Vec::new());
        let bytes = self.extend(&choice, &mut q, &mut t);
        let (mut x0, mut x1, mut y) = (Vec::new(), Vec::new(), Vec::new());
        self.hash.run(&q[..n], 0, self.idx, &mut x0);
        self.hash.run(&q[..n], self.delta, self.idx, &mut x1);
        self.hash.run(&t[..n], 0, self.idx, &mut y);
        self.idx += n as u64;
        let pack = |v: &[u128]| -> Vec<u64> {
            v.chunks(64).map(|c| c.iter().enumerate().fold(0u64, |w, (b, &h)| w | ((h as u64 & 1) << b))).collect()
        };
        let r: Vec<u64> = choice.iter().flat_map(|&c| [c as u64, (c >> 64) as u64]).take(words).collect();
        ([pack(&x0), pack(&x1), r, pack(&y)], bytes)
    }
}

/// Both directions: `ab` has party 0 as sender, `ba` party 1.
pub struct Prep {
    pub ab: Ext,
    pub ba: Ext,
    pub setup: Cost,
    rng: StdRng,
}

/// Shares held by party 0 and party 1.
pub type Pair<T> = [Vec<T>; 2];

/// Choice bits: bit k of b[i] is OT FB*i + k.
fn bits_of(b: &[u64]) -> Vec<u128> {
    let n = b.len() * FB;
    let mut out = vec![0u128; n.div_ceil(128)];
    for (i, &v) in b.iter().enumerate() {
        for k in 0..FB {
            if (v >> k) & 1 == 1 {
                let j = i * FB + k;
                out[j / 128] |= 1 << (j % 128);
            }
        }
    }
    out
}

fn bitvec(bits: &[u64]) -> Vec<u128> {
    let mut out = vec![0u128; bits.len().div_ceil(128)];
    for (j, &b) in bits.iter().enumerate() {
        out[j / 128] |= ((b & 1) as u128) << (j % 128);
    }
    out
}

impl Prep {
    pub fn new(seed: u64) -> Prep {
        let mut rng = StdRng::seed_from_u64(seed);
        let t = Instant::now();
        let (ab, b1) = Ext::setup(&mut rng);
        let (ba, b2) = Ext::setup(&mut rng);
        let setup = Cost { secs: t.elapsed().as_secs_f64(), bytes: b1 + b2, ots: 256 };
        Prep { ab, ba, setup, rng }
    }

    fn rfp(&mut self, n: usize) -> Vec<u64> {
        (0..n).map(|_| fp::red(self.rng.r#gen::<u64>())).collect()
    }

    /// Gilboa: shares of x[i] * y[i], where `dir` holds x (as the OT sender)
    /// and the other party holds y.
    fn cross(e: &mut Ext, x: &[u64], y: &[u64]) -> (Vec<u64>, Vec<u64>, u64) {
        let a: Vec<u64> = x.iter().flat_map(|&v| (0..FB).map(move |k| fp::mul(v, 1u64 << k))).collect();
        let (ss, rs, bytes) = e.cot_fp(&a, &bits_of(y));
        let sum = |v: &[u64]| -> Vec<u64> { v.chunks(FB).map(|c| c.iter().fold(0, |s, &z| fp::add(s, z))).collect() };
        (sum(&ss), sum(&rs), bytes)
    }

    /// `n` Beaver triples in F_p: ([a], [b], [c]) with c = a b.
    pub fn fp_triples(&mut self, n: usize) -> ([Pair<u64>; 3], Cost) {
        let t0 = Instant::now();
        let mut out: [Pair<u64>; 3] = Default::default();
        let mut bytes = 0;
        let per = PIECE / FB;
        let mut done = 0;
        while done < n {
            let m = per.min(n - done);
            let (a0, b0, a1, b1) = (self.rfp(m), self.rfp(m), self.rfp(m), self.rfp(m));
            let (s01, r01, x) = Self::cross(&mut self.ab, &a0, &b1);
            let (s10, r10, y) = Self::cross(&mut self.ba, &a1, &b0);
            bytes += x + y;
            for i in 0..m {
                out[2][0].push(fp::add(fp::add(fp::mul(a0[i], b0[i]), s01[i]), r10[i]));
                out[2][1].push(fp::add(fp::add(fp::mul(a1[i], b1[i]), r01[i]), s10[i]));
            }
            out[0][0].extend(a0);
            out[0][1].extend(a1);
            out[1][0].extend(b0);
            out[1][1].extend(b1);
            done += m;
        }
        (out, Cost { secs: t0.elapsed().as_secs_f64(), bytes, ots: 2 * (n * FB) as u64 })
    }

    /// `words` AND triples of 64-bit words (64 bit triples each).
    pub fn and_triples(&mut self, words: usize) -> ([Pair<u64>; 3], Cost) {
        let t0 = Instant::now();
        let mut out: [Pair<u64>; 3] = Default::default();
        let mut bytes = 0;
        let per = PIECE / 64;
        let mut done = 0;
        while done < words {
            let m = per.min(words - done);
            // party 0 sends: a0 = m0 ^ m1, b1 = choice, a0 b1 = m0 ^ chosen
            let ([m0, m1, b1, v1], x) = self.ab.rot_bits(m, &mut self.rng);
            let ([n0, n1, b0, v0], y) = self.ba.rot_bits(m, &mut self.rng);
            bytes += x + y;
            for i in 0..m {
                let (a0, a1) = (m0[i] ^ m1[i], n0[i] ^ n1[i]);
                out[0][0].push(a0);
                out[0][1].push(a1);
                out[1][0].push(b0[i]);
                out[1][1].push(b1[i]);
                out[2][0].push((a0 & b0[i]) ^ m0[i] ^ v0[i]);
                out[2][1].push((a1 & b1[i]) ^ n0[i] ^ v1[i]);
            }
            done += m;
        }
        (out, Cost { secs: t0.elapsed().as_secs_f64(), bytes, ots: 2 * 64 * words as u64 })
    }

    /// `n` daBits: XOR shares (bit 0) and additive F_p shares of one random bit.
    pub fn dabits(&mut self, n: usize) -> ([Pair<u64>; 2], Cost) {
        let t0 = Instant::now();
        let mut out: [Pair<u64>; 2] = Default::default();
        let mut bytes = 0;
        let mut done = 0;
        while done < n {
            let m = PIECE.min(n - done);
            let b0: Vec<u64> = (0..m).map(|_| self.rng.r#gen::<u64>() & 1).collect();
            let b1: Vec<u64> = (0..m).map(|_| self.rng.r#gen::<u64>() & 1).collect();
            // shares of b0 b1: party 0 sends b0, party 1 chooses with b1
            let (s, r, x) = self.ab.cot_fp(&b0, &bitvec(&b1));
            bytes += x;
            for i in 0..m {
                // b0 ^ b1 = b0 + b1 - 2 b0 b1
                out[1][0].push(fp::sub(b0[i], fp::add(s[i], s[i])));
                out[1][1].push(fp::sub(b1[i], fp::add(r[i], r[i])));
            }
            out[0][0].extend(b0);
            out[0][1].extend(b1);
            done += m;
        }
        (out, Cost { secs: t0.elapsed().as_secs_f64(), bytes, ots: n as u64 })
    }

    /// `n` edaBits: additive F_p shares of r and XOR shares of its 61 bits.
    pub fn edabits(&mut self, n: usize) -> ([Pair<u64>; 2], Cost) {
        let ([bb, ba], cost) = self.dabits(n * FB);
        let mut out: [Pair<u64>; 2] = Default::default();
        for p in 0..2 {
            for i in 0..n {
                let (mut w, mut r) = (0u64, 0u64);
                for k in 0..FB {
                    w |= bb[p][i * FB + k] << k;
                    r = fp::add(r, fp::mul(ba[p][i * FB + k], 1u64 << k));
                }
                out[0][p].push(w);
                out[1][p].push(r);
            }
        }
        (out, cost)
    }
}

// ---------------------------------------------------------------- benchmark

/// Counts of each correlation (the protocol's `fp_triples`, `and64_triples`,
/// `dabits`, `edabits`).
#[derive(Clone, Copy, Debug)]
pub struct Counts {
    pub fp: usize,
    pub and64: usize,
    pub dabits: usize,
    pub edabits: usize,
}

/// Bytes a dealer sends both parties for one of each, without seed
/// compression: (fp triple, AND64 triple, daBit, edaBit).
pub const DEALER_BYTES: [f64; 4] = [48.0, 48.0, 2.0 * (8.0 + 0.125), 2.0 * 16.0];

pub struct Measured {
    pub setup: Cost,
    /// per type: (count, cost)
    pub kinds: [(usize, Cost); 4],
}

impl Measured {
    pub fn total(&self) -> Cost {
        let mut c = Cost::default();
        for (_, k) in &self.kinds {
            c.add(k);
        }
        c
    }
    /// Estimate for other counts from the measured cost per correlation.
    pub fn estimate(&self, n: &Counts) -> (f64, f64) {
        let ns = [n.fp, n.and64, n.dabits, n.edabits];
        let (mut s, mut b) = (0.0, 0.0);
        for (k, (cnt, c)) in self.kinds.iter().enumerate() {
            if *cnt > 0 {
                s += c.secs / *cnt as f64 * ns[k] as f64;
                b += c.bytes as f64 / *cnt as f64 * ns[k] as f64;
            }
        }
        (s, b)
    }
}

/// Generate the given correlations jointly; with `check`, reconstruct every
/// one and verify it.
pub fn measure(n: &Counts, seed: u64, check: bool) -> Measured {
    let mut p = Prep::new(seed);
    let setup = p.setup.clone();
    let (fpt, c_fp) = p.fp_triples(n.fp);
    if check {
        for i in 0..n.fp {
            let v = |k: usize| fp::add(fpt[k][0][i], fpt[k][1][i]);
            assert_eq!(fp::mul(v(0), v(1)), v(2), "F_p triple {i}");
        }
    }
    drop(fpt);
    let (andt, c_and) = p.and_triples(n.and64);
    if check {
        for i in 0..n.and64 {
            let v = |k: usize| andt[k][0][i] ^ andt[k][1][i];
            assert_eq!(v(0) & v(1), v(2), "AND triple {i}");
        }
    }
    drop(andt);
    let (dab, c_da) = p.dabits(n.dabits);
    if check {
        for i in 0..n.dabits {
            let b = (dab[0][0][i] ^ dab[0][1][i]) & 1;
            assert_eq!(fp::add(dab[1][0][i], dab[1][1][i]), b, "daBit {i}");
        }
    }
    drop(dab);
    let (eda, c_eda) = p.edabits(n.edabits);
    if check {
        for i in 0..n.edabits {
            let bits = eda[0][0][i] ^ eda[0][1][i];
            assert_eq!(fp::add(eda[1][0][i], eda[1][1][i]), fp::red(bits), "edaBit {i}");
        }
    }
    Measured { setup, kinds: [(n.fp, c_fp), (n.and64, c_and), (n.dabits, c_da), (n.edabits, c_eda)] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transpose_matches_naive() {
        let mut rng = StdRng::seed_from_u64(3);
        let a: [u128; 128] = std::array::from_fn(|_| rng.r#gen());
        let mut b = a;
        transpose(&mut b);
        for i in 0..128 {
            for j in 0..128 {
                assert_eq!((b[j] >> i) & 1, (a[i] >> j) & 1);
            }
        }
    }

    #[test]
    fn ot_correlation() {
        let mut rng = StdRng::seed_from_u64(5);
        let (mut e, _) = Ext::setup(&mut rng);
        let r: Vec<u128> = (0..700).map(|_| rng.r#gen()).collect();
        let (mut q, mut t) = (Vec::new(), Vec::new());
        e.extend(&r, &mut q, &mut t);
        for j in 0..q.len() {
            let bit = (r[j / 128] >> (j % 128)) & 1;
            assert_eq!(t[j], q[j] ^ (0u128.wrapping_sub(bit) & e.delta));
        }
    }

    #[test]
    fn all_correlations_check() {
        // sizes that are not multiples of the block or piece sizes
        measure(&Counts { fp: 1001, and64: 333, dabits: 777, edabits: 55 }, 9, true);
    }
}
