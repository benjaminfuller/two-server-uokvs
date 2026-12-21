//! Deletion mark updates. Each key stays with its own party. Split the
//! public domain into subtrees so workers own disjoint ranges of rows.
use bench::dpf::{self, KeyFp, Prg};
use rayon::prelude::*;

const TILE: usize = 2048;

// Expand only the public path to the root of one tile. The remaining
// correction words and the output conversion are exactly the original DPF.
fn add_tile(prg: &Prg, key: &KeyFp, tile: usize, acc: &mut [u64], rows: usize) {
    let depth = key.cw.len().saturating_sub(TILE.ilog2() as usize);
    if depth == 0 {
        dpf::eval_fp_add(prg, key, acc, rows);
        return;
    }
    let (mut seed, mut t) = (key.seed, key.t);
    for (level, &(scw, lcw, rcw)) in key.cw[..depth].iter().enumerate() {
        let (sl, tl, sr, tr) = prg.expand(seed);
        let right = tile >> (depth - 1 - level) & 1 == 1;
        let (child, bit, cw) = if right { (sr, tr, rcw) } else { (sl, tl, lcw) };
        seed = child ^ (scw & 0u128.wrapping_sub(t as u128));
        t = bit ^ (cw & t);
    }
    let subtree = KeyFp {
        party: key.party,
        seed,
        t,
        cw: key.cw[depth..].to_vec(),
        final_cw: key.final_cw.clone(),
    };
    dpf::eval_fp_add(prg, &subtree, acc, rows);
}

// Keys are in operation-major, then candidate order. The sequential walk
// passes one operation. Waves pass all 31, before any mark can be consumed.
pub(crate) fn apply(
    prg: &Prg,
    keys: &[(KeyFp, KeyFp)],
    marks: &mut [Vec<u64>; 2],
    mu: usize,
    t: usize,
) {
    let width = mu * t;
    let [left, right] = marks;
    let fields = left.len() / width;
    assert_eq!(left.len(), fields * width);
    assert_eq!(right.len(), left.len());
    assert!(keys.len().is_multiple_of(fields));
    // Keep a serial reference for one worker and the other benchmark drivers.
    if mu < 512 || rayon::current_thread_index().is_none() || rayon::current_num_threads() == 1 {
        for op in keys.chunks_exact(fields) {
            for (j, (a, b)) in op.iter().enumerate() {
                let field = j * width..(j + 1) * width;
                dpf::eval_fp_add(prg, a, &mut left[field.clone()], mu);
                dpf::eval_fp_add(prg, b, &mut right[field], mu);
            }
        }
        return;
    }
    left.par_chunks_exact_mut(width)
        .chain(right.par_chunks_exact_mut(width))
        .enumerate()
        .for_each(|(i, field)| {
            field
                .par_chunks_mut(TILE * t)
                .enumerate()
                .for_each(|(tile, acc)| {
                    // Accumulate all updates on a cache-sized slice. No per-key
                    // copy of the full table or cross-thread reduction is needed.
                    for pair in keys.iter().skip(i % fields).step_by(fields) {
                        let key = if i < fields { &pair.0 } else { &pair.1 };
                        add_tile(prg, key, tile, acc, acc.len() / t);
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};

    #[test]
    fn identical_party_shares_after_parallel_additions() {
        let prg = Prg::new();
        let mut rng = StdRng::seed_from_u64(2);
        let workers = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        for (mu, t, count) in [(1024usize, 3, 1), (4109, 1, 3), (8192, 8, 31)] {
            let mut serial = [vec![1; 8 * mu * t], vec![2; 8 * mu * t]];
            let mut parallel = serial.clone();
            let keys: Vec<_> = (0..8 * count)
                .map(|j| {
                    let pos = [0, mu - 1, TILE % mu, (TILE - 1) % mu, (j * 137) % mu][j % 5];
                    let beta = vec![if j % 3 == 0 { 0 } else { j as u64 + 1 }; t];
                    dpf::keygen_fp(
                        &prg,
                        pos as u64,
                        &beta,
                        mu.next_power_of_two().ilog2(),
                        &mut rng,
                    )
                })
                .collect();
            apply(&prg, &keys, &mut serial, mu, t);
            workers.install(|| apply(&prg, &keys, &mut parallel, mu, t));
            assert_eq!(serial, parallel);
        }
    }
}
