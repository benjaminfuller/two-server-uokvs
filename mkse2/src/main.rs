//! Two-server MKSE benchmark.
//!
//!   walk-check   the 2PC walk against the plaintext reference, operation by
//!                operation (small tables)
//!   walk-bench   cost of the 2PC walk per operation at a given table size
//!   compare      replay version replacements on the two baselines and the wave model
//!   evaluate     query the actual encrypted outputs of all three ValMap implementations
//!   mkse         the MKSE workload (Enron or synthetic) on the two-server
//!                design: 2PC ValMap operations, DPF reads (see `mkse.rs`)
//!
//! Arguments are key=value except for `mkse` and `evaluate`, which use
//! --flag value. See README.md for the executed comparison.

mod compare;

use mkse2::apply::{ApplyCost, Records};
use mkse2::walk::{random_item, Coins, Cost, MergeCoins, OpIn, RefTable, SharedTable, WCfg};
use rand::{rngs::StdRng, Rng, SeedableRng};
use std::collections::HashMap;
use std::time::Instant;

fn args(v: &[String]) -> HashMap<String, String> {
    v.iter()
        .map(|s| {
            let (k, x) = s.split_once('=').expect("arguments are key=value");
            (k.to_string(), x.to_string())
        })
        .collect()
}
fn get(a: &HashMap<String, String>, k: &str, d: usize) -> usize {
    a.get(k).map(|v| v.parse().expect("bad integer")).unwrap_or(d)
}
fn getf(a: &HashMap<String, String>, k: &str, d: f64) -> f64 {
    a.get(k).map(|v| v.parse().expect("bad number")).unwrap_or(d)
}

fn wcfg(a: &HashMap<String, String>, mu: usize) -> WCfg {
    WCfg {
        mu: get(a, "mu", mu),
        s: get(a, "s", 8),
        alpha: get(a, "alpha", 10),
        t: get(a, "t", 8),
        sigma: get(a, "sigma", 64),
        r: get(a, "r", 1),
        ring_b: get(a, "B", 32),
        productive: get(a, "productive", 0) == 1,
        merge_walks: get(a, "merge_walks", 1),
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let cmd = argv.get(1).map(|s| s.as_str()).unwrap_or("");
    let a = if matches!(cmd, "mkse" | "evaluate" | "read-only" | "doc-reads") { HashMap::new() } else { args(argv.get(2..).unwrap_or(&[])) };
    match cmd {
        "walk-check" => walk_check(&a),
        "walk-bench" => walk_bench(&a),
        "prep-bench" => prep_bench(&a),
        "compare" => compare::run(&a),
        "doc-reads" => mkse2::eval::doc_reads::run(&argv[2..]),
        "read-only" => mkse2::eval::read_only::run(&argv[2..]),
        "evaluate" => mkse2::eval::run(&argv[2..]),
        "mkse" => mkse2::mkse::run(argv.get(2..).unwrap_or(&[])),
        _ => {
            eprintln!(
                "usage: mkse2 <walk-check|walk-bench|compare> [key=value ...] | mkse2 <mkse|evaluate|read-only|doc-reads> [--flag value ...]\n\
                 read-only --trace FILE --mu 262144 --threads 96 --queries 100 --warmup 5 --out FILE\n\
                 evaluate --variant all|naive|one-server|waves|optimized|rebuild [--optimized-capacity L] [--optimized-progress FILE] [--matched-batches N --matched-out FILE] [--wave-rounds 14|10|18] [--record-threads N] [--naive-batches N --one-batches N --matched-out FILE] [--plan-only | --pilot-per-epoch N] --mu 128 --batches 1 --checks 1 --bytes 8157 --kem scalar|class-group --pir frodo|spiral [--trace FILE --build-frac 0.8 --doc-spare 0.2 --b 20 --theta 1 --batches 0] [--out FILE]\n\
                 compare: variant=all|naive|one-server|waves mu=1024 load=0.45 batches=2 seed=1 L=256 one_s=4\n\
                 walk-check: mu=512 s=8 alpha=10 t=8 sigma=32 r=1 B=8 productive=0 merge_walks=1 load=0.45 ops=3000 kill=0.4 dummy=0.2 seed=1\n\
                 prep-bench: fp=76247 and64=51420 dabits=21475 edabits=2776 check=0 seed=1 [csv=FILE]\n\
                 walk-bench: mu=262144 s=8 alpha=10 t=8 sigma=64 r=1 B=32 productive=0 merge_walks=1 load=0.45 ops=200 kill=0.5 seed=1"
            );
            std::process::exit(2)
        }
    }
}

/// Fill a reference table to `load` by insert operations (with ring merges).
fn fill(cfg: &WCfg, load: f64, rng: &mut StdRng, coins: &mut StdRng) -> (RefTable, Vec<(Vec<u64>, u64)>) {
    let mut r = RefTable::new(cfg.clone());
    let mut alive = Vec::new();
    let target = (load * cfg.mu as f64) as usize;
    while alive.len() < target {
        let it = random_item(cfg, rng);
        alive.push(it.clone());
        let c = Coins::draw(cfg, coins);
        r.op(&OpIn { insert: Some(it), kill: None, no_kill_slot: false }, &c);
        if r.ops % cfg.ring_b == 0 {
            r.merge(&MergeCoins::draw(cfg, coins));
        }
    }
    (r, alive)
}

fn pick_op(a: &HashMap<String, String>, alive: &mut Vec<(Vec<u64>, u64)>, cfg: &WCfg, rng: &mut StdRng) -> OpIn {
    let (mut pk, pd) = (getf(a, "kill", 0.4), getf(a, "dummy", 0.2));
    // keep the load near its target: above it, every insert deletes a key
    if alive.len() as f64 >= getf(a, "load", 0.45) * cfg.mu as f64 {
        pk = 1.0;
    }
    let u: f64 = rng.r#gen();
    if u < pd {
        return OpIn::default();
    }
    // an insert, with the deletion of a random live key with probability pk
    // (an MKSE flush: a fresh chunk key and the superseded one)
    let kill = if rng.r#gen::<f64>() < pk && !alive.is_empty() {
        let i = rng.gen_range(0..alive.len());
        Some(alive.swap_remove(i))
    } else {
        None
    };
    let it = random_item(cfg, rng);
    alive.push(it.clone());
    // operations outside the kill budget carry no kill slot
    let no_kill_slot = kill.is_none() && rng.r#gen::<f64>() < getf(a, "noslot", 0.3);
    OpIn { insert: Some(it), kill, no_kill_slot }
}

fn walk_check(a: &HashMap<String, String>) {
    let mut cfg = wcfg(a, 512);
    if !a.contains_key("sigma") {
        cfg.sigma = 32;
    }
    if !a.contains_key("B") {
        cfg.ring_b = 8;
    }
    let ops = get(a, "ops", 3000);
    let seed = get(a, "seed", 1) as u64;
    let mut rng = StdRng::seed_from_u64(seed);
    let mut coins = StdRng::seed_from_u64(seed + 1);
    let mut krng = StdRng::seed_from_u64(seed + 2);
    let (mut r, mut alive) = fill(&cfg, getf(a, "load", 0.45), &mut rng, &mut coins);
    let mut sh = SharedTable::from_ref(&r, seed + 3);
    sh.check_against(&r, None).expect("setup");
    let mut rec = Records::from_ref(&r, get(a, "L", 4), seed + 4);
    println!("# walk-check {cfg:?} ops={ops}: setup load {:.3}, stash {}", r.live() as f64 / cfg.mu as f64, r.stash_live());
    let t0 = Instant::now();
    let mut rounds_max = 0;
    let mut merge_moves = 0usize;
    for i in 0..ops {
        let inp = pick_op(a, &mut alive, &cfg, &mut rng);
        let c = Coins::draw(&cfg, &mut coins);
        let ro = r.op(&inp, &c);
        let (so, dest, cost) = sh.op(&inp, &c, &mut krng);
        rounds_max = rounds_max.max(cost.rounds);
        assert_eq!(so.revealed, ro.revealed, "op {i}: revealed positions differ");
        assert_eq!(so.dset, ro.dset, "op {i}: distinct buckets differ");
        assert_eq!(so.ring_overflow, ro.ring_overflow, "op {i}: ring overflow differs");
        let dsrc: Vec<usize> = dest.iter().map(|w| one_hot(w)).collect();
        assert_eq!(dsrc, ro.dest_src, "op {i}: destination sources differ");
        if let Err(e) = sh.check_against(&r, Some(&so.dset)) {
            panic!("op {i}: {e}");
        }
        let nr = inp.insert.as_ref().map(|(_, tag)| rec.new_item(*tag));
        rec.apply_op(&mut sh.m, &cfg, &so, &dest, nr, true);
        for &p in &so.dset {
            if r.bk[p].real {
                assert!(rec.holds(p, r.bk[p].tag), "op {i}: the record of bucket {p} does not hold its occupant");
            }
        }
        if r.ops % cfg.ring_b == 0 {
            let mc = MergeCoins::draw(&cfg, &mut coins);
            let rm = r.merge(&mc);
            let (sm, ss, _) = sh.merge(&mc);
            assert_eq!(sm.revealed, rm.revealed, "op {i}: merge walks revealed different positions");
            assert_eq!(sm.dset, rm.dset, "op {i}: merge walks' buckets differ");
            let ssrc: Vec<usize> = ss.iter().map(|w| one_hot(w)).collect();
            assert_eq!(ssrc, rm.dest_src, "op {i}: merge sources differ");
            if let Err(e) = sh.check_against(&r, Some(&sm.dset)) {
                panic!("op {i} (merge): {e}");
            }
            rec.apply_merge(&mut sh.m, &sm.dset, &ss, true);
            for (k, e) in r.stash.iter().enumerate() {
                if e.real {
                    assert!(rec.stash_holds(k, e.tag), "op {i}: stash record {k} does not hold its item");
                }
            }
            for &p in &sm.dset {
                if r.bk[p].real {
                    assert!(rec.holds(p, r.bk[p].tag), "op {i}: after the merge, bucket {p}'s record does not hold its occupant");
                }
            }
            merge_moves += sm.revealed.len();
        }
        if i % 500 == 499 {
            sh.check_against(&r, None).unwrap_or_else(|e| panic!("op {i} (full check): {e}"));
        }
    }
    sh.check_against(&r, None).expect("final full check");
    println!(
        "ok  {ops} operations match the reference ({:.1}s): revealed positions, buckets, marks, stash, ring, record sources; every record decrypts to its item after the shuffles; \
         load {:.3}, stash {} live, most marks in a field at a visit {} (t = {}, overflows {}), ring overflows {}, stash overflows {}, rounds per op up to {}, merge-walk addresses {}",
        t0.elapsed().as_secs_f64(), r.live() as f64 / cfg.mu as f64, r.stash_live(), r.max_marks, cfg.t, r.mark_overflow,
        r.ring_overflow, r.stash_overflow, rounds_max, merge_moves
    );
}

fn one_hot(w: &[mkse2::mpc::B]) -> usize {
    let mut src = usize::MAX;
    for (i, b) in w.iter().enumerate() {
        let v = b.val();
        if v != 0 {
            assert!(v.count_ones() == 1 && src == usize::MAX, "not one-hot");
            src = i * 64 + v.trailing_zeros() as usize;
        }
    }
    src
}

fn walk_bench(a: &HashMap<String, String>) {
    let cfg = wcfg(a, 1 << 18);
    let ops = get(a, "ops", 200);
    let seed = get(a, "seed", 1) as u64;
    let mut rng = StdRng::seed_from_u64(seed);
    let mut coins = StdRng::seed_from_u64(seed + 1);
    let mut krng = StdRng::seed_from_u64(seed + 2);
    let t = Instant::now();
    let (r, mut alive) = fill(&cfg, getf(a, "load", 0.45), &mut rng, &mut coins);
    let mut sh = SharedTable::from_ref(&r, seed + 3);
    let l = get(a, "L", 256);
    // contents do not matter for cost: records are created on first use
    let mut rec = Records::new(l, cfg.sigma, seed + 4);
    rec.pad_ring(sh.ring.len());
    drop(r);
    println!("# walk-bench {cfg:?} L={l}: fill and share {:.1}s", t.elapsed().as_secs_f64());
    let (mut ap, mut apm) = (ApplyCost::default(), ApplyCost::default());
    let mut tot = Cost::default();
    let mut mtot = Cost::default();
    let mut merges = 0;
    let mut rmax = 0;
    for _ in 0..ops {
        let mut inp = pick_op(a, &mut alive, &cfg, &mut rng);
        if inp.insert.is_none() {
            inp = OpIn::default();
        }
        let c = Coins::draw(&cfg, &mut coins);
        let (so, dest, cost) = sh.op(&inp, &c, &mut krng);
        rmax = rmax.max(cost.rounds);
        add(&mut tot, &cost);
        let nr = inp.insert.as_ref().map(|(_, tag)| rec.new_item(*tag));
        let ac = rec.apply_op(&mut sh.m, &cfg, &so, &dest, nr, false);
        add_apply(&mut ap, &ac);
        if sh.ops % cfg.ring_b == 0 {
            let mcn = MergeCoins::draw(&cfg, &mut coins);
            let (sm, ss, mc) = sh.merge(&mcn);
            merges += 1;
            add(&mut mtot, &mc);
            let ac = rec.apply_merge(&mut sh.m, &sm.dset, &ss, false);
            add_apply(&mut apm, &ac);
        }
    }
    let n = ops as f64;
    let m = merges.max(1) as f64;
    println!(
        "per operation: {:.1} rounds (max {rmax}), {:.1} KB between the servers, {:.0} F_p triples, {:.0} AND triples, {:.0} daBits, {:.0} edaBits; \
         2PC compute {:.1} ms (both servers), kill DPF evaluation {:.1} ms (both servers), owner upload {:.1} KB",
        tot.rounds as f64 / n, tot.st.bytes as f64 / n / 1e3, tot.st.mults as f64 / n, tot.st.ands as f64 / n,
        tot.st.dabits as f64 / n, tot.st.edabits as f64 / n, tot.mpc_s / n * 1e3, tot.dpf_s / n * 1e3, tot.owner_bytes as f64 / n / 1e3
    );
    println!(
        "per ring merge (every {} ops): {:.0} rounds, {:.1} KB, 2PC compute {:.1} ms; amortized per op {:.1} rounds, {:.2} ms",
        cfg.ring_b, mtot.rounds as f64 / m, mtot.st.bytes as f64 / m / 1e3, mtot.mpc_s / m * 1e3,
        mtot.rounds as f64 / m / cfg.ring_b as f64, mtot.mpc_s / m / cfg.ring_b as f64 * 1e3
    );
    println!(
        "record shuffle per op: {:.1} sources, {:.1} destinations, {:.1} record refreshes ({:.1} ms, both servers), {:.1} KB of records and {:.1} KB of control between the servers, {:.1} rounds",
        ap.sources as f64 / n, ap.dests as f64 / n, ap.refreshes as f64 / n, ap.refresh_s / n * 1e3, ap.record_bytes as f64 / n / 1e3,
        ap.ctl_bytes as f64 / n / 1e3, ap.rounds as f64 / n
    );
    println!(
        "record shuffle per merge: {:.0} sources, {:.0} refreshes ({:.1} ms); amortized per op {:.1} refreshes, {:.1} ms, {:.1} KB",
        apm.sources as f64 / m, apm.refreshes as f64 / m, apm.refresh_s / m * 1e3, apm.refreshes as f64 / m / cfg.ring_b as f64,
        apm.refresh_s / m / cfg.ring_b as f64 * 1e3, apm.record_bytes as f64 / m / cfg.ring_b as f64 / 1e3
    );
    println!("ring overflows {}, stash overflows {}", sh.ring_overflow, sh.stash_overflow);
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

/// Joint generation of the dealer's correlations (`prep.rs`), measured on its
/// own. The defaults are the walk's correlations for one batch of 31
/// operations. With `csv=FILE` (an `evaluate` output), the measured cost per
/// correlation is applied to every row's counts.
fn prep_bench(a: &HashMap<String, String>) {
    use mkse2::prep::{measure, Counts, DEALER_BYTES};
    let n = Counts {
        fp: get(a, "fp", 76247),
        and64: get(a, "and64", 51420),
        dabits: get(a, "dabits", 21475),
        edabits: get(a, "edabits", 2776),
    };
    let check = get(a, "check", 0) == 1;
    let csv = a.get("csv").map(|path| match std::fs::read_to_string(path) {
        Ok(text) => (path.clone(), text),
        Err(e) => {
            eprintln!("prep-bench: cannot read csv={path}: {e}");
            std::process::exit(1)
        }
    });
    let m = measure(&n, get(a, "seed", 1) as u64, check);
    println!(
        "setup (once per server pair): 2 x 128 base OTs, {:.1} ms, {:.1} KB, 2 rounds",
        m.setup.secs * 1e3, m.setup.bytes as f64 / 1e3
    );
    println!("{:<14} {:>10} {:>10} {:>12} {:>11} {:>12} {:>12} {:>13}", "correlation", "count", "OTs", "time (s)", "MB sent", "us each", "bytes each", "dealer bytes");
    let names = ["F_p triple", "AND64 triple", "daBit", "edaBit"];
    for (k, (cnt, c)) in m.kinds.iter().enumerate() {
        let per = (*cnt).max(1) as f64;
        println!(
            "{:<14} {:>10} {:>10} {:>12.3} {:>11.2} {:>12.3} {:>12.0} {:>13.1}",
            names[k], cnt, c.ots, c.secs, c.bytes as f64 / 1e6, c.secs / per * 1e6, c.bytes as f64 / per, DEALER_BYTES[k]
        );
    }
    let t = m.total();
    let dealer: f64 = [n.fp, n.and64, n.dabits, n.edabits].iter().zip(DEALER_BYTES).map(|(&c, b)| c as f64 * b).sum();
    println!(
        "total: {:.2} s of both servers' compute (one thread), {:.1} MB between the servers, 2 rounds; a dealer would send {:.1} MB{}",
        t.secs, t.bytes as f64 / 1e6, dealer / 1e6, if check { "; every correlation checked" } else { "" }
    );
    if let Some((path, text)) = csv {
        let mut lines = text.lines();
        let head: Vec<&str> = lines.next().expect("empty csv").split(',').collect();
        let col = |k: &str| head.iter().position(|h| *h == k);
        let (Some(fp), Some(and), Some(da), Some(eda)) = (col("fp_triples"), col("and64_triples"), col("dabits"), col("edabits")) else {
            eprintln!("{path}: no fp_triples/and64_triples/dabits/edabits columns");
            return;
        };
        let (var, wl, bat, ws) = (col("variant"), col("workload"), col("batches"), col("write_s"));
        println!("{path}: offline cost per batch, from the measured cost per correlation");
        for l in lines {
            let f: Vec<&str> = l.split(',').collect();
            let g = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
            let c = Counts { fp: g(fp) as usize, and64: g(and) as usize, dabits: g(da) as usize, edabits: g(eda) as usize };
            if c.fp + c.and64 + c.dabits + c.edabits == 0 {
                continue;
            }
            let b = bat.map(|i| g(i)).filter(|&x| x > 0.0).unwrap_or(1.0);
            let (s, by) = m.estimate(&c);
            println!(
                "  {} {}: {:.2} s and {:.1} MB per batch offline; online write {:.2} s per batch",
                var.and_then(|i| f.get(i)).unwrap_or(&"?"), wl.and_then(|i| f.get(i)).unwrap_or(&"?"),
                s / b, by / b / 1e6, ws.map(|i| g(i)).unwrap_or(0.0) / b
            );
        }
    }
}
