//! Streaming half-gates benchmark. The dealer and both evaluators are in
//! one process, like mpc.rs. The two messages per stage are batched by
//! dependency, independent of the order in which gates are materialized.
//! Never store a whole garbling. Only public outputs leave a stage in clear.
use aes::{
    Aes128,
    cipher::{BlockEncrypt, KeyInit},
};
use rand::{Rng, rngs::StdRng};
use std::ops::BitXor;

pub type Share = [u64; 2];
pub fn split(x: u64, rng: &mut StdRng) -> Share {
    let y: u64 = rng.r#gen();
    [y, x ^ y]
}

#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub ands: u64,
    pub inputs: u64,
    pub online: u64,
    /// Aggregate dealer traffic, including arithmetic correlations.
    pub dealer: u64,
    /// Subset of dealer bytes for the arithmetic mark checks and tag pads.
    pub field_dealer: u64,
    pub rounds: u64,
}

#[derive(Clone, Copy, Default)]
pub struct Bit {
    // Private dealer wire label and two independent evaluator views.
    zero: u128,
    keys: [u128; 2],
}
impl BitXor for Bit {
    type Output = Self;
    #[inline(always)]
    fn bitxor(self, r: Self) -> Self {
        Self {
            zero: self.zero ^ r.zero,
            keys: [self.keys[0] ^ r.keys[0], self.keys[1] ^ r.keys[1]],
        }
    }
}

pub type Word = Vec<Bit>;

pub struct Circuit<'a> {
    aes: Aes128,
    delta: u128,
    rng: &'a mut StdRng,
    cost: &'a mut Stats,
    start: u64,
    secret_out: u64,
    public_out: u64,
}

#[inline(always)]
fn mask(bit: u128) -> u128 {
    0u128.wrapping_sub(bit & 1)
}

impl<'a> Circuit<'a> {
    pub fn new(rng: &'a mut StdRng, cost: &'a mut Stats) -> Self {
        let start = cost.inputs;
        let key: [u8; 16] = rng.r#gen();
        let delta = rng.r#gen::<u128>() | 1;
        cost.dealer += 32;
        Self {
            aes: Aes128::new(&key.into()),
            delta,
            rng,
            cost,
            start,
            secret_out: 0,
            public_out: 0,
        }
    }
    pub fn finish(self) {
        let n = self.cost.inputs - self.start;
        assert!(n > 0);
        // In each direction: a bit mask followed by a selected 128-bit label share.
        self.cost.online += 2 * (n.div_ceil(8) + 16 * n);
        // Each side receives a mask bit and two *independently* shared
        // alternative labels per input. Each output has a translation bit.
        self.cost.dealer +=
            2 * (32 * n + n.div_ceil(8) + (self.secret_out + self.public_out).div_ceil(8));
        self.cost.rounds += 2;
    }
    pub fn input(&mut self, x: Share, width: usize) -> Word {
        assert!(width <= 64);
        let r = [self.rng.r#gen::<u64>(), self.rng.r#gen::<u64>()];
        // Round one opens only the one-time masked input.
        let t = (x[0] ^ r[0]) ^ (x[1] ^ r[1]);
        self.cost.inputs += width as u64;
        (0..width)
            .map(|i| {
                let zero = self.rng.r#gen::<u128>();
                let base = zero ^ (self.delta & mask(((r[0] ^ r[1]) >> i) as u128));
                let a = [self.rng.r#gen::<u128>(), self.rng.r#gen::<u128>()];
                let b = [a[0] ^ base, a[1] ^ base ^ self.delta];
                // Round two exchanges only shares for the opened choice.
                let j = ((t >> i) & 1) as usize;
                let k = a[j] ^ std::hint::black_box(b[j]);
                Bit { zero, keys: [k, k] }
            })
            .collect()
    }
    pub fn output(&mut self, w: &[Bit]) -> Share {
        self.secret_out += w.len() as u64;
        let mut v = [0, 0];
        // XOR shares of the dealer's permutation bit. One evaluator
        // incorporates the active label's permutation bit locally.
        let pads = self.rng.r#gen::<u64>();
        for (i, b) in w.iter().enumerate() {
            let pad = pads >> i & 1;
            v[0] |= ((pad ^ b.keys[0] as u64) & 1) << i;
            v[1] |= ((pad ^ b.zero as u64) & 1) << i;
        }
        v
    }
    pub fn reveal(&mut self, w: &[Bit]) -> usize {
        self.public_out += w.len() as u64;
        let mut v = 0;
        for (i, b) in w.iter().enumerate() {
            assert_eq!(b.keys[0], b.keys[1]);
            v |= ((b.zero ^ b.keys[0]) as usize & 1) << i;
        }
        v
    }
    #[inline(always)]
    pub fn not(&self, x: Bit) -> Bit {
        Bit {
            zero: x.zero ^ self.delta,
            keys: x.keys,
        }
    }

    // Zahur, Rosulek & Evans half gates. Fixed-key AES with a distinct
    // tweak for each half gate. The two tables go to both evaluators.
    #[inline(always)]
    pub fn and(&mut self, x: Bit, y: Bit) -> Bit {
        let k = (self.cost.ands as u128) << 1;
        self.cost.ands += 1;
        self.cost.dealer += 64;
        let a = x.zero;
        let b = y.zero;
        let d = self.delta;
        let labels = [
            a,
            b,
            a ^ d,
            b ^ d,
            x.keys[0],
            y.keys[0],
            x.keys[1],
            y.keys[1],
        ];
        let inputs: [u128; 8] = std::array::from_fn(|i| {
            let v = labels[i];
            ((v << 1) ^ (0x87 & mask(v >> 127))) ^ (k + (i as u128 & 1))
        });
        let mut blocks = inputs.map(|v| aes::Block::from(v.to_le_bytes()));
        self.aes.encrypt_blocks(&mut blocks);
        let h = |i: usize| u128::from_le_bytes(blocks[i].into()) ^ inputs[i];
        let tg = h(0) ^ h(2) ^ (mask(b) & d);
        let te = h(1) ^ h(3) ^ a;
        let zero = h(0) ^ (mask(a) & tg) ^ h(1) ^ (mask(b) & (te ^ a));
        let keys = std::array::from_fn(|i| {
            h(4 + 2 * i)
                ^ (mask(x.keys[i]) & tg)
                ^ h(5 + 2 * i)
                ^ (mask(y.keys[i]) & (te ^ x.keys[i]))
        });
        Bit { zero, keys }
    }
    pub fn or(&mut self, a: Bit, b: Bit) -> Bit {
        a ^ b ^ self.and(a, b)
    }
    pub fn select(&mut self, flag: Bit, x: &[Bit], y: &[Bit]) -> Word {
        assert_eq!(x.len(), y.len());
        x.iter()
            .zip(y)
            .map(|(&a, &b)| b ^ self.and(flag, a ^ b))
            .collect()
    }
    pub fn equal(&mut self, a: &[Bit], b: &[Bit]) -> Bit {
        assert_eq!(a.len(), b.len());
        let diff = a
            .iter()
            .zip(b)
            .map(|(&x, &y)| x ^ y)
            .reduce(|x, y| self.or(x, y))
            .unwrap();
        self.not(diff)
    }
    pub fn ge(&mut self, a: &[Bit], b: &[Bit]) -> Bit {
        // Most significant unequal input determines the result.
        let mut ge = self.not(Bit::default());
        for (&x, &y) in a.iter().zip(b) {
            ge = ge ^ self.and(x ^ y, x ^ ge);
        }
        ge
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    #[test]
    fn gates_and_resharing() {
        let mut rng = StdRng::seed_from_u64(42);
        let mut s = Stats::default();
        for i in 0..16 {
            for j in 0..16 {
                let a = split(i, &mut rng);
                let b = split(j, &mut rng);
                let mut c = Circuit::new(&mut rng, &mut s);
                let x = c.input(a, 4);
                let y = c.input(b, 4);
                let ge = c.ge(&x, &y);
                let max = c.select(ge, &x, &y);
                let z = c.output(&max);
                assert_eq!(z[0] ^ z[1], i.max(j));
                let eq = c.equal(&x, &y);
                assert_eq!(c.reveal(&[eq]), usize::from(i == j));
                c.finish();
            }
        }
        assert_eq!(s.rounds, 512);
    }
}
