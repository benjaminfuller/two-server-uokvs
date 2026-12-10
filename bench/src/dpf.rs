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

/// Generate keys for the point function alpha -> beta on a domain of 2^nbits.
/// An empty beta gives a bit-output DPF: t0 xor t1 at a leaf is [x == alpha].
pub fn keygen(prg: &Prg, alpha: u64, beta: &[u8], nbits: u32, rng: &mut impl RngCore) -> (Key, Key) {
    let rnd = |rng: &mut dyn RngCore| {
        let mut b = [0u8; 16];
        rng.fill_bytes(&mut b);
        u128::from_le_bytes(b) & !1
    };
    let (mut s0, mut s1) = (rnd(rng), rnd(rng));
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
