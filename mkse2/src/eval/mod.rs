//! Executed ValMap comparison. Unlike the inexpensive placement sweep,
//! every measured write reaches the serialized database used for searches.
pub mod doc_reads;
mod drivers;
mod field;
mod gc;
mod hybrid;
#[cfg(feature = "class-group")]
mod kem;
mod optimized;
pub mod read_only;
mod records;
mod wave;

use crate::{
    walk::OpIn,
    waves::{K, S},
};
use mkse::{
    mkse_log::{MkseLog, ValWrite},
    uokvs::{self, Discipline, Evict, Key, OwnerKeys, Params, Table},
    workload::{Args, Event, ReplayOpts, ReplayState, log_cfg, replay, setup_multimap, workload},
};
use rand::{Rng, SeedableRng, rngs::StdRng, seq::index};
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    time::Instant,
};

#[derive(Clone)]
struct Value {
    key: Key,
    lk: [u8; 32],
    dk: [u8; 32],
    data: Vec<u8>,
    pos: Vec<u64>,
    tag: u64,
}
impl Value {
    fn item(&self) -> (Vec<u64>, u64) {
        (self.pos.clone(), self.tag)
    }
}

struct Batch {
    ops: Vec<OpIn>,
    values: Vec<Option<Value>>,
    queries: Vec<Value>,
    live: usize,
}

#[derive(Clone)]
struct Config {
    mu: usize,
    bytes: usize,
    seed: u64,
    full: bool,
    pir: String,
    t: usize,
    one_s: usize,
    schedule: wave::Schedule,
}

impl Config {
    fn layout(&self) -> (Table, OwnerKeys) {
        let mut rng = StdRng::seed_from_u64(self.seed ^ 5);
        let owner = OwnerKeys::random(&mut rng);
        let table = Table::new(
            Params {
                mu: self.mu,
                p: 1,
                s: self.one_s,
                alpha: 20,
                sigma: 16,
                evict: Evict::Bfs,
                disc: Discipline::Paper,
                bfs_max_branch: 2,
                bfs_max_depth: 64,
                val_len: self.bytes,
            },
            &mut rng,
        );
        (table, owner)
    }
}

type Writes = Vec<Option<ValWrite>>;
fn trace_args(cfg: &Config, a: &Args, n: usize) -> Args {
    let mut d = Args(a.0.clone());
    let fraction = a.f("build-frac", 0.8);
    assert!(
        (0.0..1.0).contains(&fraction),
        "expected --build-frac in [0,1)"
    );
    d.0.insert("build-frac".into(), fraction.to_string());
    if a.u("max-events", 0) == 0 {
        d.0.insert("stream-trace".into(), "true".into());
    }
    for (k, v) in [
        ("k", K),
        ("b", a.u("b", 20)),
        ("theta", a.u("theta", 1)),
        (
            "bucket-bytes",
            cfg.bytes + uokvs::NONCE + uokvs::META + uokvs::CHECK,
        ),
        ("max-events", a.u("max-events", 0)),
        ("max-appends", a.u("b", 20) * n),
    ] {
        d.0.insert(k.into(), v.to_string());
    }
    if a.b("bounded-waves")
        || matches!(
            a.s("variant", "all").as_str(),
            "optimized" | "rebuild" | "policies"
        )
    {
        // Separate DocMap repacks from ValMap rebuilds. Pending postings
        // cannot outnumber log appends between scheduled rebuilds.
        let period = a.u("val-every", 1_000_000);
        assert!(period > 0);
        d.0.insert("pend-cap".into(), period.to_string());
    }
    d
}

// Hold at most one epoch of sampled writes. A public rebuild changes
// version keys even when the surviving payloads are identical.
fn trace(
    cfg: &Config,
    a: &Args,
    n: usize,
    workers: Option<&rayon::ThreadPool>,
    mut emit: impl FnMut(u32, Writes, Vec<Writes>),
) {
    let d = trace_args(cfg, a, n);
    let mut rng = StdRng::seed_from_u64(cfg.seed);
    let wl = workload(&d, &mut rng);
    let params = log_cfg(&d, &wl);
    let (mm, kw) = setup_multimap(&wl);
    let mut m = MkseLog::setup(params, &mm, &kw, &wl.lens, wl.default_len, &mut rng);
    let mut setup = m.committed_writes().into_iter().map(Some).collect();
    m.capture_writes = true;
    let mut state = ReplayState::after_setup(&wl, &mm);
    let (mut epoch, mut count) = (0, 0);
    let mut batches = vec![];
    let mut opts = ReplayOpts::from_args(&d);
    let mut docs = a.0.get("doc-out").map(|path| {
        opts.search_every = d.u("b", 20);
        doc_reads::ReplayReads::new(path, a, workers.expect("DocMap worker pool"))
    });
    replay(
        &mut m,
        &wl,
        &kw,
        &opts,
        &mut state,
        &mut rng,
        |e, log, _| {
            if let Some(reader) = &mut docs {
                reader.observe(log, &e, count);
            }
            if let Event::Action { act, .. } = e {
                for batch in act.batches {
                    if n > 0 && count == n {
                        break;
                    }
                    if let Some(new_base) = batch.new_base {
                        if !batches.is_empty() || epoch == 0 {
                            emit(
                                epoch,
                                std::mem::take(&mut setup),
                                std::mem::take(&mut batches),
                            );
                        }
                        epoch = batch.val_epoch;
                        setup = new_base.into_iter().map(Some).collect();
                    }
                    assert_eq!(batch.val_epoch, epoch);
                    assert_eq!(batch.writes.len(), K);
                    batches.push(batch.writes);
                    count += 1;
                }
            }
        },
    );
    assert!(!m.halted, "trace generation halted: {}", m.halt_reason);
    assert!(
        count > 0 && (n == 0 || count == n),
        "insufficient complete trace batches. Increase --max-events or decrease --b"
    );
    if let Some(reader) = docs {
        reader.finish();
    }
    emit(epoch, setup, batches);
}

fn synthetic(cfg: &Config, load: f64, n: usize) -> (Writes, Vec<Writes>) {
    let count = (cfg.mu as f64 * load) as usize;
    assert!(
        (K..=cfg.mu).contains(&count),
        "synthetic workload needs at least 31 live keys and load <= 1"
    );
    let mut rng = StdRng::seed_from_u64(cfg.seed);
    let mut data = StdRng::seed_from_u64(cfg.seed ^ 532);
    let key = |id: usize| Key::flat(&(id as u64).to_le_bytes());
    let mut make = |old: Option<Key>, key: Key| {
        let mut value = vec![0; cfg.bytes];
        data.fill(value.as_mut_slice());
        Some(ValWrite { old, key, value })
    };
    let mut live: Vec<_> = (1..=count).map(key).collect();
    let setup = live.iter().map(|k| make(None, k.clone())).collect();
    let batches = (0..n)
        .map(|i| {
            index::sample(&mut rng, count, K)
                .into_iter()
                .enumerate()
                .map(|(j, slot)| {
                    let k = key(count + i * K + j + 1);
                    make(Some(std::mem::replace(&mut live[slot], k.clone())), k)
                })
                .collect()
        })
        .collect();
    (setup, batches)
}

fn inputs(cfg: &mut Config, a: &Args, setup: Writes, raw: Vec<Writes>) -> (Vec<Value>, Vec<Batch>) {
    if a.b("trace") && !a.b("mu") {
        let live = setup.len()
            + raw
                .iter()
                .flatten()
                .flatten()
                .filter(|w| w.old.is_none())
                .count();
        let load = a.f("load", 0.45);
        assert!(load > 0.0 && load <= 1.0);
        cfg.mu = ((live as f64 / load).ceil() as usize)
            .max(64)
            .next_power_of_two();
    }
    if a.b("bounded-waves") {
        // Reserve every public slot, including dummies, against the epoch
        // budget. The live count is monotone after coalescing replacements.
        cfg.mu = cfg.mu.max(65536).max(raw.len() * K).next_power_of_two();
        assert!(cfg.mu <= 1 << 25, "outside the tabulated placement bounds");
        let max_live = setup.len()
            + raw
                .iter()
                .flatten()
                .flatten()
                .filter(|w| w.old.is_none())
                .count();
        assert!(max_live <= cfg.mu * 45 / 100 && raw.len() <= cfg.mu / K);
    }
    let (layout, owner) = cfg.layout();
    let mut used = HashSet::new();
    let mut build = |write: ValWrite| {
        let old = write.old;
        let (lk, dk) = uokvs::derive(&owner.cap(&write.key.label), write.key.idx);
        let pos = (0..S).map(|j| layout.hpos(&lk, j as u8) as u64).collect();
        let digest = blake3::keyed_hash(&dk, b"ValMap kill tag");
        let tag =
            u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()) % (bench::fp::P - 1) + 1;
        assert!(used.insert(tag), "reused key or tag collision");
        assert!(write.value.len() <= cfg.bytes);
        let new = Value {
            key: write.key,
            lk,
            dk,
            data: write.value,
            pos,
            tag,
        };
        (old, new)
    };
    let setup: Vec<_> = setup.into_iter().flatten().map(|w| build(w).1).collect();
    if raw.is_empty() {
        return (setup, Vec::new());
    }
    let mut query_rng = StdRng::seed_from_u64(cfg.seed ^ 492);
    let mut active = setup.clone();
    let mut slots: HashMap<_, _> = active
        .iter()
        .enumerate()
        .map(|(i, v)| (v.key.clone(), i))
        .collect();
    let mut batches = vec![];
    for writes in raw {
        let mut ops = vec![];
        let mut values = vec![];
        for w in writes {
            let (kill, new) = if let Some(write) = w {
                let (old, v) = build(write);
                let kill = old.map(|key| {
                    let slot = slots.remove(&key).expect("missing previous version");
                    let old = active.swap_remove(slot);
                    if slot < active.len() {
                        slots.insert(active[slot].key.clone(), slot);
                    }
                    old.item()
                });
                assert!(slots.insert(v.key.clone(), active.len()).is_none());
                active.push(v.clone());
                (kill, Some(v))
            } else {
                (None, None)
            };
            ops.push(OpIn {
                kill,
                insert: new.as_ref().map(Value::item),
                no_kill_slot: false,
            });
            values.push(new);
        }
        let checks = a.u("checks", 1);
        let all = &active;
        let queries = if checks == 0 || checks >= all.len() {
            all.clone()
        } else {
            // Include a just-written version even in a one-key sample.
            let mut q = vec![
                values
                    .iter()
                    .flatten()
                    .find(|v| slots.contains_key(&v.key))
                    .unwrap_or(&all[0])
                    .clone(),
            ];
            for i in index::sample(&mut query_rng, all.len(), checks) {
                if q.len() == checks {
                    break;
                }
                if all[i].tag != q[0].tag {
                    q.push(all[i].clone());
                }
            }
            q
        };
        batches.push(Batch {
            ops,
            values,
            queries,
            live: active.len(),
        });
    }

    (setup, batches)
}

#[derive(Default, Clone)]
struct Metrics {
    setup: f64,
    setup_rounds: usize,
    setup_control: usize,
    setup_owner: usize,
    write: f64,
    read: f64,
    server: f64,
    party_s: [f64; 2],
    server_wall: f64,
    reader_key: f64,
    client_open: f64,
    kem_work: f64,
    refresh: f64,
    dpf: f64,
    owner: usize,
    control: usize,
    record: usize,
    rounds: usize,
    read_rounds: usize,
    probes: usize,
    merges: usize,
    refreshes: usize,
    checked: usize,
    up: usize,
    down: usize,
    state: usize,
    hint: usize,
    row: usize,
    aux: usize,
    dealer: u64,
    field_dealer: u64,
    gates: u64,
    inputs: u64,
    triples: u64,
    ands: u64,
    dabits: u64,
    edabits: u64,
    setup_peak: usize,
    buffer_peak: usize,
    exhausted_peak: usize,
    mark_peak: usize,
    replacements: usize,
    writes: usize,
}

pub fn run(args: &[String]) {
    let a = Args::parse(args);
    for k in a.0.keys() {
        assert!(
            matches!(
                k.as_str(),
                "variant"
                    | "mu"
                    | "load"
                    | "bytes"
                    | "batches"
                    | "checks"
                    | "seed"
                    | "kem"
                    | "pir"
                    | "t"
                    | "optimized-capacity"
                    | "optimized-progress"
                    | "one-s"
                    | "wave-rounds"
                    | "record-threads"
                    | "naive-batches"
                    | "one-batches"
                    | "matched-batches"
                    | "matched-out"
                    | "plan-only"
                    | "pilot-per-epoch"
                    | "bounded-waves"
                    | "doc-out"
                    | "doc-sizes"
                    | "doc-trials"
                    | "doc-buckets"
                    | "wave-progress"
                    | "val-every"
                    | "trace"
                    | "build-frac"
                    | "doc-spare"
                    | "max-events"
                    | "b"
                    | "theta"
                    | "out"
            ),
            "unknown evaluate argument --{k}"
        );
    }
    let kem = a.s(
        "kem",
        if cfg!(feature = "class-group") {
            "class-group"
        } else {
            "scalar"
        },
    );
    assert!(matches!(kem.as_str(), "scalar" | "class-group"));
    let cfg = Config {
        mu: a.u("mu", 128),
        bytes: a.u("bytes", 8157),
        seed: a.u("seed", 1) as u64,
        full: kem == "class-group",
        pir: a.s("pir", "frodo"),
        t: a.u("t", 8),
        one_s: a.u("one-s", 4),
        schedule: match a.0.get("wave-rounds").map(String::as_str) {
            None => wave::Schedule::default(),
            Some("10") => wave::Schedule::Garbled,
            Some("14") => wave::Schedule::Hybrid,
            Some("18") => wave::Schedule::Convert,
            _ => panic!("--wave-rounds must be 10, 14 or 18"),
        },
    };
    assert!(
        cfg.mu.is_power_of_two()
            && cfg.mu >= 2
            && (1..=8).contains(&cfg.t)
            && (1..=u16::MAX as usize).contains(&cfg.bytes)
    );
    assert!(!a.b("trace") || (cfg.bytes >= 40 && a.u("b", 20) > 0));
    if a.b("doc-spare") {
        let spare = a.f("doc-spare", 0.2);
        assert!(
            a.b("trace") && spare.is_finite() && spare >= 0.0,
            "--doc-spare requires a trace and a nonnegative spare-row ratio"
        );
    }
    assert!(matches!(cfg.pir.as_str(), "frodo" | "spiral") && (2..=S).contains(&cfg.one_s));
    let variant = a.s("variant", "all");
    assert!(matches!(
        variant.as_str(),
        "all" | "one-server" | "naive" | "waves" | "optimized" | "rebuild" | "policies"
    ));
    let deferred = matches!(variant.as_str(), "optimized" | "rebuild" | "policies");
    let policies = variant == "policies";
    if policies {
        assert!(
            !a.b("naive-batches") && !a.b("one-batches"),
            "policies require equal lengths"
        );
    }
    let third = if deferred { "optimized" } else { "waves" };
    if deferred {
        assert!(
            a.b("mu")
                && a.b("optimized-capacity")
                && !a.b("bounded-waves")
                && !a.b("wave-rounds")
                && !a.b("plan-only")
                && !a.b("pilot-per-epoch"),
            "specify --mu and --optimized-capacity for deferred placement"
        );
    } else {
        assert!(!a.b("optimized-capacity"));
    }
    if a.b("bounded-waves") {
        assert!(
            a.b("trace")
                && !a.b("mu")
                && a.f("load", 0.45) == 0.45
                && cfg.t == 8
                && K == 31
                && S == 8
                && crate::waves::Q == 56
                && crate::waves::WAVES == 4,
            "unexpected bounded placement parameters"
        );
    }
    let mut wave_progress = a.0.get("wave-progress").map(|path| {
        assert!(
            variant == "waves" && a.b("bounded-waves") && a.u("batches", 0) == 0
                && a.u("checks", 1) == 1 && cfg.schedule.rounds() == 14
        );
        let mut file = std::fs::File::create_new(path).expect("create new progress CSV");
        writeln!(file,"epoch,mu,initial,batch,live,writes,kills,checked,write_rounds,setup_peak,buffer_peak,exhausted_peak,mark_peak,setup_s,write_s,read_s,elapsed_s,read_mode,record_threads,read_server_wall_s,owner_bytes,control_bytes,record_bytes,hint_delta_bytes,read_up_bytes,read_down_bytes").unwrap();
        file
    });
    let clock = Instant::now();
    let planning = a.b("plan-only");
    let pilot = a.u("pilot-per-epoch", 0);
    if planning || pilot > 0 {
        assert!(
            a.b("trace")
                && variant == "all"
                && a.u("batches", 0) == 0
                && !a.b("matched-out")
                && !a.b("one-batches")
                && !a.b("naive-batches")
                && !(planning && pilot > 0),
            "use planning or per-epoch pilots on a complete three-way trace"
        );
    }
    if a.b("doc-out") {
        assert!(
            a.b("trace") && !planning && pilot == 0,
            "DocMap reads require a measured history replay"
        );
    }
    // Share one bounded pool across ValMap, DocMap and one-server PIR.
    let available = std::thread::available_parallelism().map_or(1, usize::from);
    let threads = a.u("record-threads", available.min(96));
    assert!(threads > 0, "--record-threads must be positive");
    let workers = (!planning).then(|| {
        eprintln!("evaluation workers={threads} available={available}");
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|n| format!("record-{n}"))
            .build()
            .expect("create record workers")
    });
    if a.b("out") && a.b("trace") {
        let source = std::fs::canonicalize(a.s("trace", "")).expect("trace path");
        assert_ne!(
            Some(source),
            std::fs::canonicalize(a.s("out", "")).ok(),
            "output would overwrite the trace"
        );
    }
    let limit = |flag| match a.u(flag, 0) {
        0 => usize::MAX,
        cap => cap,
    };
    let caps = [limit("naive-batches"), limit("one-batches"), usize::MAX];
    // A single optimized replay can record the old walk's exact prefix
    // without stopping or repeating the partial epoch.
    let common = if a.b("matched-batches") {
        assert!(
            (variant == "optimized" || policies)
                && a.b("matched-out")
                && !a.b("naive-batches")
                && !a.b("one-batches")
                && a.u("matched-batches", 0) > 0,
            "--matched-batches requires optimized or policies and --matched-out"
        );
        a.u("matched-batches", 0)
    } else {
        caps[0].min(caps[1])
    };
    let mut completed = 0usize;
    let mut matched = if a.b("matched-out") {
        assert!(
            matches!(variant.as_str(), "all" | "rebuild") || a.b("matched-batches"),
            "matched output requires a comparison or --matched-batches"
        );
        let path = a.s("matched-out", "");
        assert_ne!(path, a.s("out", ""), "use separate output paths");
        Some(std::fs::File::create_new(path).expect("create fresh matched output"))
    } else {
        None
    };
    let mut out: Box<dyn Write> = if a.b("out") {
        Box::new(std::fs::File::create(a.s("out", "")).unwrap())
    } else {
        Box::new(std::io::stdout())
    };
    if planning {
        writeln!(
            out,
            "epoch,mu,initial,batches,writes,kills,naive_prefix,naive_status"
        )
        .unwrap();
        trace(&cfg, &a, 0, None, |epoch, base, changes| {
            let mut epoch_cfg = cfg.clone();
            epoch_cfg.seed ^= u64::from(epoch) << 32;
            let (setup, batches) = inputs(&mut epoch_cfg, &a, base, changes);
            let (prefix, status) = drivers::walk_prefix(&epoch_cfg, &setup, &batches);
            let writes = batches.iter().flat_map(|b| &b.values).flatten().count();
            let kills = batches
                .iter()
                .flat_map(|b| &b.ops)
                .filter(|op| op.kill.is_some())
                .count();
            writeln!(
                out,
                "{epoch},{},{},{},{writes},{kills},{prefix},{status}",
                epoch_cfg.mu,
                setup.len(),
                batches.len()
            )
            .unwrap();
            out.flush().unwrap();
            eprintln!(
                "plan epoch={epoch} mu={} batches={} naive_prefix={prefix} naive_status={status}",
                epoch_cfg.mu,
                batches.len()
            );
        });
        return;
    }
    let header = "variant,status,workload,seed,mu,initial,live,batches,slots,writes,kills,s,t,kem,pir,payload_bytes,row_bytes,aux_rows,setup_s,write_s,probes,merges,write_rounds,owner_bytes,control_bytes,record_bytes,refreshes,refresh_s,kill_dpf_s,gc_inputs,gc_ands,gc_dealer_bytes,fp_triples,and64_triples,dabits,edabits,client_state_bytes,hint_delta_bytes,checked,read_rounds,read_up_bytes,read_down_bytes,read_server_s,read_s,epoch,wave_rounds_per_batch,field_dealer_bytes,record_threads,read_mode,read_server_wall_s";
    let header = if a.b("bounded-waves") {
        format!("{header},setup_peak,buffer_peak,exhausted_peak,mark_peak")
    } else {
        header.to_owned()
    };
    let header = if deferred {
        format!(
            "{header},setup_peak,buffer_peak,exhausted_peak,physical_initial,physical_final,setup_rounds,setup_control_bytes,setup_owner_bytes"
        )
    } else {
        header
    };
    writeln!(out, "{header}").unwrap();
    if let Some(file) = &mut matched {
        writeln!(file, "{header}").unwrap();
    }
    let mut optimized_progress = a.0.get("optimized-progress").map(|path| {
        assert!(variant == "optimized" && a.b("trace") && a.u("checks", 1) == 1);
        let mut file = std::fs::File::create_new(path).expect("fresh optimized progress CSV");
        writeln!(file, "{header}").unwrap();
        file
    });
    let mut failed = false;
    let mut verified = 0;
    let mut evaluate = |epoch: u32, base: Writes, changes: Vec<Writes>| {
        let mut cfg = cfg.clone();
        cfg.seed ^= u64::from(epoch) << 32;
        let (setup, mut batches) = inputs(&mut cfg, &a, base, changes);
        if pilot > 0 {
            // Truncate only after full-epoch sizing and query selection.
            batches.truncate(pilot);
        }
        // Size the table from the whole epoch, including any suffix skipped
        // by the slower baselines. All variants reuse the same input objects.
        let common_len = common.saturating_sub(completed).min(batches.len());
        let capacity = a.u("optimized-capacity", 0);
        if deferred {
            assert!(
                capacity >= setup.len()
                    && capacity % K == 0
                    && capacity + K * batches.len() <= cfg.mu * 45 / 100,
                "epoch {epoch} violates the padded capacity or 45% load cap"
            );
        }
        // All three drivers receive the very same snapshot, slots and selected reads.
        let mut names = ["naive", "one-server", third];
        if policies {
            names = ["one-server", "one-keep", "optimized"];
            names.rotate_left(epoch as usize % 3);
        }
        for (name, limit) in names.into_iter().zip(caps) {
            if completed >= limit
                || (!matches!(variant.as_str(), "all" | "rebuild" | "policies") && variant != name)
            {
                continue;
            }
            let batches = &batches[..(limit - completed).min(batches.len())];
            let mut m = Metrics::default();
            eprintln!(
                "evaluate epoch={epoch} variant={name} mu={} initial={} batches={}",
                cfg.mu,
                setup.len(),
                batches.len()
            );
            let start = Instant::now();
            let one = matches!(name, "one-server" | "one-keep");
            let row = |batches: &[Batch], m: &Metrics, status: &str| {
                let optimized = name == "optimized";
                // Prefix snapshots must remain O(1) per completed batch.
                let (real, kills) = if optimized {
                    (m.writes, m.replacements)
                } else {
                    (
                        batches
                            .iter()
                            .map(|b| b.values.iter().flatten().count())
                            .sum(),
                        batches
                            .iter()
                            .flat_map(|b| &b.ops)
                            .filter(|op| op.kill.is_some())
                            .count(),
                    )
                };
                let mut fields = vec![
                    name.to_string(),
                    status.into(),
                    if a.b("trace") {
                        "trace".into()
                    } else {
                        "synthetic".into()
                    },
                    cfg.seed.to_string(),
                    cfg.mu.to_string(),
                    setup.len().to_string(),
                    batches.last().map_or(setup.len(), |b| b.live).to_string(),
                    batches.len().to_string(),
                    (K * batches.len()).to_string(),
                    real.to_string(),
                    kills.to_string(),
                    (if one { cfg.one_s } else { S }).to_string(),
                    (if one || optimized { 0 } else { cfg.t }).to_string(),
                    if one {
                        "none".into()
                    } else if optimized {
                        "aes-256-gcm".into()
                    } else {
                        kem.clone()
                    },
                    if one { cfg.pir.clone() } else { "dpf".into() },
                    cfg.bytes.to_string(),
                    m.row.to_string(),
                    m.aux.to_string(),
                    m.setup.to_string(),
                    m.write.to_string(),
                    m.probes.to_string(),
                    m.merges.to_string(),
                    m.rounds.to_string(),
                    m.owner.to_string(),
                    m.control.to_string(),
                    m.record.to_string(),
                    m.refreshes.to_string(),
                    m.refresh.to_string(),
                    m.dpf.to_string(),
                    m.inputs.to_string(),
                    m.gates.to_string(),
                    m.dealer.to_string(),
                    m.triples.to_string(),
                    m.ands.to_string(),
                    m.dabits.to_string(),
                    m.edabits.to_string(),
                    m.state.to_string(),
                    m.hint.to_string(),
                    m.checked.to_string(),
                    m.read_rounds.to_string(),
                    m.up.to_string(),
                    m.down.to_string(),
                    m.server.to_string(),
                    m.read.to_string(),
                    epoch.to_string(),
                    if name == "waves" {
                        cfg.schedule.rounds().to_string()
                    } else if optimized {
                        "4".into()
                    } else {
                        String::new()
                    },
                    m.field_dealer.to_string(),
                    threads.to_string(),
                    if one {
                        cfg.pir.clone()
                    } else {
                        "concurrent".into()
                    },
                    m.server_wall.to_string(),
                ];
                if a.b("bounded-waves") {
                    fields.extend(
                        [m.setup_peak, m.buffer_peak, m.exhausted_peak, m.mark_peak].map(|n| {
                            if name == "waves" {
                                n.to_string()
                            } else {
                                String::new()
                            }
                        }),
                    );
                }
                if deferred {
                    fields.extend(
                        [
                            m.setup_peak,
                            m.buffer_peak,
                            m.exhausted_peak,
                            capacity,
                            capacity + K * batches.len(),
                            m.setup_rounds,
                            m.setup_control,
                            m.setup_owner,
                        ]
                        .map(|v| {
                            if optimized || name == "one-keep" {
                                v.to_string()
                            } else {
                                String::new()
                            }
                        }),
                    );
                }
                fields.join(",")
            };
            let mut checkpoint = None;
            let mut progress = |done: usize, current: &Metrics| {
                if let Some(file) = optimized_progress.as_mut() {
                    assert!(done > 0 && current.checked == done && current.rounds == 4 * done);
                    writeln!(file, "{}", row(&batches[..done], current, "ok")).unwrap();
                    file.flush().unwrap();
                }
                if let Some(file) = wave_progress.as_mut() {
                    let m = current;
                    assert!(done > 0 && m.checked == done && m.rounds == 14 * done);
                    writeln!(
                        file,
                        "{epoch},{},{},{done},{},{},{},{},{},{},{},{},{},{},{},{},{},concurrent,{threads},{},{},{},{},{},{},{}",
                        cfg.mu,
                        setup.len(),
                        batches[done - 1].live,
                        m.writes,
                        m.replacements,
                        m.checked,
                        m.rounds,
                        m.setup_peak,
                        m.buffer_peak,
                        m.exhausted_peak,
                        m.mark_peak,
                        m.setup,
                        m.write,
                        m.read,
                        clock.elapsed().as_secs_f64(),
                        m.server_wall,
                        m.owner,
                        m.control,
                        m.record,
                        m.hint,
                        m.up,
                        m.down
                    )
                    .unwrap();
                    file.flush().unwrap();
                }
                if done > 0 && done == common_len {
                    checkpoint = Some(current.clone());
                }
                if done > 0 && done % 100 == 0 {
                    eprintln!(
                        "progress variant={name} batches={done}/{} elapsed={:.1}s",
                        batches.len(),
                        start.elapsed().as_secs_f64()
                    );
                }
            };
            let result = workers.as_ref().unwrap().install(|| match name {
                "one-server" | "one-keep" => {
                    let policy = match (policies, name) {
                        (false, _) => drivers::OnePolicy::Original,
                        (_, "one-keep") => drivers::OnePolicy::Keep(capacity),
                        _ => drivers::OnePolicy::Reuse(capacity),
                    };
                    drivers::one(&cfg, policy, &setup, batches, &mut m, start, &mut progress)
                }
                "naive" => drivers::naive(&cfg, &setup, batches, &mut m, start, &mut progress),
                "optimized" => optimized::run(
                    &cfg,
                    epoch,
                    capacity,
                    &setup,
                    batches,
                    &mut m,
                    start,
                    &mut progress,
                ),
                _ => drivers::waves(&cfg, &setup, batches, &mut m, start, &mut progress),
            });
            let status = result.err().unwrap_or("ok");
            failed |= status != "ok";
            if status == "ok" {
                assert_eq!(
                    m.checked,
                    batches.iter().map(|b| b.queries.len()).sum::<usize>()
                );
            }
            verified += m.checked;
            if let Some(file) = &mut matched {
                if completed < common && status == "ok" {
                    let snapshot = if common_len == batches.len() {
                        &m
                    } else {
                        checkpoint.as_ref().expect("missing prefix metrics")
                    };
                    writeln!(file, "{}", row(&batches[..common_len], snapshot, status)).unwrap();
                    file.flush().unwrap();
                }
            }
            writeln!(out, "{}", row(batches, &m, status)).unwrap();
            out.flush().unwrap();
            eprintln!(
                "evaluate epoch={epoch} variant={name} status={status} checked={} write_rounds={}",
                m.checked, m.rounds
            );
        }
        completed += batches.len();
    };
    let n = a.u("batches", if a.b("trace") { 0 } else { 1 });
    if a.b("trace") {
        trace(&cfg, &a, n, workers.as_ref(), &mut evaluate);
    } else {
        assert!(n > 0);
        let (setup, raw) = synthetic(&cfg, a.f("load", 0.45), n);
        evaluate(0, setup, raw);
    }
    assert!(
        !a.b("matched-batches") || completed >= common,
        "requested prefix exceeds replay"
    );
    assert!(
        !failed,
        "at least one placement failed. See status in the CSV"
    );
    assert!(
        verified > 0,
        "no live keys to check. Lower --theta or increase --batches"
    );
}
