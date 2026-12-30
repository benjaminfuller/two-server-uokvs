//! Distributed point function (Boyle-Gilboa-Ishai, CCS 2016) over the XOR group
//! with l-byte outputs, using a fixed-key AES PRG. Used to measure the server
//! cost of DPF writes (full-domain expansion with long outputs) and DPF reads
//! (full-domain expansion of control bits plus an XOR scan).

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
use aes::Aes128;
use rand::RngCore;

type Block = GenericArray<u8, aes::cipher::consts::U16>;

pub struct Prg {
    expand: Aes128,
    convert: Aes128,
}

impl Prg {
    pub fn new() -> Self {
        Prg {
            expand: Aes128::new(&GenericArray::from([7u8; 16])),
            convert: Aes128::new(&GenericArray::from([9u8; 16])),
        }
    }

    /// Length-doubling PRG: seed -> (sL, tL, sR, tR). Seeds keep their low bit
    /// clear; the control bits are the low bits of the outputs.
    #[inline]
    pub fn expand(&self, s: u128) -> (u128, u8, u128, u8) {
        let x0 = s;
        let x1 = s | 1;
        let mut b = [Block::from(x0.to_le_bytes()), Block::from(x1.to_le_bytes())];
        self.expand.encrypt_blocks(&mut b);
        let y0 = u128::from_le_bytes(b[0].into()) ^ x0;
        let y1 = u128::from_le_bytes(b[1].into()) ^ x1;
        (y0 & !1, (y0 & 1) as u8, y1 & !1, (y1 & 1) as u8)
    }

    /// Expand many seeds at once (one level of the tree), for throughput.
    pub fn expand_level(&self, seeds: &[u128], out: &mut Vec<u128>, tout: &mut Vec<u8>) {
        out.clear();
        tout.clear();
        let mut blocks: Vec<Block> = Vec::with_capacity(seeds.len() * 2);
        for &s in seeds {
            blocks.push(Block::from(s.to_le_bytes()));
            blocks.push(Block::from((s | 1).to_le_bytes()));
        }
        self.expand.encrypt_blocks(&mut blocks);
        for (i, b) in blocks.iter().enumerate() {
            let x = seeds[i / 2] | (i as u128 & 1);
            let y = u128::from_le_bytes((*b).into()) ^ x;
            out.push(y & !1);
            tout.push((y & 1) as u8);
        }
    }

    /// Convert a leaf seed to l bytes (l a multiple of 16), XORed into `acc`.
    #[inline]
    pub fn convert_xor(&self, s: u128, acc: &mut [u8], scratch: &mut Vec<Block>) {
        let nb = acc.len() / 16;
        scratch.clear();
        for i in 0..nb {
            scratch.push(Block::from((s ^ (i as u128) << 1).to_le_bytes()));
        }
        self.convert.encrypt_blocks(scratch);
        for i in 0..nb {
            let y = u128::from_le_bytes(scratch[i].into()) ^ (s ^ (i as u128) << 1);
            let o = &mut acc[i * 16..i * 16 + 16];
            let v = u128::from_le_bytes(o.try_into().unwrap()) ^ y;
            o.copy_from_slice(&v.to_le_bytes());
        }
    }
}

#[derive(Clone)]
pub struct Key {
    pub seed: u128,
    pub t: u8,
    pub cw: Vec<(u128, u8, u8)>,
    pub final_cw: Vec<u8>,
}

/// Fresh root seeds for a single key pair. Drawing these in order lets
/// clients parallelize independent requests without changing the RNG stream.
pub struct KeyCoins(u128, u128);

impl KeyCoins {
    pub fn draw(rng: &mut impl RngCore) -> Self {
        let mut root = || {
            let mut b = [0u8; 16];
            rng.fill_bytes(&mut b);
            u128::from_le_bytes(b) & !1
        };
        Self(root(), root())
    }
}

/// Generate keys for the point function alpha -> beta on a domain of 2^nbits.
/// An empty beta gives a bit-output DPF: t0 xor t1 at a leaf is [x == alpha].
pub fn keygen(prg: &Prg, alpha: u64, beta: &[u8], nbits: u32, rng: &mut impl RngCore) -> (Key, Key) {
    keygen_with_coins(prg, alpha, beta, nbits, KeyCoins::draw(rng))
}

pub fn keygen_with_coins(prg: &Prg, alpha: u64, beta: &[u8], nbits: u32, coins: KeyCoins) -> (Key, Key) {
    let KeyCoins(mut s0, mut s1) = coins;
    let (init0, init1) = (s0, s1);
    let (mut t0, mut t1) = (0u8, 1u8);
    let mut cw = Vec::with_capacity(nbits as usize);
    for i in 0..nbits {
        let a = ((alpha >> (nbits - 1 - i)) & 1) as u8;
        let (s0l, t0l, s0r, t0r) = prg.expand(s0);
        let (s1l, t1l, s1r, t1r) = prg.expand(s1);
        let (lose0, lose1) = if a == 0 { (s0r, s1r) } else { (s0l, s1l) };
        let scw = lose0 ^ lose1;
        let tlcw = t0l ^ t1l ^ a ^ 1;
        let trcw = t0r ^ t1r ^ a;
        cw.push((scw, tlcw, trcw));
        let (k0s, k0t, k1s, k1t, tkcw) =
            if a == 0 { (s0l, t0l, s1l, t1l, tlcw) } else { (s0r, t0r, s1r, t1r, trcw) };
        let ns0 = k0s ^ if t0 == 1 { scw } else { 0 };
        let nt0 = k0t ^ (t0 & tkcw);
        let ns1 = k1s ^ if t1 == 1 { scw } else { 0 };
        let nt1 = k1t ^ (t1 & tkcw);
        s0 = ns0;
        t0 = nt0;
        s1 = ns1;
        t1 = nt1;
    }
    let mut final_cw = beta.to_vec();
    if !beta.is_empty() {
        let mut scratch = Vec::new();
        prg.convert_xor(s0, &mut final_cw, &mut scratch);
        prg.convert_xor(s1, &mut final_cw, &mut scratch);
    }
    (
        Key { seed: init0, t: 0, cw: cw.clone(), final_cw: final_cw.clone() },
        Key { seed: init1, t: 1, cw, final_cw },
    )
}

/// Full-domain evaluation of the leaf seeds and control bits.
pub fn eval_leaves(prg: &Prg, k: &Key) -> (Vec<u128>, Vec<u8>) {
    let mut s = vec![k.seed];
    let mut t = vec![k.t];
    let mut ns = Vec::new();
    let mut nt = Vec::new();
    for &(scw, tlcw, trcw) in &k.cw {
        prg.expand_level(&s, &mut ns, &mut nt);
        for i in 0..s.len() {
            if t[i] == 1 {
                ns[2 * i] ^= scw;
                ns[2 * i + 1] ^= scw;
                nt[2 * i] ^= tlcw;
                nt[2 * i + 1] ^= trcw;
            }
        }
        std::mem::swap(&mut s, &mut ns);
        std::mem::swap(&mut t, &mut nt);
    }
    (s, t)
}

/// Full-domain evaluation with l-byte outputs XORed into `acc` (rows of l bytes):
/// the server's work for one DPF write.
pub fn eval_write(prg: &Prg, k: &Key, acc: &mut [u8]) {
    let l = k.final_cw.len();
    let (s, t) = eval_leaves(prg, k);
    let mut scratch = Vec::new();
    for (x, row) in acc.chunks_mut(l).enumerate().take(s.len()) {
        prg.convert_xor(s[x], row, &mut scratch);
        if t[x] == 1 {
            for (r, c) in row.iter_mut().zip(&k.final_cw) {
                *r ^= c;
            }
        }
    }
}

/// The server's work for one DPF read: XOR of the rows whose control bit is set.
pub fn eval_read(prg: &Prg, k: &Key, db: &[u8], l: usize) -> Vec<u8> {
    let (_, t) = eval_leaves(prg, k);
    let mut out = vec![0u64; l / 8];
    for (x, row) in db.chunks(l).enumerate() {
        if t[x] == 1 {
            for (o, w) in out.iter_mut().zip(row.chunks_exact(8)) {
                *o ^= u64::from_le_bytes(w.try_into().unwrap());
            }
        }
    }
    out.iter().flat_map(|w| w.to_le_bytes()).collect()
}

// ------------------------------------------------------------------ additive DPF over F_p^t

impl Prg {
    /// Convert a leaf seed to `out.len()` elements of F_p (p = 2^61 - 1).
    #[inline]
    pub fn convert_fp(&self, s: u128, out: &mut [u64], scratch: &mut Vec<Block>) {
        let nb = out.len().div_ceil(2);
        scratch.clear();
        for i in 0..nb {
            scratch.push(Block::from((s ^ (i as u128) << 1).to_le_bytes()));
        }
        self.convert.encrypt_blocks(scratch);
        for (i, o) in out.iter_mut().enumerate() {
            let y = u128::from_le_bytes(scratch[i / 2].into()) ^ (s ^ ((i / 2) as u128) << 1);
            *o = crate::fp::red((y >> (64 * (i & 1))) as u64);
        }
    }
}

/// A DPF key whose outputs are additive shares in F_p^t.
#[derive(Clone)]
pub struct KeyFp {
    pub party: u8,
    pub seed: u128,
    pub t: u8,
    pub cw: Vec<(u128, u8, u8)>,
    pub final_cw: Vec<u64>,
}

/// Keys for the point function alpha -> beta in F_p^t on a domain of 2^nbits:
/// the two parties' outputs add up to beta at alpha and to 0 elsewhere.
pub fn keygen_fp(prg: &Prg, alpha: u64, beta: &[u64], nbits: u32, rng: &mut impl RngCore) -> (KeyFp, KeyFp) {
    use crate::fp;
    let (k0, k1) = keygen(prg, alpha, &[], nbits, rng);
    // walk the tree again to find the final seeds and control bits at alpha
    let leaf = |k: &Key| {
        let (mut s, mut t) = (k.seed, k.t);
        for (i, &(scw, tlcw, trcw)) in k.cw.iter().enumerate() {
            let a = ((alpha >> (nbits - 1 - i as u32)) & 1) as u8;
            let (sl, tl, sr, tr) = prg.expand(s);
            let (mut ns, mut nt) = if a == 0 { (sl, tl) } else { (sr, tr) };
            if t == 1 {
                ns ^= scw;
                nt ^= if a == 0 { tlcw } else { trcw };
            }
            s = ns;
            t = nt;
        }
        (s, t)
    };
    let (s0, _t0) = leaf(&k0);
    let (s1, t1) = leaf(&k1);
    let m = beta.len();
    let mut c0 = vec![0u64; m];
    let mut c1 = vec![0u64; m];
    let mut scratch = Vec::new();
    prg.convert_fp(s0, &mut c0, &mut scratch);
    prg.convert_fp(s1, &mut c1, &mut scratch);
    let cw: Vec<u64> = (0..m)
        .map(|i| {
            let v = fp::add(fp::sub(beta[i], c0[i]), c1[i]);
            if t1 == 1 { fp::neg(v) } else { v }
        })
        .collect();
    let mk = |k: Key, party: u8| KeyFp { party, seed: k.seed, t: k.t, cw: k.cw, final_cw: cw.clone() };
    (mk(k0, 0), mk(k1, 1))
}

/// Full-domain evaluation: add this party's output at every x < n into
/// `acc[x * t .. (x + 1) * t]` (t = beta length). The server's work for one
/// kill-mark write. Leaves are converted in batches so that AES pipelines.
pub fn eval_fp_add(prg: &Prg, k: &KeyFp, acc: &mut [u64], n: usize) {
    eval_fp_add_strided(prg, k, acc, n, k.final_cw.len(), 0);
}

/// As `eval_fp_add`, but leaf x adds into `acc[x * stride + off ..][..t]`.
pub fn eval_fp_add_strided(prg: &Prg, k: &KeyFp, acc: &mut [u64], n: usize, stride: usize, off: usize) {
    use crate::fp;
    let m = k.final_cw.len();
    let plain = Key { seed: k.seed, t: k.t, cw: k.cw.clone(), final_cw: Vec::new() };
    let (s, t) = eval_leaves(prg, &plain);
    let nb = m.div_ceil(2);
    const CH: usize = 512;
    let mut blocks: Vec<Block> = Vec::with_capacity(CH * nb);
    let n = n.min(s.len());
    let mut x0 = 0;
    while x0 < n {
        let x1 = (x0 + CH).min(n);
        blocks.clear();
        for x in x0..x1 {
            for i in 0..nb {
                blocks.push(Block::from((s[x] ^ (i as u128) << 1).to_le_bytes()));
            }
        }
        prg.convert.encrypt_blocks(&mut blocks);
        for x in x0..x1 {
            let row = &mut acc[x * stride + off..x * stride + off + m];
            for i in 0..m {
                let bi = (x - x0) * nb + i / 2;
                let y = u128::from_le_bytes(blocks[bi].into()) ^ (s[x] ^ ((i / 2) as u128) << 1);
                let mut v = fp::red((y >> (64 * (i & 1))) as u64);
                if t[x] == 1 {
                    v = fp::add(v, k.final_cw[i]);
                }
                if k.party == 1 {
                    v = fp::neg(v);
                }
                row[i] = fp::add(row[i], v);
            }
        }
        x0 = x1;
    }
}

/// One server's work for a batch of DPF reads over the same database: the
/// control bits of every key, then a single pass over the rows that XORs each
/// row into the answer of every key whose bit is set.
pub fn eval_read_multi(prg: &Prg, keys: &[Key], db: &[u8], l: usize) -> Vec<Vec<u8>> {
    let bits: Vec<Vec<u8>> = keys.iter().map(|k| eval_leaves(prg, k).1).collect();
    let words = l / 8;
    let mut out = vec![vec![0u64; words]; keys.len()];
    for (x, row) in db.chunks(l).enumerate() {
        for (q, b) in bits.iter().enumerate() {
            if b[x] == 1 {
                for (o, w) in out[q].iter_mut().zip(row.chunks_exact(8)) {
                    *o ^= u64::from_le_bytes(w.try_into().unwrap());
                }
            }
        }
    }
    out.into_iter().map(|v| v.iter().flat_map(|w| w.to_le_bytes()).collect()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{rngs::StdRng, Rng, SeedableRng};

    #[test]
    fn additive_dpf() {
        let prg = Prg::new();
        let mut rng = StdRng::seed_from_u64(5);
        for nbits in [1u32, 4, 9] {
            let n = 1usize << nbits;
            for _ in 0..10 {
                let alpha = rng.gen_range(0..n as u64);
                let beta: Vec<u64> = (0..5).map(|_| crate::fp::red(rng.r#gen())).collect();
                let (k0, k1) = keygen_fp(&prg, alpha, &beta, nbits, &mut rng);
                let mut acc = vec![0u64; n * 5];
                eval_fp_add(&prg, &k0, &mut acc, n);
                eval_fp_add(&prg, &k1, &mut acc, n);
                for x in 0..n {
                    let want: Vec<u64> = if x as u64 == alpha { beta.clone() } else { vec![0; 5] };
                    assert_eq!(&acc[x * 5..x * 5 + 5], &want[..], "x={x} alpha={alpha}");
                }
            }
        }
    }

    #[test]
    fn multi_read() {
        let prg = Prg::new();
        let mut rng = StdRng::seed_from_u64(6);
        let (n, l) = (300usize, 64usize);
        let db: Vec<u8> = (0..n * l).map(|_| rng.r#gen()).collect();
        let alphas: Vec<u64> = (0..7).map(|_| rng.gen_range(0..n as u64)).collect();
        let (ka, kb): (Vec<Key>, Vec<Key>) = alphas.iter().map(|&a| keygen(&prg, a, &[], 9, &mut rng)).unzip();
        let ra = eval_read_multi(&prg, &ka, &db, l);
        let rb = eval_read_multi(&prg, &kb, &db, l);
        for (i, &a) in alphas.iter().enumerate() {
            let got: Vec<u8> = ra[i].iter().zip(&rb[i]).map(|(x, y)| x ^ y).collect();
            assert_eq!(&got[..], &db[a as usize * l..(a as usize + 1) * l]);
        }
    }
}
