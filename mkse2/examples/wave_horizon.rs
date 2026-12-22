//! Measure the four-wave placement lifetime on one chronological trace.
//! Keep actual chunk replacements, slot order and padding fixed across trials.
use mkse::{
    mkse_log::{MkseLog, ValWrite},
    uokvs::{self, Discipline, Evict, Key, OwnerKeys, Params, Table},
    workload::{Args, Event, ReplayOpts, ReplayState, log_cfg, replay, setup_multimap, workload},
};
use mkse2::{
    walk::OpIn,
    waves::{self, K, S},
};
use rand::{SeedableRng, rngs::StdRng};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

struct Change {
    key: Key,
    old: Option<usize>,
}
#[derive(Default)]
struct History {
    versions: Vec<Change>,
    slots: Vec<Option<usize>>,
    initial: usize,
    live: usize,
}

impl History {
    fn add(&mut self, w: ValWrite, active: &mut HashMap<Key, usize>) -> usize {
        let old = w
            .old
            .map(|k| active.remove(&k).expect("unknown prior version"));
        let i = self.versions.len();
        assert!(active.insert(w.key.clone(), i).is_none());
        self.versions.push(Change { key: w.key, old });
        i
    }
}

fn collect(args: &Args) -> History {
    let mut d = Args(args.0.clone());
    // Carry pending postings in log snapshots when DocMap needs repacking.
    // Measure the required snapshot size without imposing an artificial cap.
    for (k, v) in [
        ("stream-trace", "true"),
        ("val-every", "0"),
        ("log-every", "0"),
        ("pend-cap", "measure"),
        ("max-events", "0"),
        ("max-appends", "0"),
    ] {
        d.0.insert(k.into(), v.into());
    }
    d.0.insert("k".into(), K.to_string());
    for (k, v) in [
        ("doc-spare", "32"),
        ("b", "100"),
        ("theta", "1"),
        ("build-frac", "0.8"),
    ] {
        d.0.entry(k.into()).or_insert(v.into());
    }
    let mut rng = StdRng::seed_from_u64(1);
    let wl = workload(&d, &mut rng);
    let cfg = log_cfg(&d, &wl);
    let (mm, kw) = setup_multimap(&wl);
    let mut m = MkseLog::setup(cfg, &mm, &kw, &wl.lens, wl.default_len, &mut rng);
    let mut h = History::default();
    let mut active = HashMap::new();
    for w in m.committed_writes() {
        h.add(w, &mut active);
    }
    h.initial = active.len();
    m.capture_writes = true;
    let mut state = ReplayState::after_setup(&wl, &mm);
    let mut repacks = 0;
    replay(
        &mut m,
        &wl,
        &kw,
        &ReplayOpts::from_args(&d),
        &mut state,
        &mut rng,
        |e, _, _| {
            if let Event::Action { act, .. } = e {
                repacks += act.doc_compactions;
                for b in act.batches {
                    assert_eq!(b.val_epoch, 0);
                    assert_eq!(b.writes.len(), K);
                    let first = h.versions.len();
                    for w in b.writes {
                        let slot = w.map(|w| h.add(w, &mut active));
                        if let Some(i) = slot {
                            assert!(h.versions[i].old.is_none_or(|j| j < first));
                        }
                        h.slots.push(slot);
                    }
                }
            }
        },
    );
    assert!(!m.halted, "{}", m.halt_reason);
    assert_eq!(m.val_rebuilds, 0);
    assert!(!h.slots.is_empty());
    h.live = active.len();
    eprintln!(
        "appends={} doc_repacks={repacks} val_rebuilds={} pending_at_snapshot={} pending_end={} initial={} final={} batches={} writes={} kills={}",
        m.total_appends,
        m.val_rebuilds,
        m.pend_snap_max,
        m.pend_total,
        h.initial,
        h.live,
        h.slots.len() / K,
        h.versions.len() - h.initial,
        h.versions.len() - h.live
    );
    h
}

// Same positional keys and kill tags as the ValMap evaluator; all loads
// for a seed use the same hashes reduced modulo their own bucket count.
fn simulate(h: &History, seed: u64, mu: usize) -> String {
    let mut keys = StdRng::seed_from_u64(seed ^ 5);
    let owner = OwnerKeys::random(&mut keys);
    let layout = Table::new(
        Params {
            mu,
            p: 1,
            // Match the evaluator's shared layout. Enumerate all S hashes below.
            s: 4,
            alpha: 20,
            sigma: 16,
            evict: Evict::Bfs,
            disc: Discipline::Paper,
            bfs_max_branch: 2,
            bfs_max_depth: 64,
            val_len: 8157,
        },
        &mut keys,
    );
    let mut tags = HashSet::new();
    let mut item = |k: &Key| {
        let (lk, dk) = uokvs::derive(&owner.cap(&k.label), k.idx);
        let pos = (0..S)
            .map(|j| layout.hpos(&lk, j as u8) as u64)
            .collect::<Vec<_>>();
        let digest = blake3::keyed_hash(&dk, b"ValMap kill tag");
        let tag =
            u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()) % (bench::fp::P - 1) + 1;
        assert!(tags.insert(tag));
        (pos, tag)
    };
    let mut rng = StdRng::seed_from_u64(seed ^ 6);
    let mut table = waves::Table::new(mu);
    let mut live = HashMap::new();
    let mut status = "complete";
    let mut stage = "replay";
    for chunk in h.versions[..h.initial].chunks(K) {
        let ops: Vec<_> = chunk
            .iter()
            .map(|v| {
                let x = item(&v.key);
                live.insert(live.len(), x.clone());
                OpIn {
                    insert: Some(x),
                    kill: None,
                    no_kill_slot: true,
                }
            })
            .collect();
        if let Err(e) = table.batch(&ops, &mut rng) {
            status = e;
            stage = "setup";
            break;
        }
    }
    let setup_peak = table.peak;
    table.peak = 0;
    let mut exhausted = 0;
    let mut completed = 0;
    let mut writes = 0;
    let mut checked_live = 0;
    if stage == "replay" {
        for batch in h.slots.chunks_exact(K) {
            let mut real = 0;
            let ops: Vec<_> = batch
                .iter()
                .map(|slot| {
                    let Some(i) = *slot else {
                        return OpIn::default();
                    };
                    real += 1;
                    let v = &h.versions[i];
                    let kill = v.old.map(|j| live.remove(&j).unwrap());
                    let x = item(&v.key);
                    live.insert(i, x.clone());
                    OpIn {
                        insert: Some(x),
                        kill,
                        no_kill_slot: false,
                    }
                })
                .collect();
            if let Err(e) = table.batch(&ops, &mut rng) {
                status = e;
                break;
            }
            exhausted = exhausted.max(table.exhausted());
            writes += real;
            completed += 1;
        }
        if status == "complete" {
            assert_eq!(live.len(), h.live);
            for (p, t) in live.values() {
                assert!(table.contains(p, *t));
            }
            checked_live = live.len();
        }
    }
    format!(
        "{seed},{mu},{},{},{},{},{stage},{status},{completed},{writes},{setup_peak},{},{exhausted},{},{checked_live},{}",
        h.initial,
        h.live,
        h.slots.len() / K,
        h.versions.len() - h.initial,
        table.peak,
        table.mark_peak,
        table.exhausted_on_overflow
    )
}
fn main() {
    let args = Args::parse(&std::env::args().collect::<Vec<_>>());
    assert!(args.b("trace"), "supply --trace TSV");
    let h = collect(&args);
    if args.b("counts-only") {
        println!("batch,writes,live");
        let (mut writes, mut live) = (0, h.initial);
        println!("0,0,{live}");
        for (b, slots) in h.slots.chunks_exact(K).enumerate() {
            for &i in slots.iter().flatten() {
                writes += 1;
                live += usize::from(h.versions[i].old.is_none());
            }
            println!("{},{writes},{live}", b + 1);
        }
        assert_eq!(live, h.live);
        return;
    }
    let sizes = args
        .s("loads", "45,50,55,60,65,70,75,80,85,90")
        .split(',')
        .map(|s| {
            let pct = s.parse::<usize>().unwrap();
            assert!((1..=100).contains(&pct));
            (h.live * 100).div_ceil(pct)
        })
        .chain(args.0.get("mu").map(|s| s.parse().unwrap()))
        .collect::<Vec<_>>();
    let n = args.u("seeds", 18);
    assert!(n > 0);
    println!(
        "seed,mu,initial,final_live,batches,writes,stage,status,complete_batches,complete_writes,setup_peak,replay_peak,exhausted_peak,mark_peak,checked_live,exhausted_on_overflow"
    );
    for mu in sizes {
        let rows: Vec<_> = (1..=n)
            .into_par_iter()
            .map(|seed| simulate(&h, seed as u64, mu))
            .collect();
        for row in rows {
            println!("{row}");
        }
        eprintln!("mu={mu} seeds={n}");
    }
}
