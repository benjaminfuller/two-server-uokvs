//! One server's answer shares. Each job expands just the subtree covering
//! its public row interval and accumulates into private, cache-local answers.
use super::{Db, dpf};
use rayon::prelude::*;
use std::simd::Simd;

const TILE_BITS: usize = 9;
const TILE: usize = 1 << TILE_BITS;

#[inline]
pub(super) fn xor(dst: &mut [u8], src: &[u8]) {
    debug_assert_eq!(dst.len(), src.len());
    let (head, tail) = dst.as_chunks_mut::<64>();
    let (data, rest) = src.as_chunks::<64>();
    for (d, s) in head.iter_mut().zip(data) {
        *d = (Simd::from_array(*d) ^ Simd::from_array(*s)).to_array();
    }
    for (d, s) in tail.iter_mut().zip(rest) {
        *d ^= *s;
    }
}

fn tile_bits(prg: &dpf::Prg, key: &dpf::Key, tile: usize) -> Vec<u8> {
    let top = key.cw.len().saturating_sub(TILE_BITS);
    let (mut seed, mut t) = (key.seed, key.t);
    for (level, &(scw, l, r)) in key.cw[..top].iter().enumerate() {
        let (sl, tl, sr, tr) = prg.expand(seed);
        let right = tile >> (top - 1 - level) & 1 != 0;
        let (s, b, corr) = if right { (sr, tr, r) } else { (sl, tl, l) };
        seed = s ^ (scw & 0u128.wrapping_sub(t as u128));
        t = b ^ (corr & t);
    }
    let sub = dpf::Key {
        seed,
        t,
        cw: key.cw[top..].to_vec(),
        final_cw: Vec::new(),
    };
    dpf::eval_leaves(prg, &sub).1
}

// DocMap already has many independent buckets. Stay within a single
// worker here and bound scratch space to one subtree, even for large buckets.
pub(super) fn bucket(prg: &dpf::Prg, key: &dpf::Key, db: &Db) -> Vec<u8> {
    let mut out = vec![0; db.l];
    for (i, tile) in db.data.chunks(TILE * db.l).enumerate() {
        let bits = tile_bits(prg, key, i);
        for (row, bit) in tile.chunks_exact(db.l).zip(bits) {
            if bit != 0 {
                xor(&mut out, row);
            }
        }
    }
    out
}

pub(super) fn answer(prg: &dpf::Prg, keys: &[dpf::Key], db: &Db) -> Vec<Vec<u8>> {
    if keys.is_empty() {
        return vec![];
    }
    let zero = || vec![0u8; db.l * keys.len()];
    // Bound the number of partial answers for large multi-chunk requests.
    let max_groups = (128 * 1024 * 1024 / (db.l * keys.len())).max(1);
    let min_tiles = db.rows.div_ceil(TILE).div_ceil(max_groups).max(1);
    let result = db
        .data
        .par_chunks(TILE * db.l)
        .enumerate()
        .with_min_len(min_tiles)
        .fold(zero, |mut accum, (tile, data)| {
            let bits: Vec<_> = keys.iter().map(|key| tile_bits(prg, key, tile)).collect();
            for (x, row) in data.chunks_exact(db.l).enumerate() {
                for (out, bit) in accum.chunks_exact_mut(db.l).zip(&bits) {
                    if bit[x] != 0 {
                        xor(out, row);
                    }
                }
            }
            accum
        })
        .reduce_with(|mut a, b| {
            xor(&mut a, &b);
            a
        })
        .unwrap_or_else(zero);
    result.chunks_exact(db.l).map(<[u8]>::to_vec).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reads::{Mode, read_mode};
    use rand::{Rng, SeedableRng, rngs::StdRng};

    #[test]
    fn exact_answer_shares_and_wire_sizes() {
        let prg = dpf::Prg::new();
        for threads in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            pool.install(|| {
                for (n, l) in [(17, 40), (512, 64), (513, 136), (2051, 72), (1024, 11456)] {
                    let mut db = Db::new(n, l);
                    let mut rng = StdRng::seed_from_u64(318);
                    rng.fill(db.data.as_mut_slice());
                    let idx = [0, 1, n / 2, n - 1, n - 1, n / 3, n - 2, 511.min(n - 1)];
                    let (left, right): (Vec<_>, Vec<_>) = idx
                        .iter()
                        .map(|&i| dpf::keygen(&prg, i as u64, &[], db.nbits(), &mut rng))
                        .unzip();
                    for keys in [&left, &right] {
                        assert_eq!(
                            bucket(&prg, &keys[0], &db),
                            dpf::eval_read(&prg, &keys[0], &db.data, db.l)
                        );
                        assert_eq!(
                            answer(&prg, keys, &db),
                            dpf::eval_read_multi(&prg, keys, &db.data, db.l)
                        );
                    }
                    for mode in [Mode::Serial, Mode::Isolated, Mode::Concurrent] {
                        let (rows, cost) = read_mode(&prg, &db, &idx, &mut rng, mode);
                        assert_eq!(cost.rounds, 1);
                        assert_eq!(cost.down_bytes, (2 * db.l * idx.len()) as u64);
                        assert_eq!(cost.up_bytes, 16 * crate::reads::key_bytes(db.nbits()));
                        for (row, i) in rows.iter().zip(idx) {
                            assert_eq!(row, db.row(i));
                        }
                    }
                }
            });
        }
    }
}
