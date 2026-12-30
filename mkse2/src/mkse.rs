//! `mkse2 mkse`: the MKSE workload of `updatable-okvs` (Enron or synthetic,
//! replayed by `mkse::workload::replay`) run on the full two-server design.
//!
//! What is real and what is not:
//!  * the workload, the log, the batch schedule, ValMap placement and the
//!    DocMap rows come from `MkseLog` (random walk, s = 8, alpha = 10 by default);
//!  * every ValMap operation is run as the 2PC walk (`walk.rs`) on a shared
//!    table of the same size and load, with kill DPFs, the landing ring and
//!    productive walks at each ring merge, followed by the record shuffle
//!    (`apply.rs`) — for the
//!    first `twopc-ops` operations; later operations are charged the measured
//!    mean (every operation costs the same: they are oblivious). An MKSE
//!    commit inserts a fresh chunk key and deletes the one it supersedes, so a
//!    real operation is an insert plus a kill of a random live key;
//!  * searches read ValMap with two-server DPF (one pass for all s candidates
//!    of all chunks) and DocMap with DPF over a cuckoo batch code (and, for
//!    comparison, one multi-key pass), on databases holding MkseLog's current
//!    ciphertexts, and every answer is checked against the database;
//!  * not measured: the class-group KEM of the record refresh (a placeholder),
//!    joint rebuilds, and network time (rounds and bytes are reported).

use crate::apply::{ApplyCost, Records};
use crate::reads::{read_multi, BatchCode, Db, ReadCost};
use crate::walk::{random_item, Coins, Cost, MergeCoins, OpIn, RefTable, SharedTable, WCfg};
use bench::dpf;
use mkse::mkse_log::{Action, MkseLog};
use mkse::workload::{log_cfg, replay, setup_multimap, workload, Args, Event, ReplayOpts, ReplayState};
use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::Instant;

/// Defaults of the two-server design (used unless given on the command line).
const DEFAULTS: &[(&str, &str)] = &[
    ("evict", "rw"),
    ("alpha", "10"),
    ("s", "8"),
    // MkseLog's own stash (owner-side placement, no kill marks or productive
    // padding): large so the replay never halts; the 2PC table has its own
    ("sigma", "8192"),
    ("search-every", "20000"),
    ("search-sample", "4"),
    ("snap-every", "100000"),
];

struct Acc {
    ops_run: usize,
    ops_charged: usize,
    /// kill slots: per batch, the first `kill_slots` operations carry s kill DPFs
    kill_slots: usize,
    slots_run: usize,
    slots_total: usize,
    /// superseded chunks waiting for a kill slot (deferred to later batches)
    kill_queue: usize,
    kill_queue_max: usize,
    op: Cost,
    merges: usize,
    merge: Cost,
    ap: ApplyCost,
    apm: ApplyCost,
}

fn add(t: &mut Cost, c: &Cost) {
    t.rounds += c.rounds;
    t.st.bytes += c.st.bytes;
    t.st.mults += c.st.mults;
    t.st.ands += c.st.ands;
    t.st.dabits += c.st.dabits;
    t.st.edabits += c.st.edabits;
    t.mpc_s += c.mpc_s;
    t.dpf_s += c.dpf_s;
    t.owner_bytes += c.owner_bytes;
}

fn add_apply(t: &mut ApplyCost, c: &ApplyCost) {
    t.sources += c.sources;
    t.dests += c.dests;
    t.refreshes += c.refreshes;
    t.record_bytes += c.record_bytes;
    t.ctl_bytes += c.ctl_bytes;
    t.rounds += c.rounds;
    t.refresh_s += c.refresh_s;
    t.other_s += c.other_s;
}

fn csv(path: &str, header: &str) -> BufWriter<File> {
    if let Some(d) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(d).ok();
    }
    let mut w = BufWriter::new(File::create(path).expect("create csv"));
    writeln!(w, "{header}").unwrap();
    w
}

/// Dry run of the MKSE replay with `--k measure` (batches serve all due work,
/// unpadded; the trajectory is the real run's as long as K covers it): the
/// most real ValMap operations and the most superseded chunks of any batch.
/// K, the kill budget and the DocMap size after a repack come from a dry run
/// of the same replay (batches have their own randomness, so the trajectory
/// is the same): (max real ops in a batch, max superseded chunks in a batch,
/// batches, max live DocMap rows right after a repack)
fn dry_caps(a: &Args, history: Option<&mkse::workload::Workload>) -> (usize, usize, usize, usize) {
    let mut d = Args(a.0.clone());
    d.0.insert("k".into(), "measure".into());
    let mut rng = StdRng::seed_from_u64(d.u("seed", 1) as u64);
    let loaded;
    let wl = if let Some(wl) = history {
        wl
    } else {
        loaded = workload(&d, &mut rng);
        &loaded
    };
    let cfg = log_cfg(&d, wl);
    let (mm_build, all_kw) = setup_multimap(wl);
    let mut m = MkseLog::setup(cfg, &mm_build, &all_kw, &wl.lens, wl.default_len, &mut rng);
    let opts = ReplayOpts::from_args(&d);
    let mut st = ReplayState::after_setup(wl, &mm_build);
    let (mut seen, mut max_kills, mut batches, mut max_live) = (m.freed_superseded, 0usize, 0usize, 0usize);
    replay(&mut m, wl, &all_kw, &opts, &mut st, &mut rng, |ev, m, _| {
        if let Event::Action { act, .. } = ev {
            if act.doc_compactions > 0 {
                max_live = max_live.max(m.doc_rows_in_use().len());
            }
            let k = (m.freed_superseded - seen) as usize;
            seen = m.freed_superseded;
            if !act.batches.is_empty() {
                max_kills = max_kills.max(k);
                batches += act.batches.len();
            }
        }
    });
    (m.max_batch_ops, max_kills, batches, max_live)
}

pub fn run(argv: &[String]) {
    let mut a = Args::parse(argv);
    for (k, v) in DEFAULTS {
        a.0.entry(k.to_string()).or_insert(v.to_string());
    }
    let label = a.s("label", "mkse2");
    // The streaming prepass collects only sizing information and the
    // dictionary. Reuse it in both replays of the same English history.
    let mut rng = StdRng::seed_from_u64(a.u("seed", 1) as u64);
    let history = (a.b("stream-trace") && a.b("trace")).then(|| workload(&a, &mut rng));
    // K (ValMap operations per batch) and the kill budget per batch: from a
    // dry run with 10% headroom, unless given (--k N, --kill-slots N|all)
    let batched = a.s("policy", "batched") == "batched" && !a.b("stateless");
    let mut kill_slots = usize::MAX;
    // the DocMap right after a repack: the owner rewrites it with exactly
    // doc_pad rows (live chunks at random positions, dummies pad), so a repack
    // reveals only the public schedule (--doc-pad N|auto|none; auto: the dry
    // run's peak live rows at a repack plus 10%)
    let doc_dynamic = a.u("doc-dynamic", 1) == 1;
    let pad_auto = doc_dynamic && a.s("doc-pad", "auto") == "auto";
    let mut doc_pad = match a.s("doc-pad", "auto").as_str() {
        "auto" | "none" => 0,
        x => x.parse().expect("--doc-pad N|auto|none"),
    };
    if batched && (!a.b("k") || !a.b("kill-slots") || pad_auto) {
        let t = Instant::now();
        let (max_ops, max_kills, nb, max_live) = dry_caps(&a, history.as_ref());
        if pad_auto && max_live > 0 {
            doc_pad = (1.1 * max_live as f64).ceil() as usize + 64;
            println!("[{label}] dry run: at most {max_live} live DocMap rows at a repack -> a repack writes {doc_pad} rows");
        }
        let k = (1.1 * max_ops as f64).ceil() as usize + 2;
        let ks = (1.1 * max_kills as f64).ceil() as usize + 1;
        println!(
            "[{label}] dry run ({:.1}s, {nb} batches): at most {max_ops} real ValMap operations and {max_kills} superseded chunks in a batch -> K = {}, kill slots per batch = {}",
            t.elapsed().as_secs_f64(), if a.b("k") { a.s("k", "") } else { k.to_string() },
            if a.b("kill-slots") { a.s("kill-slots", "") } else { ks.to_string() }
        );
        if !a.b("k") {
            a.0.insert("k".into(), k.to_string());
        }
        kill_slots = ks;
    }
    if a.b("kill-slots") {
        kill_slots = match a.s("kill-slots", "all").as_str() {
            "all" => usize::MAX,
            x => x.parse().expect("--kill-slots N|all"),
        };
    }
    let pre = a.s("out-prefix", "results/mkse2/run");
    let wl = history.unwrap_or_else(|| workload(&a, &mut rng));
    let cfg = log_cfg(&a, &wl);
    let (mm_build, all_kw) = setup_multimap(&wl);
    let t = Instant::now();
    let mut m = MkseLog::setup(cfg.clone(), &mm_build, &all_kw, &wl.lens, wl.default_len, &mut rng);
    println!(
        "[{label}] {} keywords, {} documents ({} at setup); ValMap mu={} (s={}, alpha={}, {:?}), load {:.3}; DocMap {} rows of {} B; MkseLog setup {:.1}s",
        all_kw.len(), wl.trace.as_ref().map_or(wl.docs.len(), |tr| tr.max_len.len()), wl.nb, cfg.val.mu, cfg.val.s, cfg.val.alpha, cfg.val.evict, m.val.load(), m.doc_mu(),
        cfg.doc_row_cipher_bytes(), t.elapsed().as_secs_f64()
    );

    // ---------------------------------------------------------------- 2PC table
    let wc = WCfg {
        mu: cfg.val.mu,
        s: cfg.val.s,
        alpha: cfg.val.alpha,
        t: a.u("t", 8),
        sigma: a.u("ts-sigma", 64),
        r: a.u("ring-r", 1),
        ring_b: a.u("ring-b", 32),
        productive: a.u("productive", 0) == 1,
        merge_walks: a.u("merge-walks", 1),
    };
    let mut prng = StdRng::seed_from_u64(a.u("seed", 1) as u64 ^ 0x2bc);
    let mut coins = StdRng::seed_from_u64(a.u("seed", 1) as u64 ^ 0xc015);
    let mut krng = StdRng::seed_from_u64(a.u("seed", 1) as u64 ^ 0x4b11);
    let t = Instant::now();
    let mut rt = RefTable::new(wc.clone());
    let mut alive: Vec<(Vec<u64>, u64)> = Vec::new();
    let target = m.val.len();
    while alive.len() < target {
        let it = random_item(&wc, &mut prng);
        alive.push(it.clone());
        let c = Coins::draw(&wc, &mut coins);
        rt.op(&OpIn { insert: Some(it), kill: None, no_kill_slot: false }, &c);
        if rt.ops % wc.ring_b == 0 {
            rt.merge(&MergeCoins::draw(&wc, &mut coins));
        }
    }
    let mut sh = SharedTable::from_ref(&rt, a.u("seed", 1) as u64 ^ 0x5a);
    drop(rt);
    let l_rec = a.u("record-points", cfg.val_row_bytes().div_ceil(32));
    let mut recs = Records::new(l_rec, wc.sigma, a.u("seed", 1) as u64 ^ 0x7ec);
    recs.pad_ring(sh.ring.len());
    let twopc_ops = if a.s("twopc-ops", "") == "all" { usize::MAX } else { a.u("twopc-ops", 256) };
    println!(
        "[{label}] 2PC table {wc:?}: {} items, records of {} points ({} B); shared in {:.1}s; the first {} ValMap operations run in 2PC",
        target, l_rec, l_rec * 32, t.elapsed().as_secs_f64(), twopc_ops
    );

    // ---------------------------------------------------------------- read databases
    let mut erng = StdRng::seed_from_u64(a.u("seed", 1) as u64 ^ 0xe4c);
    let real_reads = a.u("reads", 1) == 1;
    let t = Instant::now();
    let mut vdb = Db::new(if real_reads { cfg.val.mu } else { 0 }, cfg.val_row_bytes());
    let mut docs: Option<DocStore> = None;
    let doc_buckets = a.u("doc-buckets", 512);
    if real_reads {
        for p in 0..cfg.val.mu {
            vdb.set(p, &m.val.encrypt_bucket(p, &mut erng));
        }
        let mut d = DocStore::new(&m, cfg.doc_row_cipher_bytes(), doc_buckets, a.u("doc-w", 3), doc_dynamic, &mut erng);
        d.pad = doc_pad;
        println!(
            "[{label}] read databases: ValMap {:.2} GB; DocMap {} rows, {:.2} GB ({}; MkseLog reserves {} rows), batch code ({} buckets, w = {}) {:.2} GB; built in {:.1}s",
            vdb.bytes() as f64 / 1e9, d.db.rows, d.db.bytes() as f64 / 1e9,
            if doc_dynamic { "the rows written so far, growing" } else { "every reserved row" }, m.doc_mu(), doc_buckets, a.u("doc-w", 3),
            d.bc.bytes() as f64 / 1e9, t.elapsed().as_secs_f64()
        );
        docs = Some(d);
    }
    let prg = dpf::Prg::new();
    let max_docs = a.u("max-docs-fetched", 100);
    let max_vq = a.u("max-val-queries", 1024);

    let mut wb = csv(&format!("{pre}_ops.csv"), "op,appends,real,rounds,bytes,mpc_ms,kill_dpf_ms,owner_bytes,refreshes,refresh_ms,record_bytes,shuffle_ctl_bytes,merge");
    let mut header = String::from("appends,keyword,volume,chunks,val_keys,val_server_ms,val_up,val_down,stash_ring_down,docs,doc_rows,doc_bc_server_ms,doc_bc_rounds,doc_bc_up,doc_bc_down,doc_multi_server_ms,doc_multi_up,doc_multi_down,doc_db_rows,doc_live_rows");
    if a.b("waves") {
        header.push_str(",waves_buffer_down_model,waves_val_total_down_model");
    }
    let mut wq = csv(&format!("{pre}_search.csv"), &header);
    let mut acc = Acc {
        ops_run: 0,
        ops_charged: 0,
        kill_slots,
        slots_run: 0,
        slots_total: 0,
        kill_queue: 0,
        kill_queue_max: 0,
        op: Cost::default(), merges: 0, merge: Cost::default(), ap: ApplyCost::default(), apm: ApplyCost::default() };
    let (mut val_ops, mut real_ops, mut batches, mut doc_rows_written, mut rebuilds) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut vread, mut dread_bc, mut dread_multi) = (ReadCost::default(), ReadCost::default(), ReadCost::default());
    let mut searches = 0usize;
    let mut multi_n = 0usize;
    let mut doc_rows_read = 0usize;
    let (mut doc_db_rows_sum, mut doc_live_rows_sum) = (0usize, 0usize);
    let mut srng = StdRng::seed_from_u64(a.u("seed", 1) as u64 ^ 0x5ea);
    let mut kwrng = StdRng::seed_from_u64(a.u("seed", 1) as u64 ^ 0x6b77);

    let opts = ReplayOpts::from_args(&a);
    let mut waves = a.b("waves").then(|| {
        assert!(cfg.reuse_freed && wc.s == crate::waves::S, "--waves needs reuse and eight candidates");
        crate::waves::Replay::new(wc.mu, a.u("seed", 1) as u64 ^ 0x78f)
    });
    // ValMap deletions come only from superseded chunks (user deletions append tombstones)
    let kills0 = m.freed_superseded;
    let mut kills_seen = m.freed_superseded;
    let mut st = ReplayState::after_setup(&wl, &mm_build);
    let search_sample = a.u("search-sample", 4);
    // the multi-key DocMap pass (for comparison) is slow: run it on this many
    // of the searches at each sampling point
    let doc_multi = a.u("doc-multi", 1);
    let t_replay = Instant::now();
    let replay_s = replay(&mut m, &wl, &all_kw, &opts, &mut st, &mut rng, |ev, m, _rng| match ev {
        Event::Action { act, .. } => {
            if let Some(model) = &mut waves {
                for b in &act.batches {
                    model.observe(b);
                }
            }
            let kills = (m.freed_superseded - kills_seen) as usize;
            kills_seen = m.freed_superseded;
            on_action(
                &act, &*m, &wc, &mut sh, &mut recs, &mut alive, &mut prng, &mut coins, &mut krng, &mut acc, twopc_ops, &mut wb,
                &mut val_ops, &mut real_ops, &mut batches, kills,
            );
            if real_reads {
                for b in &act.batches {
                    for &p in &b.accessed {
                        vdb.set(p, &m.val.encrypt_bucket(p, &mut erng));
                    }
                }
                let d = docs.as_mut().unwrap();
                d.observe(m, &act, &mut erng);
                if !act.rebuilds.is_empty() {
                    for p in 0..m.val.prm.mu {
                        vdb.set(p, &m.val.encrypt_bucket(p, &mut erng));
                    }
                }
            }
            doc_rows_written += act.doc_rows_written.len();
            rebuilds += act.rebuilds.len();
        }
        Event::Search { .. } => {
            if !real_reads {
                return;
            }
            for si in 0..search_sample {
                // keywords from their own stream, so that runs with different
                // read layouts search the same keywords
                let w = &all_kw[kwrng.gen_range(0..all_kw.len())];
                let sr = m.search(w);
                let vq: Vec<usize> = sr.val_queries.iter().copied().take(max_vq).collect();
                let (rows, vc) = read_multi(&prg, &vdb, &vq, &mut srng);
                for (k, &p) in vq.iter().enumerate() {
                    assert_eq!(&rows[k][..], vdb.row(p), "ValMap DPF read is wrong");
                }
                let nd = sr.doc_queries_per_doc.iter().take(max_docs).sum::<usize>();
                let dq: Vec<usize> = sr.doc_queries.iter().copied().take(nd).collect();
                let (mut bcc, mut mc) = (ReadCost::default(), ReadCost::default());
                let d = docs.as_ref().unwrap();
                let di: Vec<usize> = dq.iter().map(|&r| d.index(r)).collect();
                let live = m.doc_rows_in_use().len();
                doc_db_rows_sum += d.db.rows;
                doc_live_rows_sum += live;
                if !dq.is_empty() {
                    let (rows, c) = d.bc.read(&prg, &di, &mut srng);
                    for (k, &i) in di.iter().enumerate() {
                        assert_eq!(&rows[k][..], d.db.row(i), "DocMap batch-code read is wrong");
                        // the (document, chunk) MkseLog has at that row, embedded after the nonce
                        let want = m.doc_row_cipher(dq[k], &mut StdRng::seed_from_u64(0));
                        let tag = mkse::uokvs::NONCE..mkse::uokvs::NONCE + 6;
                        assert_eq!(&rows[k][tag.clone()], &want[tag], "DocMap row does not hold the chunk MkseLog placed there");
                    }
                    bcc = c;
                    if si < doc_multi {
                        let (rows, c) = read_multi(&prg, &d.db, &di, &mut srng);
                        for (k, &i) in di.iter().enumerate() {
                            assert_eq!(&rows[k][..], d.db.row(i), "DocMap DPF read is wrong");
                        }
                        mc = c;
                        multi_n += 1;
                    }
                }
                let stash_ring = ((wc.sigma + wc.r * wc.ring_b) * l_rec * 32) as u64;
                write!(
                    wq,
                    "{},{w},{},{},{},{:.2},{},{},{},{},{},{:.2},{},{},{},{:.2},{},{},{},{}",
                    m.total_appends, sr.volume, sr.chunks_queried, vq.len(), vc.server_s * 1e3, vc.up_bytes, vc.down_bytes, stash_ring,
                    sr.doc_queries_per_doc.len().min(max_docs), dq.len(), bcc.server_s * 1e3, bcc.rounds, bcc.up_bytes, bcc.down_bytes,
                    mc.server_s * 1e3, mc.up_bytes, mc.down_bytes, d.db.rows, live
                )
                .unwrap();
                if waves.is_some() {
                    let buffer = (crate::waves::Q * l_rec * 32) as u64;
                    write!(wq, ",{buffer},{}", buffer + vc.down_bytes).unwrap();
                }
                writeln!(wq).unwrap();
                acc_read(&mut vread, &vc);
                acc_read(&mut dread_bc, &bcc);
                acc_read(&mut dread_multi, &mc);
                doc_rows_read += dq.len();
                searches += 1;
            }
        }
        Event::Snap => {}
    });
    let _ = t_replay;
    wb.flush().unwrap();
    wq.flush().unwrap();

    // ---------------------------------------------------------------- summary
    if let Some(model) = &waves {
        model.report(&label, l_rec * 32);
    }
    let appends = m.total_appends.max(1) as f64;
    let n = acc.ops_run.max(1) as f64;
    let mm = acc.merges.max(1) as f64;
    let per_op_s = |c: &Cost, ap: &ApplyCost| c.mpc_s + c.dpf_s + ap.refresh_s + ap.other_s;
    // kill DPFs are paid per kill slot, the rest per operation
    let kill_per_slot = acc.op.dpf_s / acc.slots_run.max(1) as f64;
    let slots_per_op = acc.slots_total as f64 / val_ops.max(1) as f64;
    let nonkill_per_op = (acc.op.mpc_s + acc.ap.refresh_s + acc.ap.other_s) / n;
    let merge_per_op = per_op_s(&acc.merge, &acc.apm) / mm / wc.ring_b as f64;
    let op_s = nonkill_per_op + kill_per_slot * slots_per_op + merge_per_op;
    let op_bytes = (acc.op.st.bytes + acc.ap.record_bytes + acc.ap.ctl_bytes) as f64 / n
        + (acc.merge.st.bytes + acc.apm.record_bytes + acc.apm.ctl_bytes) as f64 / mm / wc.ring_b as f64;
    let ops_per_append = val_ops as f64 / appends;
    let rtt = a.f("rtt-ms", 1.0);
    let rounds = acc.op.rounds as f64 / n + acc.merge.rounds as f64 / mm / wc.ring_b as f64 + acc.ap.rounds as f64 / n;
    let q = searches.max(1) as f64;
    let mq = multi_n.max(1) as f64;
    println!(
        "[{label}] replay: {} appends in {:.1}s; {} batches, {} ValMap operations ({} real, {:.3} per append), {} rebuilds, {} DocMap rows written, {} DocMap repacks ({:.1} MB uploaded by the owner, {:.2} KB per append); MkseLog stash peak {}",
        m.total_appends, replay_s, batches, val_ops, real_ops, ops_per_append, rebuilds, doc_rows_written,
        docs.as_ref().map(|d| d.compactions).unwrap_or(0),
        docs.as_ref().map(|d| (d.repack_rows * d.db.l) as f64 / 1e6).unwrap_or(0.0),
        docs.as_ref().map(|d| (d.repack_rows * d.db.l) as f64 / 1e3 / appends).unwrap_or(0.0), m.val.stash_peak
    );
    let kills = m.freed_superseded - kills0;
    println!(
        "[{label}] ValMap deletions: {kills} superseded chunks freed = {:.3} per ValMap operation, {:.3} per real operation, {:.5} per append; \
         user deletions add tombstone postings and free no ValMap chunk",
        kills as f64 / val_ops.max(1) as f64, kills as f64 / real_ops.max(1) as f64, kills as f64 / appends
    );
    println!(
        "[{label}] kill slots: {} per batch ({:.3} per ValMap operation; {} run in 2PC); kills waiting for a later batch: at most {} at once",
        if acc.kill_slots == usize::MAX { "all".to_string() } else { acc.kill_slots.to_string() }, slots_per_op, acc.slots_run, acc.kill_queue_max
    );
    println!(
        "[{label}] 2PC ValMap operation (mean of {} run, {} more charged): {:.0} rounds ({:.0} ms at {rtt} ms RTT, before overlapping walks), \
         {:.1} KB between the servers, both servers' compute {:.1} ms = 2PC {:.1} + kill DPFs {:.1} ({:.1} per slot) + record refreshes {:.1} ({:.1} refreshes) + shuffle control {:.1} + ring merge {:.1}; owner upload {:.1} KB",
        acc.ops_run, acc.ops_charged, rounds, rounds * rtt, op_bytes / 1e3, op_s * 1e3, acc.op.mpc_s / n * 1e3, kill_per_slot * slots_per_op * 1e3,
        kill_per_slot * 1e3, acc.ap.refresh_s / n * 1e3, acc.ap.refreshes as f64 / n, acc.ap.other_s / n * 1e3, merge_per_op * 1e3,
        acc.op.owner_bytes as f64 / n / 1e3
    );
    println!(
        "[{label}] per append: {:.2} ms of server compute (both servers) for ValMap, {:.2} KB between the servers; 2PC table stash overflows {}, ring overflows {}",
        op_s * ops_per_append * 1e3, op_bytes * ops_per_append / 1e3, sh.stash_overflow, sh.ring_overflow
    );
    if searches > 0 {
        println!(
            "[{label}] searches ({searches}, every answer checked): ValMap {:.1} keys, {:.1} ms per server, {:.1} KB up, {:.1} KB down + stash and ring {:.1} KB; \
             DocMap (up to {max_docs} documents, {:.1} rows; the DocMap held {:.0} rows on average, {:.0} of them live): batch code {:.1} ms per server, {:.2} rounds, {:.1} KB up, {:.1} KB down; one multi-key pass ({multi_n} searches) {:.1} ms per server, {:.1} KB down",
            vread.keys as f64 / q, vread.server_s / q * 1e3, vread.up_bytes as f64 / q / 1e3, vread.down_bytes as f64 / q / 1e3,
            ((wc.sigma + wc.r * wc.ring_b) * l_rec * 32) as f64 / 1e3,
            doc_rows_read as f64 / q, doc_db_rows_sum as f64 / q, doc_live_rows_sum as f64 / q, dread_bc.server_s / q * 1e3,
            dread_bc.rounds as f64 / q, dread_bc.up_bytes as f64 / q / 1e3,
            dread_bc.down_bytes as f64 / q / 1e3, dread_multi.server_s / mq * 1e3, dread_multi.down_bytes as f64 / mq / 1e3
        );
    }
    let sp = a.s("summary", "results/mkse2/summary.csv");
    if let Some(d) = std::path::Path::new(&sp).parent() {
        std::fs::create_dir_all(d).ok();
    }
    let exists = std::path::Path::new(&sp).exists();
    let mut sw = std::fs::OpenOptions::new().create(true).append(true).open(&sp).map(BufWriter::new).expect("summary");
    if !exists {
        writeln!(
            sw,
            "label,mu,s,alpha,t,ts_sigma,ring_r,ring_b,productive,merge_walks,appends,val_ops,ops_per_append,kills,ops_run,rounds_per_op,bytes_per_op,ms_per_op,mpc_ms,kill_dpf_ms,refresh_ms,refreshes_per_op,merge_ms_per_op,owner_kb_per_op,ms_per_append,kb_per_append,searches,val_keys,val_ms,val_down_kb,stash_ring_kb,doc_rows,doc_bc_ms,doc_bc_down_kb,doc_multi_ms,doc_multi_down_kb,stash_overflows,ring_overflows"
        )
        .unwrap();
    }
    writeln!(
        sw,
        "{label},{},{},{},{},{},{},{},{},{},{},{},{:.4},{kills},{},{:.1},{:.0},{:.2},{:.3},{:.2},{:.2},{:.1},{:.2},{:.2},{:.3},{:.2},{searches},{:.1},{:.2},{:.1},{:.1},{:.1},{:.2},{:.1},{:.2},{:.1},{},{}",
        wc.mu, wc.s, wc.alpha, wc.t, wc.sigma, wc.r, wc.ring_b, wc.productive as u8, wc.merge_walks, m.total_appends, val_ops, ops_per_append, acc.ops_run,
        rounds, op_bytes, op_s * 1e3, acc.op.mpc_s / n * 1e3, kill_per_slot * slots_per_op * 1e3, acc.ap.refresh_s / n * 1e3, acc.ap.refreshes as f64 / n,
        merge_per_op * 1e3, acc.op.owner_bytes as f64 / n / 1e3, op_s * ops_per_append * 1e3,
        op_bytes * ops_per_append / 1e3, vread.keys as f64 / q, vread.server_s / q * 1e3, vread.down_bytes as f64 / q / 1e3,
        ((wc.sigma + wc.r * wc.ring_b) * l_rec * 32) as f64 / 1e3, doc_rows_read as f64 / q, dread_bc.server_s / q * 1e3,
        dread_bc.down_bytes as f64 / q / 1e3, dread_multi.server_s / mq * 1e3, dread_multi.down_bytes as f64 / mq / 1e3, sh.stash_overflow, sh.ring_overflow
    )
    .unwrap();
}

/// The DocMap as both servers hold it, with its batch code. Dynamic (the
/// default): only the rows written so far, appended in write order (where a
/// new row goes is public anyway); a MkseLog repack rebuilds it from the live
/// rows, i.e. a compaction. Fixed: every row MkseLog reserves up front.
pub(crate) struct DocStore {
    dynamic: bool,
    pub(crate) db: Db,
    pub(crate) bc: BatchCode,
    /// MkseLog row -> position in `db`
    pos: HashMap<u32, usize>,
    nb: usize,
    w: usize,
    compactions: usize,
    /// rows the owner writes at a repack (0: only the live rows, which reveals their number)
    pad: usize,
    /// rows the owner has uploaded in repacks
    repack_rows: usize,
}

impl DocStore {
    pub(crate) fn new(m: &MkseLog, l: usize, nb: usize, w: usize, dynamic: bool, erng: &mut StdRng) -> DocStore {
        let mut st = DocStore { dynamic, db: Db::new(0, l), bc: BatchCode::empty(nb, w, l), pos: HashMap::new(), nb, w, compactions: 0, pad: 0, repack_rows: 0 };
        st.fill(m, erng);
        st
    }

    fn fill(&mut self, m: &MkseLog, erng: &mut StdRng) {
        let l = self.db.l;
        self.db = Db::new(0, l);
        self.bc = BatchCode::empty(self.nb, self.w, l);
        self.pos.clear();
        let rows: Vec<u32> = if self.dynamic { m.doc_rows_in_use() } else { (0..m.doc_mu() as u32).collect() };
        self.db = Db::new(rows.len(), l);
        for (i, r) in rows.into_iter().enumerate() {
            self.db.set(i, &m.doc_row_cipher(r as usize, erng));
            self.pos.insert(r, i);
        }
        self.bc = BatchCode::new(&self.db, self.nb, self.w);
    }

    pub(crate) fn observe(&mut self, m: &MkseLog, act: &Action, coins: &mut StdRng) {
        if act.doc_compactions > 0 {
            self.compact(m, coins);
        } else {
            for &r in &act.doc_rows_written {
                self.write(r as u32, &m.doc_row_cipher(r, coins));
            }
        }
    }

    fn write(&mut self, r: u32, v: &[u8]) {
        match self.pos.get(&r) {
            Some(&i) => {
                self.db.set(i, v);
                self.bc.set(i, v);
            }
            None => {
                let i = self.db.push(v);
                self.bc.push(v);
                self.pos.insert(r, i);
            }
        }
    }

    /// A repack: the owner re-encrypts every live chunk under a fresh nonce and
    /// uploads them at uniformly random positions among `pad` rows (dummies are
    /// random bytes), so the servers cannot tell which old rows survived.
    fn compact(&mut self, m: &MkseLog, erng: &mut StdRng) {
        self.compactions += 1;
        self.fill(m, erng);
        if self.dynamic && self.pad > 0 {
            let live = self.db.rows;
            assert!(live <= self.pad, "{live} live DocMap rows at a repack > doc-pad = {}; raise --doc-pad", self.pad);
            let l = self.db.l;
            let mut v = vec![0u8; l];
            for _ in live..self.pad {
                erng.fill(&mut v[..]);
                self.db.push(&v);
            }
            // live rows at uniformly random positions: new position perm[i] for row i
            let mut perm: Vec<usize> = (0..self.pad).collect();
            perm.shuffle(erng);
            let mut at = vec![0usize; self.pad];
            for (i, &p) in perm.iter().enumerate() {
                at[p] = i;
            }
            let old = std::mem::replace(&mut self.db, Db::new(0, l));
            self.bc = BatchCode::empty(self.nb, self.w, l);
            for &i in &at {
                self.db.push(old.row(i));
                self.bc.push(old.row(i));
            }
            for x in self.pos.values_mut() {
                *x = perm[*x];
            }
        }
        self.repack_rows += self.db.rows;
    }

    pub(crate) fn index(&self, r: usize) -> usize {
        *self.pos.get(&(r as u32)).expect("DocMap row read before it was written")
    }
}

fn acc_read(t: &mut ReadCost, c: &ReadCost) {
    t.keys += c.keys;
    t.rows_scanned += c.rows_scanned;
    t.server_s += c.server_s;
    t.up_bytes += c.up_bytes;
    t.down_bytes += c.down_bytes;
    t.rounds += c.rounds;
}

#[allow(clippy::too_many_arguments)]
fn on_action(
    act: &Action, _m: &MkseLog, wc: &WCfg, sh: &mut SharedTable, recs: &mut Records, alive: &mut Vec<(Vec<u64>, u64)>,
    prng: &mut StdRng, coins: &mut StdRng, krng: &mut StdRng, acc: &mut Acc, twopc_ops: usize, wb: &mut BufWriter<File>,
    val_ops: &mut usize, real_ops: &mut usize, batches: &mut usize, kills: usize,
) {
    // superseded chunks join the queue; each batch's first kill_slots
    // operations carry a kill slot and take a queued kill if there is one
    acc.kill_queue += kills;
    for b in &act.batches {
        *batches += 1;
        let k = b.real_ops + b.dummy_ops;
        *val_ops += k;
        *real_ops += b.real_ops;
        for i in 0..k {
            let slot = i < acc.kill_slots;
            let kill_here = slot && acc.kill_queue > 0;
            if kill_here {
                acc.kill_queue -= 1;
            }
            if slot {
                acc.slots_total += 1;
            }
            if acc.ops_run >= twopc_ops {
                acc.ops_charged += 1;
                continue;
            }
            if slot {
                acc.slots_run += 1;
            }
            // a real operation commits a fresh chunk and, when it supersedes
            // a partial chunk, deletes that one (MkseLog's reuse mode)
            let kill = if !kill_here || alive.is_empty() { None } else { Some(alive.swap_remove(prng.gen_range(0..alive.len()))) };
            let insert = if i < b.real_ops {
                let it = random_item(wc, prng);
                alive.push(it.clone());
                Some(it)
            } else {
                None
            };
            let inp = OpIn { insert, kill, no_kill_slot: !slot };
            let c = Coins::draw(wc, coins);
            let (so, dest, cost) = sh.op(&inp, &c, krng);
            let nr = inp.insert.as_ref().map(|(_, tag)| recs.new_item(*tag));
            let ac = recs.apply_op(&mut sh.m, wc, &so, &dest, nr, false);
            add(&mut acc.op, &cost);
            add_apply(&mut acc.ap, &ac);
            acc.ops_run += 1;
            let mut merged = 0;
            if sh.ops % wc.ring_b == 0 {
                let mcn = MergeCoins::draw(wc, coins);
                let (sm, ss, mc) = sh.merge(&mcn);
                let amc = recs.apply_merge(&mut sh.m, &sm.dset, &ss, false);
                add(&mut acc.merge, &mc);
                add_apply(&mut acc.apm, &amc);
                acc.merges += 1;
                merged = 1;
            }
            writeln!(
                wb,
                "{},{},{},{},{},{:.3},{:.3},{},{},{:.3},{},{},{merged}",
                acc.ops_run, _m.total_appends, (i < b.real_ops) as u8, cost.rounds + ac.rounds, cost.st.bytes, cost.mpc_s * 1e3,
                cost.dpf_s * 1e3, cost.owner_bytes, ac.refreshes, ac.refresh_s * 1e3, ac.record_bytes, ac.ctl_bytes
            )
            .unwrap();
        }
    }
    // kills still waiting for a slot after this action's batches (deferred)
    acc.kill_queue_max = acc.kill_queue_max.max(acc.kill_queue);
}
