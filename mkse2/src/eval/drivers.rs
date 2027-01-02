use super::{records::Vault, *};
use crate::{
    apply,
    walk::{Coins, MergeCoins, PItem, RefTable, SharedTable, WCfg},
    waves::{self, PROBES, Q},
};
use mkse::pir_backend::Pir;
use rand::seq::SliceRandom;

type Result = std::result::Result<(), &'static str>;

type OneBase = (Table, Pir, Vec<u8>, StdRng, HashMap<u64, Key>);

pub(super) fn one_setup(
    cfg: &Config,
    setup: &[Value],
    m: &mut Metrics,
) -> std::result::Result<OneBase, &'static str> {
    build_one(cfg, setup, m, OnePolicy::Original)
}

#[derive(Clone, Copy)]
pub(super) enum OnePolicy {
    Original,
    Reuse(usize),
    Keep(usize),
}

// Same filler namespace and random lookup/decryption keys as MkseLog.
// Disjoint counter ranges for setup and the subsequent batches.
fn filler(i: usize, rng: &mut StdRng) -> (Key, ([u8; 32], [u8; 32]), Vec<u8>) {
    (
        Key::sub(b"\0filler", i as u64 + 1),
        (rng.r#gen(), rng.r#gen()),
        vec![],
    )
}

fn build_one(
    cfg: &Config,
    setup: &[Value],
    m: &mut Metrics,
    policy: OnePolicy,
) -> std::result::Result<OneBase, &'static str> {
    let (mut table, _) = cfg.layout();
    let mut rng = StdRng::seed_from_u64(cfg.seed ^ 314);
    let mut keys = HashMap::new();
    m.row = table.prm.bucket_bytes();
    m.aux = table.prm.sigma;
    if let OnePolicy::Keep(cap) | OnePolicy::Reuse(cap) = policy {
        if setup.len() > cap {
            return Err("snapshot-capacity");
        }
        let mut entries = Vec::with_capacity(cap);
        for v in setup {
            entries.push((v.key.clone(), (v.lk, v.dk), v.data.clone()));
            if matches!(policy, OnePolicy::Reuse(_)) {
                keys.insert(v.tag, v.key.clone());
            }
        }
        let mut padding = vec![];
        for i in setup.len()..cap {
            let entry = filler(i, &mut rng);
            padding.push(entry.0.clone());
            entries.push(entry);
        }
        entries.shuffle(&mut rng);
        table.encode(entries, &mut rng);
        if table.halted || table.overflow != 0 {
            return Err("setup-stash-overflow");
        }
        assert_eq!(table.len(), cap);
        if matches!(policy, OnePolicy::Reuse(_)) {
            for key in padding {
                assert!(table.remove(&key));
            }
            assert_eq!(table.len(), setup.len());
        }
        m.setup_peak = table.stash_peak;
    } else {
        for v in setup {
            if table
                .insert(&v.key, v.lk, v.dk, v.data.clone(), &mut rng)
                .overflow
            {
                return Err("setup-stash-overflow");
            }
            keys.insert(v.tag, v.key.clone());
        }
    }
    let (pir, _) = Pir::new(&cfg.pir, &table.encrypt_all(&mut rng), m.row);
    let stash = table.encrypt_stash(&mut rng);
    m.state = pir.client_state_bytes();
    Ok((table, pir, stash, rng, keys))
}

pub(super) fn query_one(
    cfg: &Config,
    table: &Table,
    pir: &mut Pir,
    stash: &[u8],
    queries: &[Value],
    m: &mut Metrics,
) {
    let now = Instant::now();
    let idx: Vec<_> = queries
        .iter()
        .flat_map(|v| table.candidates(&v.lk))
        .collect();
    let (cost, rows) = pir.query_batch_w(&idx, 8);
    assert_eq!(idx.len(), rows.len());
    m.up += cost.upload_bytes;
    m.down += cost.download_bytes + stash.len();
    m.server += cost.server_ms * 0.001;
    m.read_rounds += 1;
    m.party_s[0] += cost.server_ms * 0.001;
    m.server_wall += cost.server_ms * 0.001;
    let open = Instant::now();
    for (v, candidates) in queries.iter().zip(rows.chunks_exact(cfg.one_s)) {
        let mut found = false;
        for slot in candidates
            .iter()
            .map(Vec::as_slice)
            .chain(stash.chunks_exact(m.row))
        {
            if let Some((bytes, _, tomb)) = table.decrypt_slot(slot, &v.dk) {
                assert!(!tomb);
                assert_eq!(bytes, v.data);
                found = true;
            }
        }
        assert!(found, "missing version via one-server PIR");
        m.checked += 1;
    }
    m.client_open += open.elapsed().as_secs_f64();
    m.read += now.elapsed().as_secs_f64();
}

pub(super) fn one(
    cfg: &Config,
    policy: OnePolicy,
    setup: &[Value],
    batches: &[Batch],
    m: &mut Metrics,
    start: Instant,
    progress: &mut (impl FnMut(usize, &Metrics) + Send),
) -> Result {
    let (mut table, mut pir, mut stash, mut rng, mut keys) = build_one(cfg, setup, m, policy)?;
    m.setup = start.elapsed().as_secs_f64();
    let keep = matches!(policy, OnePolicy::Keep(_));
    if !matches!(policy, OnePolicy::Original) {
        for v in setup {
            assert_eq!(table.lookup(&v.key, &v.lk), Some((v.data.clone(), false)));
        }
    }
    for (done, batch) in batches.iter().enumerate() {
        progress(done, m);
        let now = Instant::now();
        for (slot, (op, value)) in batch.ops.iter().zip(&batch.values).enumerate() {
            if !keep && let Some((_, h)) = &op.kill {
                assert!(table.remove(&keys.remove(h).unwrap()));
            }
            let out = if let Some(v) = value {
                if !keep {
                    keys.insert(v.tag, v.key.clone());
                }
                table.insert(&v.key, v.lk, v.dk, v.data.clone(), &mut rng)
            } else if let OnePolicy::Keep(cap) = policy {
                let (key, (lk, dk), data) = filler(cap + done * K + slot, &mut rng);
                table.insert(&key, lk, dk, data, &mut rng)
            } else {
                table.dummy(&mut rng)
            };
            if out.overflow {
                return Err("stash-overflow");
            }
            let updates: Vec<_> = out
                .accessed
                .iter()
                .map(|&p| (p, table.encrypt_bucket(p, &mut rng)))
                .collect();
            stash = table.encrypt_stash(&mut rng);
            m.probes += updates.len();
            m.owner += table.op_upload_bytes(&out);
            m.hint += pir.update_rows(&updates).client_bytes_packed;
        }
        m.write += now.elapsed().as_secs_f64();
        if let OnePolicy::Keep(cap) = policy {
            assert_eq!(table.len(), cap + (done + 1) * K);
        } else if matches!(policy, OnePolicy::Reuse(_)) {
            assert_eq!(table.len(), batch.live);
        }
        m.buffer_peak = table.stash_peak;
        if batch.queries.is_empty() {
            continue;
        }
        query_one(cfg, &table, &mut pir, &stash, &batch.queries, m);
    }
    Ok(())
}

fn fill(v: &Value) -> OpIn {
    OpIn {
        insert: Some(v.item()),
        kill: None,
        no_kill_slot: true,
    }
}

fn initial(
    cfg: &Config,
    setup: &[Value],
    rows: impl Iterator<Item = PItem>,
    extra: usize,
    rng: &mut StdRng,
) -> Vault {
    let values: HashMap<_, _> = setup.iter().map(|x| (x.tag, x)).collect();
    let initial = rows.map(|x| x.real.then(|| values[&x.tag]));
    Vault::new(cfg.mu, cfg.bytes, cfg.full, extra, initial, rng)
}

fn walk_setup(
    cfg: &Config,
    setup: &[Value],
) -> std::result::Result<(WCfg, RefTable, StdRng), &'static str> {
    let mut coins = StdRng::seed_from_u64(cfg.seed ^ 1);
    let cf = WCfg {
        mu: cfg.mu,
        s: S,
        t: cfg.t,
        alpha: 10,
        sigma: 64,
        r: 1,
        ring_b: 32,
        productive: false,
        merge_walks: 1,
    };
    let mut r = RefTable::new(cf.clone());
    for v in setup {
        r.op(&fill(v), &Coins::draw(&cf, &mut coins));
        if r.ops.is_multiple_of(cf.ring_b) {
            r.merge(&MergeCoins::draw(&cf, &mut coins));
        }
        if r.ring_overflow + r.stash_overflow > 0 {
            return Err("setup-overflow");
        }
    }
    Ok((cf, r, coins))
}

// Use the same seeded control choices as the encrypted walk. Report an
// overflow explicitly, even when the eventual timed run stops before it.
pub(super) fn walk_prefix(
    cfg: &Config,
    setup: &[Value],
    batches: &[Batch],
) -> (usize, &'static str) {
    let (cf, mut r, mut coins) = match walk_setup(cfg, setup) {
        Ok(parts) => parts,
        Err(reason) => return (0, reason),
    };
    for (i, batch) in batches.iter().enumerate() {
        for op in &batch.ops {
            r.op(op, &Coins::draw(&cf, &mut coins));
            if r.ring_overflow > 0 {
                return (i, "ring-overflow");
            }
            if r.mark_overflow > 0 {
                return (i, "mark-overflow");
            }
            if r.ops.is_multiple_of(cf.ring_b) {
                r.merge(&MergeCoins::draw(&cf, &mut coins));
                if r.stash_overflow > 0 {
                    return (i, "stash-overflow");
                }
                if r.mark_overflow > 0 {
                    return (i, "mark-overflow");
                }
            }
        }
    }
    (batches.len(), "ok")
}

fn walk_vault(cfg: &Config, setup: &[Value], cf: &WCfg, r: &RefTable, rng: &mut StdRng) -> Vault {
    let mut vault = initial(
        cfg,
        setup,
        r.bk.iter().chain(&r.stash).chain(&r.ring).cloned(),
        cf.ring_b,
        rng,
    );
    vault.ring = vault.buffer.split_off(cf.sigma);
    vault
}

fn wave_setup(
    cfg: &Config,
    setup: &[Value],
    rng: &mut StdRng,
) -> std::result::Result<waves::Table, &'static str> {
    let mut reference = waves::Table::new(cfg.mu);
    for chunk in setup.chunks(K) {
        reference.batch(&chunk.iter().map(fill).collect::<Vec<_>>(), rng)?;
    }
    Ok(reference)
}

fn wave_vault(
    cfg: &Config,
    setup: &[Value],
    reference: &waves::Table,
    records: &mut StdRng,
) -> Vault {
    let rows = reference
        .buckets
        .iter()
        .chain(&reference.pending)
        .cloned()
        .chain(std::iter::repeat_with(|| PItem::dummy(S, 0)))
        .take(cfg.mu + Q);
    initial(cfg, setup, rows, 0, records)
}

// Static encrypted layouts only. No online controller, updates or replay.
pub(super) fn static_vault(cfg: &Config, setup: &[Value], naive: bool) -> Vault {
    let mut records = StdRng::seed_from_u64(cfg.seed ^ 4);
    if naive {
        let (cf, table, _) = walk_setup(cfg, setup).expect("walk setup");
        walk_vault(cfg, setup, &cf, &table, &mut records)
    } else {
        let reference =
            wave_setup(cfg, setup, &mut StdRng::seed_from_u64(cfg.seed ^ 6)).expect("waves setup");
        wave_vault(cfg, setup, &reference, &mut records)
    }
}

pub(super) fn naive(
    cfg: &Config,
    setup: &[Value],
    batches: &[Batch],
    m: &mut Metrics,
    start: Instant,
    progress: &mut (impl FnMut(usize, &Metrics) + Send),
) -> Result {
    let mut rng = StdRng::seed_from_u64(cfg.seed ^ 4);
    let mut kills = StdRng::seed_from_u64(cfg.seed ^ 2);
    let (cf, mut r, mut coins) = walk_setup(cfg, setup)?;
    let mut sh = SharedTable::from_ref(&r, cfg.seed ^ 3);
    let mut vault = walk_vault(cfg, setup, &cf, &r, &mut rng);
    let mut reader = StdRng::seed_from_u64(cfg.seed ^ 622);
    m.row = vault.db.l;
    m.aux = cf.sigma + cf.ring_b;
    m.setup = start.elapsed().as_secs_f64();
    let base = sh.m.st.clone();
    for (done, batch) in batches.iter().enumerate() {
        progress(done, m);
        let now = Instant::now();
        for (op, value) in batch.ops.iter().zip(&batch.values) {
            let coin = Coins::draw(&cf, &mut coins);
            let expected = r.op(op, &coin);
            if r.ring_overflow > 0 {
                return Err("ring-overflow");
            }
            if r.mark_overflow > 0 {
                return Err("mark-overflow");
            }
            let (out, dest, cost) = sh.op(op, &coin, &mut kills);
            assert_eq!(out.revealed, expected.revealed);
            assert_eq!(out.dset, expected.dset);
            m.probes += out.revealed.len();
            m.dpf += cost.dpf_s;
            m.owner += cost.owner_bytes as usize + 2 * m.row;
            let mut src: Vec<_> = out.dset.iter().map(|&p| vault.db.row(p).to_vec()).collect();
            let mut cols: Vec<_> = (0..src.len()).collect();
            src.extend(vault.seal_many([value.as_ref(), None], &mut rng));
            cols.push(cf.alpha);
            cols.push(cf.alpha + 1 + cf.sigma);
            let (a, b, tau, ctl) = apply::routing(&mut sh.m, &cols, &dest, &mut rng);
            m.control += (cost.st.bytes + ctl.ctl_bytes) as usize;
            m.rounds += (cost.rounds + ctl.rounds) as usize;
            let mut rows = vault.shuffle(src, [a, b], &tau, m, &mut rng).into_iter();
            for p in out.dset {
                vault.db.set(p, &rows.next().unwrap());
            }
            vault.ring.extend(rows);
            assert_eq!(vault.ring.len(), r.ring.len());
            if r.ops.is_multiple_of(cf.ring_b) {
                let coin = MergeCoins::draw(&cf, &mut coins);
                let expected = r.merge(&coin);
                if r.stash_overflow > 0 {
                    return Err("stash-overflow");
                }
                if r.mark_overflow > 0 {
                    return Err("mark-overflow");
                }
                let (out, dest, cost) = sh.merge(&coin);
                assert_eq!(out.revealed, expected.revealed);
                assert_eq!(out.dset, expected.dset);
                m.merges += 1;
                m.probes += out.revealed.len();
                let mut src = std::mem::take(&mut vault.buffer);
                src.append(&mut vault.ring);
                src.extend(out.dset.iter().map(|&p| vault.db.row(p).to_vec()));
                let cols: Vec<_> = (0..src.len()).collect();
                let (a, b, tau, ctl) = apply::routing(&mut sh.m, &cols, &dest, &mut rng);
                m.control += (cost.st.bytes + ctl.ctl_bytes) as usize;
                m.rounds += (cost.rounds + ctl.rounds) as usize;
                let mut rows = vault.shuffle(src, [a, b], &tau, m, &mut rng);
                for (p, v) in out.dset.into_iter().zip(rows.drain(cf.sigma..)) {
                    vault.db.set(p, &v);
                }
                vault.buffer = rows;
            }
        }
        m.write += now.elapsed().as_secs_f64();
        sh.check_against(&r, None).unwrap();
        if !batch.queries.is_empty() {
            vault.search(&batch.queries.iter().collect::<Vec<_>>(), m, &mut reader);
        }
    }
    let st = sh.m.st.minus(&base);
    m.triples = st.mults;
    m.ands = st.ands;
    m.dabits = st.dabits;
    m.edabits = st.edabits;
    Ok(())
}

pub(super) fn waves(
    cfg: &Config,
    setup: &[Value],
    batches: &[Batch],
    m: &mut Metrics,
    start: Instant,
    progress: &mut (impl FnMut(usize, &Metrics) + Send),
) -> Result {
    let mut rng = StdRng::seed_from_u64(cfg.seed ^ 6);
    let mut reference = wave_setup(cfg, setup, &mut rng)?;
    m.setup_peak = reference.peak;
    reference.peak = 0;
    let mut ctrl = wave::Controller::new(&reference, cfg.t, cfg.schedule, &mut rng);
    let mut records = StdRng::seed_from_u64(cfg.seed ^ 4);
    let mut reader = StdRng::seed_from_u64(cfg.seed ^ 622);
    let mut vault = wave_vault(cfg, setup, &reference, &mut records);
    m.row = vault.db.l;
    m.aux = Q;
    m.setup = start.elapsed().as_secs_f64();
    for (done, batch) in batches.iter().enumerate() {
        let now = Instant::now();
        let plan = ctrl.batch(&batch.ops, &mut reference, &mut rng)?;
        m.probes += PROBES;
        m.gates += plan.stats.ands;
        m.inputs += plan.stats.inputs;
        m.dealer += plan.stats.dealer;
        m.field_dealer += plan.stats.field_dealer;
        m.control += plan.stats.online as usize;
        // Both record passes use only the public address vectors and the
        // private permutations, so can overlap the last circuit.
        m.rounds += plan.stats.rounds as usize;
        m.owner += plan.owner_bytes as usize + 2 * K * m.row;
        m.dpf += plan.dpf_s;
        let duplicates = plan.sources.iter().filter(|p| p.is_none()).count();
        let mut sealed = vault
            .seal_many(
                batch
                    .values
                    .iter()
                    .map(Option::as_ref)
                    .chain(std::iter::repeat_n(None, duplicates)),
                &mut records,
            )
            .into_iter();
        let mut src: Vec<_> = sealed.by_ref().take(K).collect();
        src.append(&mut vault.buffer);
        for p in plan.sources {
            src.push(match p {
                Some(p) => vault.db.row(p).to_vec(),
                None => sealed.next().unwrap(),
            });
        }
        let mut rows = vault
            .shuffle(src, plan.perms, &plan.tau, m, &mut records)
            .into_iter();
        for p in plan.dest {
            vault.db.set(p, &rows.next().unwrap());
        }
        vault.buffer = rows.collect();
        assert_eq!(vault.buffer.len(), Q);
        m.write += now.elapsed().as_secs_f64();
        if !batch.queries.is_empty() {
            vault.search(&batch.queries.iter().collect::<Vec<_>>(), m, &mut reader);
        }
        m.buffer_peak = reference.peak;
        m.mark_peak = reference.mark_peak;
        m.exhausted_peak = m.exhausted_peak.max(reference.exhausted());
        m.writes += batch.values.iter().flatten().count();
        m.replacements += batch.ops.iter().filter(|op| op.kill.is_some()).count();
        progress(done + 1, m);
    }
    Ok(())
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn keep_counts_retired_entries_and_unused_slots() {
        let mut cfg = Config {
            mu: 512,
            bytes: 93,
            seed: 56,
            full: false,
            pir: "frodo".into(),
            t: 8,
            one_s: 4,
            schedule: wave::Schedule::default(),
        };
        let (base, mut raw) = synthetic(&cfg, 0.125, 1);
        // One replacement, 30 padding slots, and 29 fillers at setup.
        raw[0][1..].fill(None);
        let (setup, batches) = inputs(&mut cfg, &Args(HashMap::new()), base, raw);
        assert_eq!(setup.len(), 64);
        assert_eq!(batches[0].live, 64);
        for policy in [OnePolicy::Keep(93), OnePolicy::Reuse(93)] {
            let mut m = Metrics::default();
            // The driver checks the retained table length after every batch.
            one(
                &cfg,
                policy,
                &setup,
                &batches,
                &mut m,
                Instant::now(),
                &mut |_, _| {},
            )
            .unwrap();
            assert_eq!(m.checked, 1);
            assert_eq!(m.probes, 21 * K);
            assert_eq!(m.owner, (21 + 16) * K * 128);
        }
    }
}
