//! Wire-format R2 records. The very same bytes that are refreshed and
//! routed are queried by DPF. A scalar-only mode isolates the DEM cost.
#[cfg(feature = "class-group")]
use super::kem::{self, LOCAL};
use super::{Metrics, Value};
use crate::{
    apply::Gens,
    reads::{Db, Mode, read_mode},
};
use bench::dpf;
use curve25519_dalek::{
    ristretto::{CompressedRistretto, RistrettoPoint},
    scalar::Scalar,
};
use rand::{Rng, rngs::StdRng};
use rayon::prelude::*;
use std::time::Instant;

// Draw the same coins in the same order as the serial evaluator, including
// dummy payloads. Scheduling only affects when the independent work runs.
struct SealInput {
    sigma: Scalar,
    pt: Vec<u8>,
    #[cfg(feature = "class-group")]
    key_seed: Option<([u8; 32], u128)>,
}

struct RefreshInput {
    delta: Scalar,
    #[cfg(feature = "class-group")]
    coins: Option<kem::RefreshCoins>,
}

const CHUNK: usize = 29;
fn encode(bytes: &[u8]) -> RistrettoPoint {
    let mut b = [0; 32];
    b[2..2 + bytes.len()].copy_from_slice(bytes);
    // Canonical nonnegative encodings have low bit zero.
    for i in 0..=32767u16 {
        b[..2].copy_from_slice(&(2 * i).to_le_bytes());
        if let Some(p) = CompressedRistretto(b).decompress() {
            return p;
        }
    }
    panic!("could not encode Ristretto chunk")
}
fn point(b: &[u8]) -> RistrettoPoint {
    CompressedRistretto(b.try_into().unwrap())
        .decompress()
        .unwrap()
}

struct Codec {
    g: Gens,
    prefix: usize,
}
impl Codec {
    fn new(payload: usize, full: bool) -> Self {
        let g = Gens::new((payload + 18).div_ceil(CHUNK));
        #[cfg(feature = "class-group")]
        if full {
            return Self {
                g,
                prefix: super::kem::SIZE,
            };
        }
        assert!(
            !full,
            "build mkse2 with --features class-group for kem=class-group"
        );
        Self { g, prefix: 32 }
    }
    fn size(&self) -> usize {
        self.prefix + 32 * self.g.l()
    }
    fn prepare(&self, value: Option<&Value>, rng: &mut StdRng) -> SealInput {
        let sigma = Scalar::random(rng);
        #[cfg(feature = "class-group")]
        let key_seed = (self.prefix == kem::SIZE)
            .then(|| (value.map_or_else(|| rng.r#gen(), |v| v.dk), rng.r#gen()));
        let mut pt = vec![0; self.g.l() * CHUNK];
        if let Some(v) = value {
            pt[..16].copy_from_slice(&blake3::keyed_hash(&v.dk, &v.data).as_bytes()[..16]);
            pt[16..18].copy_from_slice(&u16::try_from(v.data.len()).unwrap().to_le_bytes());
            pt[18..18 + v.data.len()].copy_from_slice(&v.data);
        } else {
            rng.fill(pt.as_mut_slice());
        }
        SealInput {
            sigma,
            pt,
            #[cfg(feature = "class-group")]
            key_seed,
        }
    }

    fn seal(&self, job: SealInput) -> Vec<u8> {
        let mut out = vec![0; self.size()];
        let (header, body) = out.split_at_mut(self.prefix);
        let sigma = job.sigma;
        #[cfg(feature = "class-group")]
        if let Some((dk, seed)) = job.key_seed {
            LOCAL.with(|k| k.seal(&dk, sigma, header, seed));
        }
        if self.prefix == 32 {
            header.copy_from_slice(&sigma.to_bytes());
        }
        let pt = job.pt;
        for ((src, dst), g) in pt
            .chunks(CHUNK)
            .zip(body.chunks_exact_mut(32))
            .zip(&self.g.tables)
        {
            dst.copy_from_slice(&(encode(src) + g * &sigma).compress().to_bytes());
        }
        out
    }
    fn seal_many<'a>(
        &self,
        values: impl IntoIterator<Item = Option<&'a Value>>,
        rng: &mut StdRng,
    ) -> Vec<Vec<u8>> {
        let inputs: Vec<_> = values.into_iter().map(|v| self.prepare(v, rng)).collect();
        inputs.into_par_iter().map(|job| self.seal(job)).collect()
    }

    fn refresh_input(&self, rng: &mut StdRng) -> RefreshInput {
        RefreshInput {
            delta: Scalar::random(rng),
            #[cfg(feature = "class-group")]
            coins: (self.prefix == kem::SIZE).then(|| LOCAL.with(|k| k.coins(rng))),
        }
    }

    fn refresh(&self, row: &mut [u8], job: RefreshInput, split: bool) {
        let delta = job.delta;
        let (header, body) = row.split_at_mut(self.prefix);
        #[cfg(feature = "class-group")]
        if let Some(coins) = job.coins {
            if split {
                rayon::join(
                    || kem::Kem::refresh(header, delta, &coins, true),
                    || self.refresh_body(body, delta),
                );
                return;
            }
            kem::Kem::refresh(header, delta, &coins, false);
        }
        #[cfg(not(feature = "class-group"))]
        let _ = split;
        if self.prefix == 32 {
            let s = Scalar::from_bytes_mod_order(header.try_into().unwrap());
            header.copy_from_slice(&(s + delta).to_bytes());
        }
        self.refresh_body(body, delta);
    }

    fn refresh_body(&self, body: &mut [u8], delta: Scalar) {
        for (dst, g) in body.chunks_exact_mut(32).zip(&self.g.tables) {
            let p = point(dst) + g * &delta;
            dst.copy_from_slice(&p.compress().to_bytes());
        }
    }
    fn open(
        &self,
        row: &[u8],
        dk: &[u8; 32],
        #[cfg(feature = "class-group")] kem_work: &mut f64,
        #[cfg(feature = "class-group")] sk: Option<&[u8]>,
    ) -> Option<Vec<u8>> {
        let (header, body) = row.split_at(self.prefix);
        let debug = || Scalar::from_bytes_mod_order(header.try_into().unwrap());
        #[cfg(feature = "class-group")]
        let s = match sk {
            Some(key) => {
                let now = Instant::now();
                let recovered = LOCAL.with(|k| k.open(header, key));
                *kem_work += now.elapsed().as_secs_f64();
                recovered?
            }
            None => debug(),
        };
        #[cfg(not(feature = "class-group"))]
        let s = debug();
        let mut pt = Vec::with_capacity(self.g.l() * CHUNK);
        for (src, g) in body.chunks_exact(32).zip(&self.g.tables) {
            let p = point(src) - g * &s;
            pt.extend_from_slice(&p.compress().as_bytes()[2..31]);
        }
        let n = u16::from_le_bytes(pt[16..18].try_into().unwrap()) as usize;
        let data = pt.get(18..18 + n)?;
        (blake3::keyed_hash(dk, data).as_bytes()[..16] == pt[..16]).then(|| data.to_vec())
    }
}

pub struct Vault {
    pub db: Db,
    pub buffer: Vec<Vec<u8>>,
    pub ring: Vec<Vec<u8>>,
    pads: Vec<Vec<u8>>,
    codec: Codec,
    prg: dpf::Prg,
}
impl Vault {
    pub fn new<'a>(
        mu: usize,
        bytes: usize,
        full: bool,
        extra: usize,
        mut setup: impl Iterator<Item = Option<&'a Value>>,
        rng: &mut StdRng,
    ) -> Self {
        let codec = Codec::new(bytes, full);
        let mut db = Db::new(mu, codec.size());
        let mut rest = vec![];
        // Bound transient plaintext and ciphertext storage even on a large trace.
        let mut index = 0;
        loop {
            let block = codec.seal_many(setup.by_ref().take(1024), rng);
            if block.is_empty() {
                break;
            }
            for row in block {
                if index < mu {
                    db.set(index, &row);
                } else {
                    rest.push(row);
                }
                index += 1;
            }
            if index % (1 << 20) == 0 && index <= mu {
                eprintln!("encrypted {index}/{mu} table rows");
            }
        }
        assert!(index >= mu);
        let pads = codec.seal_many(std::iter::repeat_n(None, extra), rng);
        Self {
            db,
            buffer: rest,
            ring: vec![],
            pads,
            codec,
            prg: dpf::Prg::new(),
        }
    }
    pub fn seal_many<'a>(
        &self,
        values: impl IntoIterator<Item = Option<&'a Value>>,
        rng: &mut StdRng,
    ) -> Vec<Vec<u8>> {
        self.codec.seal_many(values, rng)
    }
    pub fn shuffle(
        &self,
        mut list: Vec<Vec<u8>>,
        perms: [Vec<usize>; 2],
        tau: &[usize],
        m: &mut Metrics,
        rng: &mut StdRng,
    ) -> Vec<Vec<u8>> {
        let start = Instant::now();
        for perm in perms {
            assert_eq!(perm.len(), list.len());
            let jobs: Vec<_> = (0..list.len())
                .map(|_| self.codec.refresh_input(rng))
                .collect();
            let split = list.len() * 2 <= rayon::current_num_threads();
            list.par_iter_mut()
                .zip_eq(jobs)
                .for_each(|(row, job)| self.codec.refresh(row, job, split));
            // Complete one server's refresh and permutation before starting
            // the next. Neither scheduling nor thread count changes routing.
            let mut next = vec![vec![]; list.len()];
            for (row, i) in list.into_iter().zip(perm) {
                next[i] = row;
            }
            m.refreshes += next.len();
            m.record += next.len() * self.db.l;
            list = next;
        }
        m.refresh += start.elapsed().as_secs_f64();
        tau.iter()
            .map(|&j| {
                let v = std::mem::take(&mut list[j]);
                assert_eq!(v.len(), self.db.l);
                v
            })
            .collect()
    }

    pub(super) fn aux_rows(&self) -> usize {
        self.buffer.len() + self.pads.len()
    }

    // The visible stash plus padded ring travels once alongside the entire
    // candidate vector. No dependent query follows the trial decryptions.
    pub fn search(&self, queries: &[&Value], m: &mut Metrics, rng: &mut StdRng) {
        self.search_mode(queries, m, rng, Mode::Concurrent);
    }

    pub(super) fn search_mode(
        &self,
        queries: &[&Value],
        m: &mut Metrics,
        rng: &mut StdRng,
        mode: Mode,
    ) {
        let start = Instant::now();
        let idx: Vec<_> = queries
            .iter()
            .flat_map(|v| v.pos.iter().map(|&i| i as usize))
            .collect();
        let (rows, cost) = read_mode(&self.prg, &self.db, &idx, rng, mode);
        let aux: Vec<_> = self
            .buffer
            .iter()
            .chain(&self.ring)
            .chain(self.pads.iter().skip(self.ring.len()))
            .cloned()
            .collect();
        m.up += cost.up_bytes as usize;
        m.down += cost.down_bytes as usize + aux.len() * self.db.l;
        m.server += cost.server_s;
        m.server_wall += cost.pair_wall_s;
        for (t, dt) in m.party_s.iter_mut().zip(cost.party_s) {
            *t += dt;
        }
        m.read_rounds += cost.rounds as usize;
        for (v, group) in queries.iter().zip(rows.chunks_exact(crate::waves::S)) {
            let derive = Instant::now();
            #[cfg(feature = "class-group")]
            let sk = (self.codec.prefix == kem::SIZE).then(|| LOCAL.with(|k| k.reader(&v.dk)));
            m.reader_key += derive.elapsed().as_secs_f64();
            let open = Instant::now();
            // Check every candidate and every auxiliary row even on a hit.
            let (hits, kem_work) = group
                .par_iter()
                .chain(aux.par_iter())
                .map(|row| {
                    #[cfg(feature = "class-group")]
                    let mut work = 0.0;
                    #[cfg(not(feature = "class-group"))]
                    let work = 0.0;
                    let data = self.codec.open(
                        row,
                        &v.dk,
                        #[cfg(feature = "class-group")]
                        &mut work,
                        #[cfg(feature = "class-group")]
                        sk.as_deref(),
                    );
                    if let Some(data) = data {
                        assert_eq!(data, v.data);
                        (1, work)
                    } else {
                        (0, work)
                    }
                })
                .reduce(|| (0usize, 0.0), |(na, a), (nb, b)| (na + nb, a + b));
            m.kem_work += kem_work;
            assert!(hits > 0, "missing version via DPF");
            m.client_open += open.elapsed().as_secs_f64();
            m.checked += 1;
        }
        m.read += start.elapsed().as_secs_f64();
    }
}

#[cfg(all(test, feature = "class-group"))]
mod tests {
    use super::*;
    use rand::SeedableRng;

    #[test]
    fn workers_preserve_records_routing_and_coins() {
        let run = |threads| {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            pool.install(|| {
                let mut rng = StdRng::seed_from_u64(218);
                let val = Value {
                    key: mkse::uokvs::Key::sub(b"test", 3),
                    lk: [1; 32],
                    dk: [2; 32],
                    data: vec![6; 32],
                    pos: vec![0; 8],
                    tag: 5,
                };
                let vault = Vault::new(2, 32, true, 1, [Some(&val), None].into_iter(), &mut rng);
                let mut rows = vec![vault.db.row(0).to_vec(), vault.db.row(1).to_vec()];
                rows.extend(vault.seal_many([None, Some(&val)], &mut rng));
                let mut m = Metrics::default();
                let shuffled = vault.shuffle(
                    rows,
                    [vec![1, 2, 0, 3], vec![1, 3, 2, 0]],
                    &[3, 2, 1, 0],
                    &mut m,
                    &mut rng,
                );
                assert_eq!(m.refreshes, 8);
                let key = LOCAL.with(|k| k.reader(&val.dk));
                for (i, row) in shuffled.iter().enumerate() {
                    let opened = vault.codec.open(row, &val.dk, &mut 0.0, Some(&key));
                    assert_eq!(opened, (i == 0 || i == 3).then(|| val.data.clone()));
                }
                assert_ne!(shuffled[0], shuffled[3]);
                (vault.db.data, vault.pads, shuffled, rng.r#gen::<u64>())
            })
        };
        // Four workers take the whole-row path. Eight also split each header.
        let serial = run(1);
        assert_eq!(serial, run(4));
        assert_eq!(serial, run(8));
    }
}
