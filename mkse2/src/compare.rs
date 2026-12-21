//! A common seeded placement workload. Keep the published protocols on
//! their original code paths. Only the wave proposal is a clear model.
use mkse2::waves;

use super::{get, getf};
use mkse::uokvs::{Discipline, Evict, Key, OwnerKeys, Params, Table};
use mkse2::apply::Records;
use mkse2::walk::{Coins, MergeCoins, OpIn, RefTable, SharedTable, WCfg};
use rand::{SeedableRng, rngs::StdRng, seq::index};
use std::collections::HashMap;
use waves::{K, S};

struct Naive {
    reference: RefTable,
    coins: StdRng,
    kills: StdRng,
    online: Option<(SharedTable, Records)>,
    walk_rounds: u64,
    shuffle_rounds: u64,
    merge_rounds: u64,
    probes: usize,
    merges: usize,
}

impl Naive {
    fn new(mu: usize, seed: u64) -> Self {
        Self {
            // Pin the original configuration even if walk-bench defaults change.
            reference: RefTable::new(WCfg {
                mu,
                s: 8,
                alpha: 10,
                t: 8,
                sigma: 64,
                r: 1,
                ring_b: 32,
                productive: false,
                merge_walks: 1,
            }),
            coins: StdRng::seed_from_u64(seed ^ 1),
            kills: StdRng::seed_from_u64(seed ^ 2),
            online: None,
            walk_rounds: 0,
            shuffle_rounds: 0,
            merge_rounds: 0,
            probes: 0,
            merges: 0,
        }
    }

    fn start(&mut self, l: usize, seed: u64) {
        let r = &self.reference;
        let sh = SharedTable::from_ref(r, seed ^ 3);
        // As in walk-bench, materialize pre-existing records on first touch.
        let mut records = Records::new(l, r.cfg.sigma, seed ^ 4);
        records.pad_ring(r.ring.len());
        self.online = Some((sh, records));
    }

    fn op(&mut self, input: &OpIn) -> Result<(), &'static str> {
        let r = &mut self.reference;
        let coins = Coins::draw(&r.cfg, &mut self.coins);
        let expected = r.op(input, &coins);
        if r.ring_overflow > 0 || r.mark_overflow > 0 {
            return Err("ring or mark overflow");
        }
        if let Some((sh, rec)) = &mut self.online {
            let (out, dest, cost) = sh.op(input, &coins, &mut self.kills);
            assert_eq!(expected.revealed, out.revealed);
            assert!(!out.ring_overflow);
            let incoming = input.insert.as_ref().map(|(_, tag)| rec.new_item(*tag));
            let shuffle = rec.apply_op(&mut sh.m, &r.cfg, &out, &dest, incoming, false);
            self.probes += out.revealed.len();
            self.walk_rounds += u64::from(cost.rounds);
            self.shuffle_rounds += u64::from(shuffle.rounds);
        }
        if r.ops.is_multiple_of(r.cfg.ring_b) {
            let coins = MergeCoins::draw(&r.cfg, &mut self.coins);
            let expected = r.merge(&coins);
            if r.stash_overflow > 0 || r.mark_overflow > 0 {
                return Err("stash or mark overflow");
            }
            if let Some((sh, rec)) = &mut self.online {
                let (out, dest, cost) = sh.merge(&coins);
                assert_eq!(expected.revealed, out.revealed);
                let shuffle = rec.apply_merge(&mut sh.m, &out.dset, &dest, false);
                self.probes += out.revealed.len();
                self.merge_rounds += u64::from(cost.rounds + shuffle.rounds);
                self.merges += 1;
            }
        }
        Ok(())
    }

    fn report(&self, batches: usize) {
        let (sh, _) = self.online.as_ref().unwrap();
        sh.check_against(&self.reference, None)
            .expect("naive 2PC vs reference");
        let n = (batches * K) as f64;
        let total = (self.walk_rounds + self.shuffle_rounds + self.merge_rounds) as f64;
        println!(
            "naive backend=original-2pc s=8 alpha=10 sigma=64 ring=32 merges={} probes/op={:.2} walk_rounds/op={:.2} shuffle_rounds/op={:.2} merge_with_shuffle_rounds/op={:.2} rounds/op={:.2} serial_rounds/batch={:.2}",
            self.merges,
            self.probes as f64 / n,
            self.walk_rounds as f64 / n,
            self.shuffle_rounds as f64 / n,
            self.merge_rounds as f64 / n,
            total / n,
            total / batches as f64
        );
    }
}

// Use the same DIP hash key even for a run with the one-server driver
// disabled. A version ID doubles as a unique, nonzero synthetic tag.
fn item(table: &Table, owner: &OwnerKeys, id: u64) -> (Vec<u64>, u64) {
    let (lk, _) = owner.cap(&id.to_le_bytes());
    (
        (0..S).map(|j| table.hpos(&lk, j as u8) as u64).collect(),
        id,
    )
}

pub fn run(a: &HashMap<String, String>) {
    for k in a.keys() {
        assert!(
            matches!(
                k.as_str(),
                "variant" | "mu" | "load" | "batches" | "L" | "seed" | "one_s"
            ),
            "unknown compare argument {k}"
        );
    }
    let variant = a.get("variant").map(String::as_str).unwrap_or("all");
    assert!(
        matches!(variant, "all" | "naive" | "one-server" | "waves"),
        "unknown variant {variant}"
    );
    let mu = get(a, "mu", 1024);
    let load = getf(a, "load", 0.45);
    let n = (mu as f64 * load) as usize;
    let batches = get(a, "batches", 2);
    let seed = get(a, "seed", 1) as u64;
    let l = get(a, "L", 256);
    let s = get(a, "one_s", 4);
    assert!(
        n >= K && load <= 1.0 && batches > 0 && l > 0,
        "need at least {K} live keys, load <= 1, batches and L positive"
    );
    let mut workload = StdRng::seed_from_u64(seed);
    let mut local = StdRng::seed_from_u64(seed ^ 5);
    let mut pads = StdRng::seed_from_u64(seed ^ 6);
    let owner = OwnerKeys::random(&mut local);
    let mut table = Table::new(
        Params {
            mu,
            p: 1,
            s,
            alpha: 20,
            sigma: 16,
            evict: Evict::Bfs,
            disc: Discipline::Paper,
            bfs_max_branch: 2,
            bfs_max_depth: 64,
            val_len: 8,
        },
        &mut local,
    );
    let mut one = matches!(variant, "all" | "one-server");
    let mut naive = matches!(variant, "all" | "naive").then(|| Naive::new(mu, seed));
    let mut wave = matches!(variant, "all" | "waves").then(|| waves::Table::new(mu));
    let mut live: Vec<u64> = (1..=n as u64).collect();
    let mut one_probes = 0;
    let setup = n.div_ceil(K);
    println!(
        "# compare mu={mu} live={n} K={K} batches={batches} seed={seed} L={l} full replacements, setup excluded"
    );
    for step in 0..setup + batches {
        let filling = step < setup;
        if step == setup
            && let Some(walk) = &mut naive
        {
            walk.start(l, seed);
        }
        // Choose distinct old versions before introducing any new versions.
        let changes: Vec<_> = if filling {
            live[step * K..n.min((step + 1) * K)]
                .iter()
                .map(|&id| (None, id))
                .collect()
        } else {
            index::sample(&mut workload, n, K)
                .into_iter()
                .enumerate()
                .map(|(j, i)| {
                    let id = (n + (step - setup) * K + j + 1) as u64;
                    (Some(std::mem::replace(&mut live[i], id)), id)
                })
                .collect()
        };
        let mut inputs = Vec::with_capacity(K);
        for (old, new) in changes {
            if one {
                if let Some(id) = old {
                    assert!(table.remove(&Key::flat(&id.to_le_bytes())));
                }
                let label = new.to_le_bytes();
                let (lk, dk) = owner.cap(&label);
                let out = table.insert(&Key::flat(&label), lk, dk, label.to_vec(), &mut local);
                if !filling {
                    one_probes += out.accessed.len();
                }
                if out.overflow {
                    println!(
                        "one-server failed=stash-overflow step={} setup_steps={setup}",
                        step + 1
                    );
                    one = false;
                }
            }
            if naive.is_some() || wave.is_some() {
                let input = OpIn {
                    kill: old.map(|id| item(&table, &owner, id)),
                    insert: Some(item(&table, &owner, new)),
                    no_kill_slot: filling,
                };
                if let Some(walk) = &mut naive
                    && let Err(reason) = walk.op(&input)
                {
                    println!(
                        "naive failed={reason} step={} setup_steps={setup}",
                        step + 1
                    );
                    naive = None;
                }
                inputs.push(input);
            }
        }
        if let Some(t) = &mut wave
            && let Err(reason) = t.batch(&inputs, &mut pads)
        {
            println!(
                "waves failed={reason} step={} setup_steps={setup}",
                step + 1
            );
            wave = None;
        }
        if !one && naive.is_none() && wave.is_none() {
            return;
        }
    }
    if let Some(walk) = naive {
        walk.report(batches);
    }
    if one {
        for id in &live {
            let label = id.to_le_bytes();
            let (lk, _) = owner.cap(&label);
            assert_eq!(
                table.lookup(&Key::flat(&label), &lk),
                Some((label.to_vec(), false))
            );
        }
        println!(
            "one-server backend=owner-bfs s={s} alpha=20 sigma=16 peak_stash={} probes/op={:.2} interserver_rounds/op=0",
            table.stash_peak,
            one_probes as f64 / (batches * K) as f64
        );
    }
    if let Some(t) = wave {
        for id in live {
            let (cand, tag) = item(&table, &owner, id);
            assert!(t.contains(&cand, tag), "missing live version {id}");
        }
        println!(
            "waves backend=clear-model s={S} waves={} Q={} peak_buffer={} probes/batch={} rounds=unmeasured",
            waves::WAVES,
            waves::Q,
            t.peak,
            waves::PROBES
        );
    }
}
