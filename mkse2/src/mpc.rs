//! Semi-honest two-party computation with a dealer, simulated in one process.
//!
//! Values are secret-shared between the two servers, either additively in F_p
//! (`A`, p = 2^61 - 1) or by XOR of 64-bit words (`B`). Both parties' shares
//! are held here and both parties' local work is done here, so measured time is
//! the two servers' compute together. Every value the parties exchange is
//! counted (`Stats::bytes`, both directions). Correlated randomness (Beaver
//! triples, daBits, edaBits, random values) comes from a dealer and is counted,
//! not timed separately: it is what an OT- or PCG-based offline phase would
//! produce.
//!
//! Rounds are measured as the critical path: every share carries the round at
//! which it becomes available (`d`), an interactive step produces outputs at
//! max(input rounds) + 1, and the number of rounds of a protocol run is the
//! largest round of any value it produced. Independent sub-protocols therefore
//! overlap, as they would if the servers batched their messages.

use bench::fp;
use rand::{rngs::SmallRng, Rng, SeedableRng};

/// Additive shares in F_p.
#[derive(Clone, Copy, Debug, Default)]
pub struct A {
    pub s: [u64; 2],
    pub d: u32,
}

/// XOR shares of a 64-bit word.
#[derive(Clone, Copy, Debug, Default)]
pub struct B {
    pub s: [u64; 2],
    pub d: u32,
}

impl A {
    pub fn public(v: u64) -> A {
        A { s: [v, 0], d: 0 }
    }
    pub fn val(&self) -> u64 {
        fp::add(self.s[0], self.s[1])
    }
    pub fn add(self, o: A) -> A {
        A { s: [fp::add(self.s[0], o.s[0]), fp::add(self.s[1], o.s[1])], d: self.d.max(o.d) }
    }
    pub fn sub(self, o: A) -> A {
        A { s: [fp::sub(self.s[0], o.s[0]), fp::sub(self.s[1], o.s[1])], d: self.d.max(o.d) }
    }
    pub fn neg(self) -> A {
        A { s: [fp::neg(self.s[0]), fp::neg(self.s[1])], d: self.d }
    }
    pub fn add_c(self, c: u64) -> A {
        A { s: [fp::add(self.s[0], c), self.s[1]], d: self.d }
    }
    pub fn mul_c(self, c: u64) -> A {
        A { s: [fp::mul(self.s[0], c), fp::mul(self.s[1], c)], d: self.d }
    }
    pub fn at(self, d: u32) -> A {
        A { s: self.s, d: self.d.max(d) }
    }
}

impl B {
    pub fn public(v: u64) -> B {
        B { s: [v, 0], d: 0 }
    }
    pub fn val(&self) -> u64 {
        self.s[0] ^ self.s[1]
    }
    pub fn xor(self, o: B) -> B {
        B { s: [self.s[0] ^ o.s[0], self.s[1] ^ o.s[1]], d: self.d.max(o.d) }
    }
    pub fn xor_c(self, c: u64) -> B {
        B { s: [self.s[0] ^ c, self.s[1]], d: self.d }
    }
    pub fn not(self) -> B {
        self.xor_c(!0)
    }
    pub fn and_c(self, c: u64) -> B {
        B { s: [self.s[0] & c, self.s[1] & c], d: self.d }
    }
    pub fn shl(self, k: u32) -> B {
        B { s: [self.s[0] << k, self.s[1] << k], d: self.d }
    }
    pub fn shr(self, k: u32) -> B {
        B { s: [self.s[0] >> k, self.s[1] >> k], d: self.d }
    }
    /// Bit i moved to bit 0 (other bits cleared).
    pub fn bit(self, i: u32) -> B {
        self.shr(i).and_c(1)
    }
    /// Bit 0 copied into all 64 bits (local: replication is linear).
    pub fn bcast(self) -> B {
        let m = |x: u64| if x & 1 == 1 { !0u64 } else { 0 };
        B { s: [m(self.s[0]), m(self.s[1])], d: self.d }
    }
    /// Permute the low `n` bits: bit q of the result is bit perm[q] of self.
    pub fn permute_bits(self, perm: &[usize]) -> B {
        let f = |x: u64| perm.iter().enumerate().fold(0u64, |acc, (q, &j)| acc | ((x >> j) & 1) << q);
        B { s: [f(self.s[0]), f(self.s[1])], d: self.d }
    }
    /// Inverse of `permute_bits`: bit perm[q] of the result is bit q of self.
    pub fn unpermute_bits(self, perm: &[usize]) -> B {
        let f = |x: u64| perm.iter().enumerate().fold(0u64, |acc, (q, &j)| acc | ((x >> q) & 1) << j);
        B { s: [f(self.s[0]), f(self.s[1])], d: self.d }
    }
    pub fn at(self, d: u32) -> B {
        B { s: self.s, d: self.d.max(d) }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// bytes sent, both directions together
    pub bytes: u64,
    /// Beaver triples in F_p
    pub mults: u64,
    /// AND triples (64-bit words)
    pub ands: u64,
    pub dabits: u64,
    pub edabits: u64,
    /// values opened (revealed to both)
    pub opened: u64,
}

impl Stats {
    pub fn minus(&self, o: &Stats) -> Stats {
        Stats {
            bytes: self.bytes - o.bytes,
            mults: self.mults - o.mults,
            ands: self.ands - o.ands,
            dabits: self.dabits - o.dabits,
            edabits: self.edabits - o.edabits,
            opened: self.opened - o.opened,
        }
    }
}

pub struct Mpc {
    rng: SmallRng,
    pub st: Stats,
    /// values produced before the current protocol run are available at `base`
    pub base: u32,
    /// largest round of any value produced so far
    pub top: u32,
}

impl Mpc {
    pub fn new(seed: u64) -> Self {
        Mpc { rng: SmallRng::seed_from_u64(seed), st: Stats::default(), base: 0, top: 0 }
    }

    /// Start a new protocol run: everything stored so far is available now.
    pub fn start(&mut self) {
        self.base = self.top;
    }
    /// Rounds of the current run so far.
    pub fn rounds(&self) -> u32 {
        self.top - self.base
    }
    /// Round at which a message sent once `d` is known has arrived.
    pub fn after(&mut self, d: u32) -> u32 {
        self.dep(d)
    }
    fn dep(&mut self, d: u32) -> u32 {
        let d = d.max(self.base) + 1;
        self.top = self.top.max(d);
        d
    }
    fn now(&self, d: u32) -> u32 {
        d.max(self.base)
    }

    fn rfp(&mut self) -> u64 {
        fp::red(self.rng.r#gen::<u64>())
    }

    /// Shares of a value supplied by an input party (owner) or by the dealer.
    pub fn share_a(&mut self, v: u64) -> A {
        let r = self.rfp();
        A { s: [fp::sub(v, r), r], d: self.base }
    }
    pub fn share_b(&mut self, v: u64) -> B {
        let r: u64 = self.rng.r#gen();
        B { s: [v ^ r, r], d: self.base }
    }
    /// Fresh shares of zero.
    pub fn zero_a(&mut self) -> A {
        self.share_a(0)
    }

    /// Open values to both parties. Returns the values and the round at which
    /// they are known.
    pub fn open_a(&mut self, xs: &[A]) -> (Vec<u64>, u32) {
        let d = xs.iter().map(|x| x.d).max().unwrap_or(0);
        let d = self.dep(d);
        self.st.bytes += 16 * xs.len() as u64;
        self.st.opened += xs.len() as u64;
        (xs.iter().map(|x| x.val()).collect(), d)
    }
    pub fn open_b(&mut self, xs: &[B]) -> (Vec<u64>, u32) {
        let d = xs.iter().map(|x| x.d).max().unwrap_or(0);
        let d = self.dep(d);
        self.st.bytes += 16 * xs.len() as u64;
        self.st.opened += xs.len() as u64;
        (xs.iter().map(|x| x.val()).collect(), d)
    }

    /// Elementwise products (Beaver).
    pub fn mul(&mut self, x: &[A], y: &[A]) -> Vec<A> {
        assert_eq!(x.len(), y.len());
        self.st.mults += x.len() as u64;
        self.st.bytes += 32 * x.len() as u64;
        let mut out = Vec::with_capacity(x.len());
        for (xi, yi) in x.iter().zip(y) {
            let (a, b) = (self.rfp(), self.rfp());
            let c = fp::mul(a, b);
            let (a, b, c) = (self.share_a(a), self.share_a(b), self.share_a(c));
            let d = fp::sub(xi.val(), a.val());
            let e = fp::sub(yi.val(), b.val());
            // z = c + d b + e a + d e
            let mut z = c.add(b.mul_c(d)).add(a.mul_c(e)).add_c(fp::mul(d, e));
            z.d = self.dep(xi.d.max(yi.d));
            out.push(z);
        }
        out
    }

    /// Elementwise AND of 64-bit words (Beaver over GF(2)^64).
    pub fn and(&mut self, x: &[B], y: &[B]) -> Vec<B> {
        assert_eq!(x.len(), y.len());
        self.st.ands += x.len() as u64;
        self.st.bytes += 32 * x.len() as u64;
        let mut out = Vec::with_capacity(x.len());
        for (xi, yi) in x.iter().zip(y) {
            let (a, b): (u64, u64) = (self.rng.r#gen(), self.rng.r#gen());
            let c = a & b;
            let (sa, sb, sc) = (self.share_b(a), self.share_b(b), self.share_b(c));
            let d = xi.val() ^ a;
            let e = yi.val() ^ b;
            let mut z = sc.xor(sb.and_c(d)).xor(sa.and_c(e)).xor_c(d & e);
            z.d = self.dep(xi.d.max(yi.d));
            out.push(z);
        }
        out
    }

    pub fn or(&mut self, x: &[B], y: &[B]) -> Vec<B> {
        let a = self.and(x, y);
        x.iter().zip(y).zip(a).map(|((p, q), r)| p.xor(*q).xor(r)).collect()
    }

    /// Bit 0 of each word, converted to an additive share of 0 or 1 (daBits).
    pub fn b2a(&mut self, x: &[B]) -> Vec<A> {
        self.st.dabits += x.len() as u64;
        self.st.bytes += 2 * x.len() as u64;
        let mut out = Vec::with_capacity(x.len());
        for xi in x {
            let r: u64 = self.rng.r#gen::<u64>() & 1;
            let rb = self.share_b(r);
            let ra = self.share_a(r);
            let c = (xi.val() ^ rb.val()) & 1;
            // b = r xor c = r + c - 2 c r
            let mut v = if c == 0 { ra } else { ra.neg().add_c(1) };
            v.d = self.dep(xi.d);
            out.push(v);
        }
        out
    }

    /// [x == 0] in bit 0 of the result (edaBits: open x + r, compare bits).
    pub fn is_zero(&mut self, x: &[A]) -> Vec<B> {
        self.st.edabits += x.len() as u64;
        self.st.bytes += 16 * x.len() as u64;
        let mut w = Vec::with_capacity(x.len());
        for xi in x {
            let r = self.rfp();
            let rb = self.share_b(r);
            let ra = self.share_a(r);
            let c = fp::add(xi.val(), ra.val());
            // x = 0 iff the 61 bits of r equal those of c; bits 61..63 are 0 in both
            let mut z = rb.xor_c(c).not();
            z.d = self.dep(xi.d);
            w.push(z);
        }
        for k in [32u32, 16, 8, 4, 2, 1] {
            let sh: Vec<B> = w.iter().map(|z| z.shr(k)).collect();
            w = self.and(&w, &sh);
        }
        w.into_iter().map(|z| z.and_c(1)).collect()
    }

    /// c ? x : y elementwise, with c an additive 0/1.
    pub fn mux_a(&mut self, c: &[A], x: &[A], y: &[A]) -> Vec<A> {
        let diff: Vec<A> = x.iter().zip(y).map(|(p, q)| p.sub(*q)).collect();
        let m = self.mul(c, &diff);
        y.iter().zip(m).map(|(q, r)| q.add(r)).collect()
    }

    /// c ? x : y elementwise, with c in bit 0.
    pub fn mux_b(&mut self, c: &[B], x: &[B], y: &[B]) -> Vec<B> {
        let mask: Vec<B> = c.iter().map(|z| z.bcast()).collect();
        let diff: Vec<B> = x.iter().zip(y).map(|(p, q)| p.xor(*q)).collect();
        let m = self.and(&mask, &diff);
        y.iter().zip(m).map(|(q, r)| q.xor(r)).collect()
    }

    /// Prefix OR over the low `width` bits: bit i of the result is the OR of
    /// bits 0..=i of the input (Kogge-Stone, ceil(log2 width) ANDs).
    pub fn prefix_or(&mut self, x: &[B], width: u32) -> Vec<B> {
        let mut w = x.to_vec();
        let mut k = 1;
        while k < width {
            let sh: Vec<B> = w.iter().map(|z| z.shl(k)).collect();
            w = self.or(&w, &sh);
            k <<= 1;
        }
        w
    }

    /// One-hot of the lowest set bit among the low `width` bits, and whether
    /// any bit is set (bit 0 of the second result).
    pub fn first_set(&mut self, x: &[B], width: u32) -> (Vec<B>, Vec<B>) {
        let mask = if width == 64 { !0 } else { (1u64 << width) - 1 };
        let x: Vec<B> = x.iter().map(|z| z.and_c(mask)).collect();
        let p = self.prefix_or(&x, width);
        let before: Vec<B> = p.iter().map(|z| z.shl(1).not().and_c(mask)).collect();
        let first = self.and(&x, &before);
        let any = p.iter().map(|z| z.bit(width - 1)).collect();
        (first, any)
    }

    pub fn now_a(&self, x: A) -> A {
        x.at(self.now(x.d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives() {
        let mut m = Mpc::new(1);
        let vals = [0u64, 1, 5, fp::P - 1, 123456789];
        let xs: Vec<A> = vals.iter().map(|&v| m.share_a(v)).collect();
        let ys: Vec<A> = vals.iter().rev().map(|&v| m.share_a(v)).collect();
        let z = m.mul(&xs, &ys);
        for (i, zi) in z.iter().enumerate() {
            assert_eq!(zi.val(), fp::mul(vals[i], vals[vals.len() - 1 - i]));
        }
        let iz = m.is_zero(&xs);
        for (i, b) in iz.iter().enumerate() {
            assert_eq!(b.val(), (vals[i] == 0) as u64);
        }
        let bits: Vec<B> = [0u64, 1, 1, 0].iter().map(|&v| m.share_b(v)).collect();
        let ba = m.b2a(&bits);
        assert_eq!(ba.iter().map(|a| a.val()).collect::<Vec<_>>(), vec![0, 1, 1, 0]);
        let w = [m.share_b(0b0101_1000), m.share_b(0), m.share_b(1 << 7)];
        let (f, any) = m.first_set(&w, 8);
        assert_eq!(f.iter().map(|b| b.val()).collect::<Vec<_>>(), vec![0b1000, 0, 1 << 7]);
        assert_eq!(any.iter().map(|b| b.val()).collect::<Vec<_>>(), vec![1, 0, 1]);
        let a = m.share_b(0xF0F0);
        let b = m.share_b(0x0FF0);
        let c1 = m.share_b(1);
        let c0 = m.share_b(0);
        let r = m.mux_b(&[c1, c0], &[a, a], &[b, b]);
        assert_eq!(r[0].val(), 0xF0F0);
        assert_eq!(r[1].val(), 0x0FF0);
        let perm = [2usize, 0, 1];
        let x = m.share_b(0b100);
        assert_eq!(x.permute_bits(&perm).val(), 0b001);
        assert_eq!(x.permute_bits(&perm).unpermute_bits(&perm).val(), 0b100);
    }

    #[test]
    fn depth() {
        let mut m = Mpc::new(2);
        m.start();
        let x = m.share_a(3);
        let y = m.share_a(4);
        let a = m.mul(&[x], &[y]);
        let b = m.mul(&[x], &[y]);
        let c = m.mul(&a, &b);
        assert_eq!(c[0].val(), 144);
        assert_eq!(m.rounds(), 2, "two independent products then one: depth 2");
    }
}
