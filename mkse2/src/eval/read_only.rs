//! Static ValMap lookups. Build epoch zero once per layout and never replay edits.
use super::*;
use crate::reads::Mode;

pub(super) fn process_seconds() -> f64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes one timespec to a valid, aligned pointer.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut t) };
    assert_eq!(rc, 0, "process CPU clock unavailable");
    t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9
}

fn base(cfg: &Config, args: &Args) -> Writes {
    if !args.b("trace") {
        return synthetic(cfg, args.f("load", 0.3), 0).0;
    }
    let d = trace_args(cfg, args, 0);
    let mut rng = StdRng::seed_from_u64(cfg.seed);
    let wl = workload(&d, &mut rng);
    if args.b("expected-events") {
        let trace = wl.trace.as_ref().expect("expected a history trace");
        let total = args.u("expected-events", 0);
        assert_eq!(
            trace.history.as_ref().unwrap().events,
            total,
            "wrong trace length"
        );
        assert_eq!(trace.setup_events, total * 4 / 5, "wrong 80% split");
    }
    let params = log_cfg(&d, &wl);
    let (mm, kw) = setup_multimap(&wl);
    let log = MkseLog::setup(params, &mm, &kw, &wl.lens, wl.default_len, &mut rng);
    assert!(!log.halted, "base setup failed: {}", log.halt_reason);
    log.committed_writes().into_iter().map(Some).collect()
}

pub fn run(args: &[String]) {
    let mut a = Args::parse(args);
    for k in a.0.keys() {
        assert!(
            matches!(
                k.as_str(),
                "threads"
                    | "queries"
                    | "warmup"
                    | "out"
                    | "mu"
                    | "seed"
                    | "trace"
                    | "load"
                    | "kem"
                    | "bytes"
                    | "variant"
                    | "expected-live"
                    | "expected-events"
                    | "doc-spare"
                    | "val-every"
            ),
            "unknown read-only option --{k}"
        );
    }
    let threads = a.u("threads", 96);
    let count = a.u("queries", 100);
    let warmup = a.u("warmup", 5);
    let variant = a.s("variant", "all");
    let kem = a.s("kem", "class-group");
    assert!(matches!(
        variant.as_str(),
        "all" | "naive" | "waves" | "one-server"
    ));
    assert!(
        kem == "scalar" || (cfg!(feature = "class-group") && kem == "class-group"),
        "use --features class-group for the full benchmark"
    );
    let mut cfg = Config {
        mu: a.u("mu", 262144),
        seed: a.u("seed", 1) as u64,
        bytes: a.u("bytes", 8157),
        full: kem == "class-group",
        pir: "frodo".into(),
        t: 8,
        one_s: 4,
        schedule: wave::Schedule::default(),
    };
    assert!(threads > 0 && count > 0 && cfg.mu >= 64 && cfg.mu.is_power_of_two());
    assert!((40..=65535).contains(&cfg.bytes));
    // The full trace uses a smaller DocMap reserve and a longer ValMap
    // period. trace_args uses that period to size pending postings as well.
    a.0.entry("doc-spare".into()).or_insert_with(|| "32".into());
    assert!(a.f("doc-spare", 32.) >= 0.0);
    let base_start = Instant::now();
    for (k, v) in [
        ("b", "1000"),
        ("theta", "10"),
        ("build-frac", "0.8"),
        ("bounded-waves", "true"),
    ] {
        a.0.insert(k.into(), v.into());
    }
    // A given table size is fixed for all layouts. Do not use update-based sizing.
    let base = base(&cfg, &a);
    a.0.remove("bounded-waves");
    a.0.insert("mu".into(), cfg.mu.to_string());
    assert!(!base.is_empty() && base.len() <= cfg.mu);
    assert_eq!(
        a.u("expected-live", base.len()),
        base.len(),
        "unexpected epoch-zero base"
    );
    let (setup, _) = inputs(&mut cfg, &a, base, vec![]);
    eprintln!(
        "static base prepared in {:.1}s",
        base_start.elapsed().as_secs_f64()
    );
    let mut rng = StdRng::seed_from_u64(cfg.seed ^ 492);
    let draws: Vec<usize> = (0..warmup + count)
        .map(|_| rng.gen_range(0..setup.len()))
        .collect();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    let mut out: Box<dyn Write> = match a.0.get("out") {
        Some(path) => Box::new(std::fs::File::create_new(path).expect("fresh read CSV")),
        None => Box::new(std::io::stdout()),
    };
    writeln!(out,"variant,mode,query,base_index,mu,live,threads,payload_bytes,row_bytes,aux_rows,setup_s,wall_ms,cpu_ms,server_a_ms,server_b_ms,server_wall_ms,critical_est_ms,reader_key_ms,open_ms,kem_work_ms,other_ms,up_bytes,down_bytes,rounds,checked").unwrap();
    eprintln!(
        "static base={} mu={} threads={threads} kem={kem} warmup={warmup} queries={count}",
        setup.len(),
        cfg.mu
    );
    for name in ["one-server", "waves", "naive"] {
        if variant != "all" && variant != name {
            continue;
        }
        eprintln!("building static {name} table");
        let start = Instant::now();
        let mut meta = Metrics::default();
        // Keep only one encrypted table resident. Use the same pool for FrodoPIR.
        let mut one = (name == "one-server").then(|| {
            pool.install(|| drivers::one_setup(&cfg, &setup, &mut meta).expect("one-server setup"))
        });
        let vault = (name != "one-server")
            .then(|| pool.install(|| drivers::static_vault(&cfg, &setup, name == "naive")));
        if let Some(v) = &vault {
            meta.row = v.db.l;
            meta.aux = v.aux_rows();
        }
        let setup_s = start.elapsed().as_secs_f64();
        let modes = if one.is_some() { 1 } else { 3 };
        eprintln!("static {name} ready in {setup_s:.2}s");
        for (i, &slot) in draws.iter().enumerate() {
            // Rotate execution order and give all DPF modes identical key pairs.
            for j in 0..modes {
                let mode = [Mode::Serial, Mode::Isolated, Mode::Concurrent][(i + j) % modes];
                let label = match (name, mode) {
                    ("one-server", _) => "frodo",
                    (_, Mode::Serial) => "serial",
                    (_, Mode::Isolated) => "isolated",
                    (_, Mode::Concurrent) => "concurrent",
                };
                let value = &setup[slot];
                let mut coins = StdRng::seed_from_u64((cfg.seed ^ 622).wrapping_add(i as u64));
                let mut m = Metrics {
                    row: meta.row,
                    ..Metrics::default()
                };
                let cpu = process_seconds();
                pool.install(|| {
                    if let Some((table, pir, stash, _, _)) = &mut one {
                        drivers::query_one(
                            &cfg,
                            table,
                            pir,
                            stash,
                            std::slice::from_ref(value),
                            &mut m,
                        );
                    } else {
                        vault
                            .as_ref()
                            .unwrap()
                            .search_mode(&[value], &mut m, &mut coins, mode);
                    }
                });
                let cpu = process_seconds() - cpu;
                assert_eq!((m.checked, m.read_rounds), (1, 1));
                if i < warmup {
                    continue;
                }
                let [ta, tb] = m.party_s;
                let nonserver = m.read - m.server_wall;
                let other = nonserver - m.reader_key - m.client_open;
                // Hypothetical separate hosts with the measured per-party resources.
                // Concurrent mode already includes contention so report its wall time.
                let critical = if mode == Mode::Concurrent {
                    m.read
                } else {
                    nonserver + ta.max(tb)
                };
                let times = [
                    m.read,
                    cpu,
                    ta,
                    tb,
                    m.server_wall,
                    critical,
                    m.reader_key,
                    m.client_open,
                    m.kem_work,
                    other,
                ]
                .map(|s| format!("{:.6}", s * 1000.0))
                .join(",");
                writeln!(out,"{name},{label},{},{slot},{},{},{threads},{},{},{},{setup_s:.6},{times},{},{},{},{}",
                    i-warmup,cfg.mu,setup.len(),cfg.bytes,meta.row,meta.aux,m.up,m.down,m.read_rounds,m.checked).unwrap();
            }
            out.flush().unwrap();
            if i >= warmup && ((i + 1 - warmup) % 10 == 0 || i + 1 == draws.len()) {
                eprintln!(
                    "{name} checked {}/{} queries per mode",
                    i + 1 - warmup,
                    count
                );
            }
        }
    }
}
