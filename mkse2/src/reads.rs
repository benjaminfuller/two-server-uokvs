//! Two-server DPF reads over replicated databases: one pass for many keys,
//! and cuckoo batch codes for document retrieval.

mod parallel;
use bench::dpf;
use rand::{rngs::StdRng, Rng};
use std::time::Instant;

/// A database of `rows` rows of `l` bytes (l a multiple of 8), replicated at
/// both servers.
#[derive(Clone)]
pub struct Db {
    pub rows: usize,
    pub l: usize,
    pub data: Vec<u8>,
}

impl Db {
    pub fn new(rows: usize, row_bytes: usize) -> Db {
        let l = row_bytes.div_ceil(8) * 8;
        Db { rows, l, data: vec![0u8; rows * l] }
    }
    pub fn set(&mut self, i: usize, v: &[u8]) {
        let r = &mut self.data[i * self.l..(i + 1) * self.l];
        r[..v.len()].copy_from_slice(v);
        r[v.len()..].iter_mut().for_each(|b| *b = 0);
    }
    /// Append a row (the database grows as rows are written).
    pub fn push(&mut self, v: &[u8]) -> usize {
        self.data.extend(std::iter::repeat(0u8).take(self.l));
        self.rows += 1;
        self.set(self.rows - 1, v);
        self.rows - 1
    }
    pub fn row(&self, i: usize) -> &[u8] {
        &self.data[i * self.l..(i + 1) * self.l]
    }
    pub fn nbits(&self) -> u32 {
        nbits(self.rows)
    }
    pub fn bytes(&self) -> usize {
        self.data.len()
    }
}

pub fn nbits(n: usize) -> u32 {
    (usize::BITS - (n.max(2) - 1).leading_zeros()).max(1)
}

/// Size of one DPF read key (seed, control bit, a correction word per level).
pub fn key_bytes(nbits: u32) -> u64 {
    17 + 18 * nbits as u64
}

#[derive(Clone, Debug, Default)]
pub struct ReadCost {
    pub keys: usize,
    /// rows each server scanned (with repetition across keys and buckets)
    pub rows_scanned: usize,
    /// server time, mean of the two servers
    pub server_s: f64,
    pub party_s: [f64; 2],
    pub pair_wall_s: f64,
    pub up_bytes: u64,
    pub down_bytes: u64,
    /// rounds of a batch-code read (rows that did not fit go to another round)
    pub rounds: usize,
}

/// Read rows `idx` with one DPF key each; each server evaluates all keys in a
/// single pass over the database. Returns the rows (checked against the
/// database by the caller).
pub fn read_multi(prg: &dpf::Prg, db: &Db, idx: &[usize], rng: &mut StdRng) -> (Vec<Vec<u8>>, ReadCost) {
    read_mode(prg, db, idx, rng, Mode::Concurrent)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Serial,     // Former single-threaded scan, parties measured in sequence.
    Isolated,   // Each party has the whole pool in turn.
    Concurrent, // Two independent evaluations sharing a fixed pool.
}

pub(crate) fn read_mode(
    prg: &dpf::Prg, db: &Db, idx: &[usize], rng: &mut StdRng, mode: Mode,
) -> (Vec<Vec<u8>>, ReadCost) {
    let nb = db.nbits();
    let (k0, k1): (Vec<_>, Vec<_>) = idx.iter().map(|&i| {
        assert!(i < db.rows);
        dpf::keygen(prg, i as u64, &[], nb, rng)
    }).unzip();
    let eval = |keys: &[dpf::Key]| {
        let start = Instant::now();
        let answer = if mode == Mode::Serial {
            dpf::eval_read_multi(prg, keys, &db.data, db.l)
        } else {
            parallel::answer(prg, keys, db)
        };
        (answer, start.elapsed().as_secs_f64())
    };
    let start = Instant::now();
    let ((a0,t0), (a1,t1)) = match mode {
        Mode::Concurrent => rayon::join(|| eval(&k0), || eval(&k1)),
        _ => (eval(&k0), eval(&k1)),
    };
    let pair_wall_s = start.elapsed().as_secs_f64();
    let rows = a0.iter().zip(&a1).map(|(x, y)| x.iter().zip(y).map(|(p, q)| p ^ q).collect()).collect();
    let cost = ReadCost {
        keys: idx.len(),
        rows_scanned: db.rows,
        server_s: (t0 + t1) / 2.0,
        party_s: [t0, t1],
        pair_wall_s,
        up_bytes: 2 * idx.len() as u64 * key_bytes(nb),
        down_bytes: 2 * (idx.len() * db.l) as u64,
        rounds: 1,
    };
    (rows, cost)
}

/// Cuckoo batch code: every row is stored in `w` of `nb` buckets chosen by
/// public hashes of its row number. A batch of up to about nb / 1.5 distinct
/// rows is assigned to distinct buckets, and every bucket is queried once
/// (with a dummy if it holds no wanted row), so each server scans w times the
/// database per batch, however many rows the batch has.
pub struct BatchCode {
    pub w: usize,
    pub nb: usize,
    /// rows of each bucket (row numbers, in storage order)
    pub members: Vec<Vec<usize>>,
    /// for each row, its (bucket, position) slots
    pub slots: Vec<Vec<(usize, usize)>>,
    pub data: Vec<Db>,
}

fn h(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9e3779b97f4a7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

impl BatchCode {
    pub fn new(db: &Db, nb: usize, w: usize) -> BatchCode {
        let mut bc = BatchCode::empty(nb, w, db.l);
        for x in 0..db.rows {
            bc.push(db.row(x));
        }
        bc
    }

    /// A batch code with no rows yet (rows of `l` bytes).
    pub fn empty(nb: usize, w: usize, l: usize) -> BatchCode {
        assert!(nb >= w);
        BatchCode { w, nb, members: vec![Vec::new(); nb], slots: Vec::new(), data: (0..nb).map(|_| Db::new(0, l)).collect() }
    }

    /// Append the next row (row number = rows so far) to its w buckets.
    pub fn push(&mut self, v: &[u8]) -> usize {
        let x = self.slots.len();
        let mut bs: Vec<usize> = Vec::with_capacity(self.w);
        let mut i = 0u64;
        while bs.len() < self.w {
            let b = (h((x as u64) << 8 | i) % self.nb as u64) as usize;
            if !bs.contains(&b) {
                bs.push(b);
            }
            i += 1;
        }
        let sl: Vec<(usize, usize)> = bs
            .iter()
            .map(|&b| {
                self.members[b].push(x);
                let p = self.data[b].push(v);
                (b, p)
            })
            .collect();
        self.slots.push(sl);
        x
    }

    pub fn rows(&self) -> usize {
        self.slots.len()
    }

    pub fn set(&mut self, x: usize, v: &[u8]) {
        for &(b, p) in &self.slots[x] {
            self.data[b].set(p, v);
        }
    }

    pub fn bytes(&self) -> usize {
        self.data.iter().map(|d| d.bytes()).sum()
    }

    /// Assign distinct rows to distinct buckets (cuckoo insertion). Rows that
    /// do not fit are returned for another round.
    fn assign(&self, rows: &[usize], rng: &mut StdRng) -> (Vec<Option<usize>>, Vec<usize>) {
        let mut owner: Vec<Option<usize>> = vec![None; self.nb];
        let mut left = Vec::new();
        for &x in rows {
            let mut cur = x;
            let mut placed = false;
            for _ in 0..200 {
                let bs: Vec<usize> = self.slots[cur].iter().map(|s| s.0).collect();
                if let Some(&b) = bs.iter().find(|&&b| owner[b].is_none()) {
                    owner[b] = Some(cur);
                    placed = true;
                    break;
                }
                let b = bs[rng.gen_range(0..bs.len())];
                cur = owner[b].replace(cur).unwrap();
            }
            if !placed {
                left.push(cur);
            }
        }
        (owner, left)
    }

    /// Read `idx` (duplicates allowed). Every round queries every bucket.
    pub fn read(&self, prg: &dpf::Prg, idx: &[usize], rng: &mut StdRng) -> (Vec<Vec<u8>>, ReadCost) {
        let mut want: Vec<usize> = idx.to_vec();
        want.sort_unstable();
        want.dedup();
        let mut got: std::collections::HashMap<usize, Vec<u8>> = std::collections::HashMap::new();
        let mut cost = ReadCost::default();
        let mut todo = want;
        while !todo.is_empty() {
            cost.rounds += 1;
            let (owner, left) = self.assign(&todo, rng);
            let (mut t0, mut t1) = (0.0, 0.0);
            for b in 0..self.nb {
                let d = &self.data[b];
                if d.rows == 0 {
                    continue; // an empty bucket (its size is public): nothing to query
                }
                let nbits = d.nbits();
                let pos = match owner[b] {
                    Some(x) => self.slots[x].iter().find(|s| s.0 == b).unwrap().1,
                    None => rng.gen_range(0..d.rows),
                };
                let (k0, k1) = dpf::keygen(prg, pos as u64, &[], nbits, rng);
                let t = Instant::now();
                let a0 = dpf::eval_read(prg, &k0, &d.data, d.l);
                t0 += t.elapsed().as_secs_f64();
                let t = Instant::now();
                let a1 = dpf::eval_read(prg, &k1, &d.data, d.l);
                t1 += t.elapsed().as_secs_f64();
                cost.keys += 1;
                cost.rows_scanned += d.rows;
                cost.up_bytes += 2 * key_bytes(nbits);
                cost.down_bytes += 2 * d.l as u64;
                if let Some(x) = owner[b] {
                    got.insert(x, a0.iter().zip(&a1).map(|(p, q)| p ^ q).collect());
                }
            }
            cost.server_s += (t0 + t1) / 2.0;
            todo = left;
        }
        (idx.iter().map(|x| got[x].clone()).collect(), cost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    #[test]
    fn batch_code_and_multi() {
        let prg = dpf::Prg::new();
        let mut rng = StdRng::seed_from_u64(3);
        let mut db = Db::new(1000, 40);
        for i in 0..1000 {
            let v: Vec<u8> = (0..37).map(|_| rng.r#gen()).collect();
            db.set(i, &v);
        }
        let idx: Vec<usize> = (0..60).map(|_| rng.gen_range(0..1000)).collect();
        let (r, _) = read_multi(&prg, &db, &idx, &mut rng);
        for (k, &i) in idx.iter().enumerate() {
            assert_eq!(&r[k][..], db.row(i));
        }
        let mut bc = BatchCode::new(&db, 90, 3);
        let (r, c) = bc.read(&prg, &idx, &mut rng);
        for (k, &i) in idx.iter().enumerate() {
            assert_eq!(&r[k][..], db.row(i));
        }
        assert_eq!(c.rows_scanned, 3000 * c.rounds);
        // growing: rows appended after construction are readable
        let mut g = BatchCode::empty(40, 3, 40);
        let mut gd = Db::new(0, 40);
        for i in 0..300 {
            let v: Vec<u8> = (0..40).map(|k| (i * 7 + k) as u8).collect();
            assert_eq!(g.push(&v), i);
            assert_eq!(gd.push(&v), i);
        }
        let want: Vec<usize> = (0..20).map(|_| rng.gen_range(0..300)).collect();
        let (r, _) = g.read(&prg, &want, &mut rng);
        for (k, &i) in want.iter().enumerate() {
            assert_eq!(&r[k][..], gd.row(i));
        }
        let v = vec![7u8; 40];
        db.set(5, &v);
        bc.set(5, &v);
        let (r, _) = bc.read(&prg, &[5], &mut rng);
        assert_eq!(&r[0][..], db.row(5));
    }
}
