//! Deferred reuse, with an owner resubmitting the folded posting map at
//! every logical epoch. The placement stage only sees physical rows and
//! candidate shares. It receives no deletion requests or real/filler bits.
use super::{Batch, Config, Metrics, Value};
use crate::{
    reads::{Db, Mode, read_mode},
    waves::{K, PROBES, Q, S, WAVES},
};
use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Payload},
};
use bench::dpf;
use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};
use rayon::prelude::*;
use std::time::Instant;

const W: usize = K + Q;
const NONCE: usize = 12;
const TAG: usize = 16;
const LENGTH: usize = 2;

type Addresses = [u32; S];

fn positions(v: &Value, epoch: u32, mu: usize) -> Addresses {
    let mut h = blake3::Hasher::new_keyed(&v.lk);
    h.update(b"deferred/positions");
    h.update(&epoch.to_le_bytes());
    let mut stream = h.finalize_xof();
    std::array::from_fn(|_| {
        let mut block = [0; 4];
        stream.fill(&mut block);
        u32::from_le_bytes(block) & (mu - 1) as u32
    })
}

struct Keys {
    cipher: Aes256Gcm,
    aad: Vec<u8>,
    mask: Vec<u8>,
}
impl Keys {
    fn new(v: &Value, epoch: u32, width: usize) -> Self {
        let mut inner = blake3::Hasher::new_keyed(&v.dk);
        inner.update(b"deferred/inner");
        inner.update(&epoch.to_le_bytes());
        let inner = inner.finalize();
        let cipher = Aes256Gcm::new(inner.as_bytes().into());
        let mut aad = epoch.to_le_bytes().to_vec();
        aad.extend(v.key.bytes());
        let mut mask = vec![0u8; width];
        let mut outer = blake3::Hasher::new_keyed(&v.dk);
        outer.update(b"deferred/mask");
        outer.update(&epoch.to_le_bytes());
        outer.finalize_xof().fill(&mut mask);
        Self { cipher, aad, mask }
    }
    fn xor(&self, row: &mut [u8]) {
        assert_eq!(self.mask.len(), row.len());
        for (x, m) in row.iter_mut().zip(&self.mask) {
            *x ^= m;
        }
    }
    fn seal(&self, data: &[u8], nonce: [u8; NONCE]) -> Vec<u8> {
        let mut pt = vec![0; self.mask.len() - NONCE - TAG];
        pt[..LENGTH].copy_from_slice(&u16::try_from(data.len()).unwrap().to_le_bytes());
        pt[LENGTH..LENGTH + data.len()].copy_from_slice(data);
        let mut row = nonce.to_vec();
        row.extend(
            self.cipher
                .encrypt(
                    &nonce.into(),
                    Payload {
                        msg: &pt,
                        aad: &self.aad,
                    },
                )
                .unwrap(),
        );
        self.xor(&mut row);
        row
    }
    fn open(&self, row: &[u8]) -> Option<Vec<u8>> {
        let mut buf = row.to_vec();
        self.xor(&mut buf);
        let (nonce, ct) = buf.split_at(NONCE);
        let nonce: [u8; NONCE] = nonce.try_into().unwrap();
        let mut pt = self
            .cipher
            .decrypt(
                &nonce.into(),
                Payload {
                    msg: ct,
                    aad: &self.aad,
                },
            )
            .ok()?;
        let n = u16::from_le_bytes(pt[..LENGTH].try_into().unwrap()) as usize;
        if n > pt.len() - LENGTH {
            return None;
        }
        pt.copy_within(LENGTH..LENGTH + n, 0);
        pt.truncate(n);
        Some(pt)
    }
}

#[derive(Default)]
struct Item {
    shares: [Addresses; 2],
    age: usize,
    occupied: bool,
}

#[derive(Default)]
struct Lane {
    item: Item,
    row: Vec<u8>,
}

// Every slot, including a retirement or padding slot, competes for space.
// Only this owner-side function knows which slots are fillers.
fn submit(input: Option<&Value>, epoch: u32, mu: usize, width: usize, seed: [u8; 32]) -> Lane {
    let mut rng = StdRng::from_seed(seed);
    let (addr, row) = match input {
        Some(v) => (
            positions(v, epoch, mu),
            Keys::new(v, epoch, width).seal(&v.data, rng.r#gen()),
        ),
        None => {
            let mut row = vec![0; width];
            rng.fill(row.as_mut_slice());
            (std::array::from_fn(|_| rng.gen_range(0..mu as u32)), row)
        }
    };
    let left: Addresses = std::array::from_fn(|_| rng.gen_range(0..mu as u32));
    let right = std::array::from_fn(|i| addr[i] ^ left[i]);
    Lane {
        item: Item {
            shares: [left, right],
            age: 0,
            occupied: true,
        },
        row,
    }
}

struct Store {
    db: Db,
    buckets: Vec<Item>,
    pending: Vec<Lane>,
    prg: dpf::Prg,
    epoch: u32,
}

impl Store {
    fn new(cfg: &Config, epoch: u32) -> Self {
        assert!(cfg.mu.is_power_of_two() && cfg.mu <= u32::MAX as usize);
        Self {
            db: Db::new(cfg.mu, cfg.bytes + LENGTH + NONCE + TAG),
            buckets: (0..cfg.mu).map(|_| Item::default()).collect(),
            pending: Vec::new(),
            prg: dpf::Prg::new(),
            epoch,
        }
    }

    fn place(
        &mut self,
        mut lanes: Vec<Lane>,
        rng: &mut StdRng,
        m: &mut Metrics,
    ) -> Result<(), &'static str> {
        assert_eq!(lanes.len(), K);
        lanes.append(&mut self.pending);
        lanes.resize_with(W, Lane::default);
        let bits = self.db.nbits() as usize;
        m.owner += 2 * (K * self.db.l + (K * S * bits).div_ceil(8));
        for _ in 0..WAVES {
            // Each server sends exactly one fixed-width vector. Both are
            // determined before any collision or duplicate is resolved.
            let messages: [[u32; W]; 2] = std::array::from_fn(|server| {
                std::array::from_fn(|i| {
                    let x = &lanes[i].item;
                    if x.occupied && x.age < S {
                        x.shares[server][x.age]
                    } else {
                        rng.gen_range(0..self.db.rows as u32)
                    }
                })
            });
            m.rounds += 1;
            m.control += 2 * (W * bits).div_ceil(8);
            let opened: [usize; W] =
                std::array::from_fn(|i| (messages[0][i] ^ messages[1][i]) as usize);
            for (x, p) in lanes.iter_mut().zip(opened) {
                if !x.item.occupied || x.item.age == S {
                    continue;
                }
                x.item.age += 1;
                if x.item.age >= self.buckets[p].age {
                    std::mem::swap(&mut x.item, &mut self.buckets[p]);
                    let at = p * self.db.l;
                    self.db.data[at..at + self.db.l].swap_with_slice(&mut x.row);
                }
            }
        }
        m.probes += PROBES;
        lanes.retain(|x| x.item.occupied);
        m.buffer_peak = m.buffer_peak.max(lanes.len());
        m.exhausted_peak = m
            .exhausted_peak
            .max(lanes.iter().filter(|x| x.item.age == S).count());
        if lanes.len() > Q {
            return Err("buffer-overflow");
        }
        self.pending = lanes;
        Ok(())
    }

    fn insert(
        &mut self,
        values: &[Option<&Value>],
        rng: &mut StdRng,
        m: &mut Metrics,
    ) -> Result<(), &'static str> {
        let jobs: Vec<_> = values.iter().map(|v| (*v, rng.r#gen())).collect();
        let lanes = jobs
            .into_par_iter()
            .map(|(v, seed)| submit(v, self.epoch, self.db.rows, self.db.l, seed))
            .collect();
        self.place(lanes, rng, m)
    }

    // Local correctness oracle, outside the protocol and all timings.
    // Check every snapshot entry, including versions untouched by the replay.
    fn verify_snapshot(&self, setup: &[Value], capacity: usize) {
        assert_eq!(
            self.buckets.iter().filter(|x| x.occupied).count() + self.pending.len(),
            capacity
        );
        setup.par_iter().for_each(|v| {
            let pos = positions(v, self.epoch, self.db.rows);
            let matches = |item: &Item| {
                item.occupied && (0..S).all(|j| item.shares[0][j] ^ item.shares[1][j] == pos[j])
            };
            let keys = Keys::new(v, self.epoch, self.db.l);
            let valid = |row: &[u8]| keys.open(row).as_ref() == Some(&v.data);
            assert!(
                pos.iter()
                    .any(|&i| matches(&self.buckets[i as usize]) && valid(self.db.row(i as usize)))
                    || self
                        .pending
                        .iter()
                        .any(|x| matches(&x.item) && valid(&x.row)),
                "optimized: missing snapshot entry"
            );
        });
    }

    fn search(&self, queries: &[Value], rng: &mut StdRng, m: &mut Metrics) {
        if queries.is_empty() {
            return;
        }
        let now = Instant::now();
        let idx: Vec<_> = queries
            .iter()
            .flat_map(|v| positions(v, self.epoch, self.db.rows).map(|p| p as usize))
            .collect();
        let (rows, cost) = read_mode(&self.prg, &self.db, &idx, rng, Mode::Concurrent);
        let mut aux: Vec<_> = self.pending.iter().map(|x| x.row.clone()).collect();
        aux.resize_with(Q, || vec![0; self.db.l]);
        m.up += cost.up_bytes as usize;
        m.down += cost.down_bytes as usize + Q * self.db.l;
        m.read_rounds += cost.rounds as usize;
        m.server += cost.server_s;
        m.server_wall += cost.pair_wall_s;
        for (v, chunk) in queries.iter().zip(rows.chunks_exact(S)) {
            let keys = Keys::new(v, self.epoch, self.db.l);
            let hits = chunk
                .par_iter()
                .chain(aux.par_iter())
                .filter_map(|row| keys.open(row))
                .map(|msg| {
                    assert_eq!(msg, v.data);
                    1usize
                })
                .sum::<usize>();
            assert!(hits > 0, "optimized: missing current version via DPF");
            m.checked += 1;
        }
        m.read += now.elapsed().as_secs_f64();
    }
}

pub(super) fn run(
    cfg: &Config,
    epoch: u32,
    capacity: usize,
    setup: &[Value],
    batches: &[Batch],
    m: &mut Metrics,
    start: Instant,
    progress: &mut (impl FnMut(usize, &Metrics) + Send),
) -> Result<(), &'static str> {
    if capacity < setup.len()
        || capacity % K != 0
        || capacity + K * batches.len() > cfg.mu * 45 / 100
    {
        return Err("physical-capacity");
    }
    let mut rng = StdRng::seed_from_u64(cfg.seed ^ 0x4445_4645_5252_4544);
    let mut reader = StdRng::seed_from_u64(cfg.seed ^ 622);
    let mut store = Store::new(cfg, epoch);
    let mut base: Vec<_> = setup.iter().map(Some).collect();
    base.resize(capacity, None);
    base.shuffle(&mut rng);
    let mut init = Metrics::default();
    for group in base.chunks_exact(K) {
        store.insert(group, &mut rng, &mut init)?;
    }
    m.row = store.db.l;
    m.aux = Q;
    m.setup_peak = init.buffer_peak;
    m.setup_rounds = init.rounds;
    m.setup_owner = init.owner;
    m.setup_control = init.control;
    m.setup = start.elapsed().as_secs_f64();
    store.verify_snapshot(setup, capacity);
    for (done, batch) in batches.iter().enumerate() {
        let now = Instant::now();
        let inputs: Vec<_> = batch.values.iter().map(Option::as_ref).collect();
        store.insert(&inputs, &mut rng, m)?;
        m.write += now.elapsed().as_secs_f64();
        store.search(&batch.queries, &mut reader, m);
        m.writes += inputs.iter().flatten().count();
        m.replacements += batch.ops.iter().filter(|op| op.kill.is_some()).count();
        progress(done + 1, m);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::{Key, wave};

    fn store(epoch: u32) -> Store {
        Store::new(
            &Config {
                mu: 512,
                bytes: 40,
                seed: 1,
                full: false,
                pir: "frodo".into(),
                t: 8,
                one_s: 4,
                schedule: wave::Schedule::default(),
            },
            epoch,
        )
    }

    fn value(id: u8) -> Value {
        Value {
            key: Key::flat(&[id]),
            lk: [id; 32],
            dk: [id; 32],
            data: vec![id; id as usize % 41],
            pos: vec![],
            tag: id as u64,
        }
    }

    #[test]
    fn repeated_addresses_preserve_every_lane_and_overflow_is_public() {
        let mut table = store(0);
        let width = table.db.l;
        let mut rng = StdRng::seed_from_u64(1);
        let mut m = Metrics::default();
        let collide = || {
            (0..K)
                .map(|i| Lane {
                    item: Item {
                        occupied: true,
                        ..Default::default()
                    },
                    row: vec![i as u8; width],
                })
                .collect()
        };
        table.place(collide(), &mut rng, &mut m).unwrap();
        assert_eq!((m.rounds, table.pending.len()), (4, K - 1));
        assert_eq!(table.buckets[0].age, 4);
        let mut ids = vec![table.db.row(0)[0]];
        ids.extend(table.pending.iter().map(|x| x.row[0]));
        ids.sort();
        assert_eq!(ids, (0..K as u8).collect::<Vec<_>>());
        assert_eq!(
            table.place(collide(), &mut rng, &mut m),
            Err("buffer-overflow")
        );
        assert_eq!(m.rounds, 8);
    }

    #[test]
    fn exhausted_lane_stays_in_buffer_and_is_readable() {
        let mut table = store(0);
        let v = value(40);
        let mut x = submit(Some(&v), 0, table.db.rows, table.db.l, [1; 32]);
        x.item.age = S;
        table.pending.push(x);
        let mut rng = StdRng::seed_from_u64(2);
        let mut m = Metrics::default();
        table.insert(&[None; K], &mut rng, &mut m).unwrap();
        assert_eq!(m.exhausted_peak, 1);
        table.search(&[v], &mut rng, &mut m);
        assert_eq!(
            (m.checked, m.read_rounds, m.down),
            (1, 1, (2 * S + Q) * table.db.l)
        );
    }

    #[test]
    fn delegated_read_survives_another_owners_eviction_and_rebuild() {
        use mkse::uokvs::{OwnerKeys, derive};
        let mut rng = StdRng::seed_from_u64(127);
        // Same label and chunk names, independent namespaces. The reader only
        // keeps Alice's label grant while Carol writes to the shared store.
        let alice = OwnerKeys::random(&mut rng).cap(b"Connecticut");
        let carol = OwnerKeys::random(&mut rng).cap(b"Connecticut");
        let chunk = |grant, i: u64, byte: u8| {
            let key = Key::sub(b"Connecticut", i);
            let (lk, dk) = derive(grant, key.idx);
            Value {
                key,
                lk,
                dk,
                data: vec![byte; 12],
                pos: vec![],
                tag: i,
            }
        };
        let mut table = store(0);
        let mut m = Metrics::default();
        let first: Vec<_> = (0..K as u64).map(|i| chunk(&alice, i, 1)).collect();
        let second: Vec<_> = (0..K as u64).map(|i| chunk(&carol, i, 2)).collect();
        let batch = |items: &[Value], table: &mut Store, rng: &mut StdRng, m: &mut Metrics| {
            table
                .insert(&items.iter().map(Some).collect::<Vec<_>>(), rng, m)
                .unwrap();
        };
        batch(&first, &mut table, &mut rng, &mut m);
        let before = table.db.data.clone();
        batch(&second, &mut table, &mut rng, &mut m);
        assert_eq!(m.rounds, 8);
        let mut both = first.clone();
        both.extend(second.iter().cloned());
        table.verify_snapshot(&both, 2 * K);
        // Find a real eviction, then issue a fresh DPF lookup under the original grant.
        let moved = first
            .iter()
            .find(|v| {
                let keys = Keys::new(v, 0, table.db.l);
                positions(v, 0, table.db.rows).into_iter().any(|i| {
                    let start = i as usize * table.db.l;
                    let row = &before[start..start + table.db.l];
                    keys.open(row).is_some() && table.db.row(i as usize) != row
                })
            })
            .expect("fixture must displace an Alice record");
        let idx = moved.key.idx.unwrap();
        let read = [chunk(&alice, idx, 1), chunk(&carol, idx, 2)];
        let sealed = Keys::new(&read[0], 0, table.db.l).seal(&read[0].data, [7; NONCE]);
        assert_eq!(Keys::new(&read[1], 0, table.db.l).open(&sealed), None);
        table.search(&read, &mut rng, &mut m);
        let mut next = store(1);
        batch(&second, &mut next, &mut rng, &mut m);
        batch(&first, &mut next, &mut rng, &mut m);
        next.verify_snapshot(&both, 2 * K);
        next.search(&read, &mut rng, &mut m);
        assert_eq!((m.checked, m.read_rounds), (4, 2));
    }

    #[test]
    fn retired_rows_move_until_snapshot_and_epoch_keys_change() {
        let mut rng = StdRng::seed_from_u64(3);
        let mut m = Metrics::default();
        let mut table = store(0);
        let entries: Vec<_> = (1..=124).map(value).collect();
        for chunk in entries.chunks_exact(K) {
            let inputs: Vec<_> = chunk.iter().map(Some).collect();
            table.insert(&inputs, &mut rng, &mut m).unwrap();
        }
        table.verify_snapshot(&entries, 124);
        assert_eq!(m.rounds, 16);
        let kept = &entries[93..];
        let mut next = store(1);
        next.insert(&kept.iter().map(Some).collect::<Vec<_>>(), &mut rng, &mut m)
            .unwrap();
        next.verify_snapshot(kept, K);
        let v = &kept[0];
        let keys = Keys::new(v, 0, table.db.l);
        let mut row = keys.seal(&v.data, [5; NONCE]);
        assert_eq!(keys.open(&row), Some(v.data.clone()));
        assert_eq!(Keys::new(v, 1, table.db.l).open(&row), None);
        assert_eq!(Keys::new(&entries[0], 0, table.db.l).open(&row), None);
        row[NONCE] ^= 1;
        assert_eq!(keys.open(&row), None);
        next.search(&kept[..1], &mut rng, &mut m);
        assert_eq!(m.checked, 1);
    }
}
