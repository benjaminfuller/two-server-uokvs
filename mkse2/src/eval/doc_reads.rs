//! Concurrent DocMap retrieval during history replay and on a static base.
//! Time the retrieval of document rows after resolving the live pointers.
use super::{read_only::process_seconds, *};
use crate::reads::{BatchCode, Db};
use bench::dpf;
use mkse::pir_backend::FrodoPir;
use rand::seq::SliceRandom;

struct Case {
    word: String,
    matches: usize,
    docs: usize,
    bytes: usize,
    rows: Vec<usize>,
    trial: usize,
}

fn snapshot(a: &Args, sizes: &[usize], count: usize) -> (Db, usize, Vec<Case>) {
    let mut rng = StdRng::seed_from_u64(1);
    let wl = workload(a, &mut rng);
    let trace = wl.trace.as_ref().expect("history required");
    let events = trace.history.as_ref().unwrap().events;
    assert_eq!(events, a.u("expected-events", events));
    assert_eq!(trace.setup_events, events * 4 / 5);
    assert_eq!(wl.nb, a.u("expected-docs", wl.nb));
    let cfg = log_cfg(a, &wl);
    let width = cfg.doc_row_cipher_bytes();
    assert_eq!((cfg.doc_row_bytes, width), (1024, 1059));
    let mm = &trace.setup_mm;
    let words: Vec<_> = wl.mm_full.iter().map(|(w, _)| w.clone()).collect();
    let m = MkseLog::setup(cfg, mm, &words, &wl.lens, wl.default_len, &mut rng);
    assert!(!m.halted, "setup failed: {}", m.halt_reason);
    let live = m.doc_rows_in_use();
    assert!(live.windows(2).all(|w| w[0] < w[1]));
    eprintln!(
        "compact DocMap: {} live rows, {} base articles",
        live.len(),
        wl.nb
    );
    let mut cases = Vec::new();
    for &docs in sizes {
        let mut sample = StdRng::seed_from_u64(8361 ^ docs as u64);
        // If exact-frequency words are rare, cycle through them. Only when
        // none exist, take a seeded subset of the closest larger result.
        let matches = mm
            .iter()
            .map(|(_, ids)| ids.len())
            .filter(|&n| n >= docs)
            .min()
            .unwrap_or_else(|| panic!("no keyword matches at least {docs} documents"));
        let mut eligible: Vec<_> = mm.iter().filter(|(_, ids)| ids.len() == matches).collect();
        eligible.shuffle(&mut sample);
        eprintln!(
            "{docs} documents: {} keywords with {matches} matches",
            eligible.len()
        );
        for trial in 0..count {
            let (word, ids) = eligible[trial % eligible.len()];
            let ans = m.search(word);
            let mut found = ans.ids.clone();
            found.sort_unstable();
            assert_eq!(&found, ids);
            let select: HashSet<_> = ids.choose_multiple(&mut sample, docs).copied().collect();
            assert_eq!(select.len(), docs);
            let mut rows = Vec::new();
            let mut bytes = 0;
            let mut chunks = ans.doc_queries.iter();
            for id in ans.ids {
                let len = wl.lens[&id];
                let n = len.div_ceil(1024).max(1);
                let ptrs = chunks.by_ref().take(n);
                if select.contains(&id) {
                    bytes += len;
                    for &r in ptrs {
                        rows.push(
                            live.binary_search(&(r as u32))
                                .expect("stale document pointer"),
                        );
                    }
                } else {
                    assert_eq!(ptrs.count(), n);
                }
            }
            assert!(chunks.next().is_none());
            assert_eq!(
                rows.len(),
                select
                    .iter()
                    .map(|id| wl.lens[id].div_ceil(1024).max(1))
                    .sum::<usize>()
            );
            assert_eq!(rows.len(), rows.iter().collect::<HashSet<_>>().len());
            cases.push(Case {
                word: word.clone(),
                matches,
                docs,
                bytes,
                rows,
                trial,
            });
        }
    }
    drop(wl);
    let mut db = Db::new(live.len(), width);
    let mut coins = StdRng::seed_from_u64(1 ^ 0xe4c);
    for (i, r) in live.into_iter().enumerate() {
        db.set(i, &m.doc_row_cipher(r as usize, &mut coins));
        if (i + 1) % (1 << 23) == 0 {
            eprintln!("prepared {}/{} document rows", i + 1, db.rows);
        }
    }
    (db, width, cases)
}

fn check(case: &Case, db: &Db, rows: &[Vec<u8>], width: usize) {
    assert_eq!(rows.len(), case.rows.len());
    for (&i, r) in case.rows.iter().zip(rows) {
        assert_eq!(r.as_slice(), &db.row(i)[..width], "wrong document row {i}");
    }
}

fn describe(c: &Case, db: &Db, threads: usize) -> String {
    format!(
        "{},{},\"{}\",{},{},{},{},{}",
        c.docs,
        c.trial,
        c.word.replace('"', "\"\""),
        c.matches,
        c.bytes,
        c.rows.len(),
        db.rows,
        threads
    )
}

pub fn run(args: &[String]) {
    let mut a = Args::parse(args);
    for k in a.0.keys() {
        assert!(
            matches!(
                k.as_str(),
                "trace"
                    | "expected-events"
                    | "expected-docs"
                    | "doc-spare"
                    | "val-every"
                    | "threads"
                    | "queries"
                    | "sizes"
                    | "buckets"
                    | "out"
                    | "frodo"
                    | "parallel-only"
            ),
            "unknown option --{k}"
        );
    }
    assert!(a.b("trace"));
    let sizes = a.list("sizes", "1,10,100,1000");
    let threads = a.u("threads", 96);
    let count = a.u("queries", 5);
    let nb = a.u("buckets", 4096);
    assert!(
        threads > 0 && count > 0 && nb >= 3 && !sizes.is_empty() && sizes.iter().all(|&n| n > 0)
    );
    assert_eq!(sizes.len(), sizes.iter().collect::<HashSet<_>>().len());
    let period = a.u("val-every", 1_000_000);
    for (k, v) in [
        ("stream-trace", "true"),
        ("build-frac", "0.8"),
        ("bucket-bytes", "8192"),
        ("k", "31"),
        ("b", "1000"),
        ("theta", "10"),
        ("max-events", "0"),
        ("max-appends", "0"),
    ] {
        a.0.insert(k.into(), v.into());
    }
    a.0.insert("pend-cap".into(), period.to_string());
    let mut out =
        std::io::BufWriter::new(std::fs::File::create_new(&a.0["out"]).expect("new output file"));
    writeln!(out,"docs,trial,keyword,matches,document_bytes,rows,db_rows,threads,mode,buckets,replicas,row_bytes,passes,keys,rows_scanned,up_bytes,down_bytes,wall_ms,cpu_ms,server_a_ms,server_b_ms,server_wall_ms,prep_ms,checked").unwrap();
    out.flush().unwrap();
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build_global()
        .unwrap();
    let start = Instant::now();
    let (db, width, cases) = snapshot(&a, &sizes, count);
    eprintln!(
        "base built in {:.1}s, compact bytes={}, constructing {nb} buckets",
        start.elapsed().as_secs_f64(),
        db.bytes()
    );
    let start = Instant::now();
    let code = BatchCode::new(&db, nb, 3);
    assert_eq!(code.bytes(), 3 * db.bytes());
    let nonempty = code.data.iter().filter(|b| b.rows > 0).count();
    eprintln!(
        "batch code built in {:.1}s, bytes={} nonempty={nonempty}",
        start.elapsed().as_secs_f64(),
        code.bytes()
    );
    let prg = dpf::Prg::new();
    let warm = cases.iter().min_by_key(|c| c.docs).unwrap();
    let (rows, _) = code.read(&prg, &warm.rows, &mut StdRng::seed_from_u64(7));
    check(warm, &db, &rows, db.l);
    for (i, c) in cases.iter().enumerate() {
        let label = "concurrent";
        let mut coins = StdRng::seed_from_u64(5000 + i as u64);
        let cpu = process_seconds();
        let now = Instant::now();
        let (rows, cost) = code.read(&prg, &c.rows, &mut coins);
        let elapsed = now.elapsed().as_secs_f64() * 1e3;
        let cpu = (process_seconds() - cpu) * 1e3;
        check(c, &db, &rows, db.l);
        assert_eq!(cost.keys, nonempty * cost.rounds);
        assert_eq!(cost.rows_scanned, 3 * db.rows * cost.rounds);
        writeln!(
            out,
            "{},{label},{nb},3,{},{},{},{},{},{},{elapsed:.6},{cpu:.6},{:.6},{:.6},{:.6},0,{}",
            describe(c, &db, threads),
            db.l,
            cost.rounds,
            cost.keys,
            cost.rows_scanned,
            cost.up_bytes,
            cost.down_bytes,
            cost.party_s[0] * 1e3,
            cost.party_s[1] * 1e3,
            cost.pair_wall_s * 1e3,
            rows.len()
        )
        .unwrap();
        out.flush().unwrap();
        eprintln!(
            "{} docs trial={} {label} {} rows {} passes {elapsed:.2}ms checked",
            c.docs,
            c.trial,
            c.rows.len(),
            cost.rounds
        );
    }
    drop(code);
    if a.b("frodo") {
        // Keep this expensive baseline to one matched case per output size.
        let raw: Vec<_> = (0..db.rows).map(|i| db.row(i)[..width].to_vec()).collect();
        let (mut pir, _) = FrodoPir::new(&raw, width);
        drop(raw);
        for c in cases.iter().filter(|c| c.trial == 0) {
            let cpu = process_seconds();
            let now = Instant::now();
            let (cost, rows) = pir.query_batch_w(&c.rows, 32);
            let elapsed = now.elapsed().as_secs_f64() * 1e3;
            let cpu = (process_seconds() - cpu) * 1e3;
            check(c, &db, &rows, width);
            let passes = c.rows.len().div_ceil(32);
            writeln!(out,"{},frodo,0,1,{width},{passes},{},{},{},{},{elapsed:.6},{cpu:.6},{:.6},0,{:.6},{:.6},{}",
                describe(c,&db,threads),c.rows.len(),db.rows*passes,cost.upload_bytes,cost.download_bytes,
                cost.server_ms,cost.server_ms,cost.client_prep_ms,rows.len()).unwrap();
            out.flush().unwrap();
            eprintln!(
                "{} docs Frodo checked {elapsed:.2}ms including preparation",
                c.docs
            );
        }
    }
}

/// Shared by all placement variants. Sample only at complete edit boundaries
/// where both the reference postings and the log include the same updates.
pub(super) struct ReplayReads<'a> {
    pool: &'a rayon::ThreadPool,
    store: Option<crate::mkse::DocStore>,
    output: std::io::BufWriter<std::fs::File>,
    sizes: Vec<usize>,
    buckets: usize,
    trials: usize,
    trial: usize,
    last: usize,
    coins: StdRng,
}

impl<'a> ReplayReads<'a> {
    pub(super) fn new(path: &str, args: &Args, pool: &'a rayon::ThreadPool) -> Self {
        let sizes = args.list("doc-sizes", "1,10,100,1000");
        let trials = args.u("doc-trials", 5);
        let buckets = args.u("doc-buckets", 4096);
        assert!(trials > 0 && buckets >= 3 && !sizes.is_empty() && !sizes.contains(&0));
        assert_eq!(sizes.len(), sizes.iter().collect::<HashSet<_>>().len());
        let mut output =
            std::io::BufWriter::new(std::fs::File::create_new(path).expect("fresh DocMap CSV"));
        writeln!(output, "batch,appends,trial,docs,matches,rows,db_rows,mode,threads,buckets,passes,keys,rows_scanned,up_bytes,down_bytes,wall_ms,server_wall_ms,checked").unwrap();
        Self {
            pool,
            store: None,
            output,
            sizes,
            buckets,
            trials,
            trial: 0,
            last: 0,
            coins: StdRng::seed_from_u64(args.u("seed", 1) as u64 ^ 0xe4c),
        }
    }

    pub(super) fn observe(&mut self, log: &MkseLog, event: &Event<'_>, batch: usize) {
        if self.trial == self.trials {
            return;
        }
        let pool = self.pool;
        match event {
            Event::Action { act, .. } => {
                if let Some(store) = &mut self.store {
                    if act.doc_compactions > 0 {
                        pool.install(|| store.observe(log, act, &mut self.coins));
                    } else {
                        store.observe(log, act, &mut self.coins);
                    }
                }
            }
            Event::Search { refmm } if batch > self.last => {
                pool.install(|| self.sample(log, refmm, batch));
                self.last = batch;
                self.trial += 1;
                if self.trial == self.trials {
                    // Release all replicas before constructing the encrypted ValMap.
                    self.store = None;
                }
            }
            _ => {}
        }
    }

    fn sample(&mut self, log: &MkseLog, postings: &HashMap<String, Vec<u32>>, batch: usize) {
        let threads = rayon::current_num_threads();
        let width = log.cfg.doc_row_cipher_bytes();
        assert_eq!(width, 1059);
        let store = self.store.get_or_insert_with(|| {
            crate::mkse::DocStore::new(log, width, self.buckets, 3, true, &mut self.coins)
        });
        let prg = dpf::Prg::new();
        for &docs in &self.sizes {
            // Select the closest sufficient frequency and use a seeded rank
            // to break ties independently of HashMap iteration order.
            let matches = postings
                .values()
                .map(Vec::len)
                .filter(|&n| n >= docs)
                .min()
                .unwrap_or_else(|| panic!("no keyword matches {docs} documents"));
            let mut words: Vec<_> = postings
                .iter()
                .filter(|(_, ids)| ids.len() == matches)
                .collect();
            words.sort_unstable_by_key(|(word, _)| *word);
            let mut select = StdRng::seed_from_u64(8361 ^ docs as u64);
            words.shuffle(&mut select);
            let (word, ids) = words[self.trial % words.len()];
            let answer = log.search(word);
            let mut expected = ids.clone();
            let mut actual = answer.ids.clone();
            expected.sort_unstable();
            actual.sort_unstable();
            assert_eq!(expected, actual, "incorrect keyword results");
            let chosen: HashSet<_> = expected
                .choose_multiple(&mut select, docs)
                .copied()
                .collect();
            let mut indices = Vec::new();
            let mut offset = 0;
            for (&id, &n) in answer.ids.iter().zip(&answer.doc_queries_per_doc) {
                if chosen.contains(&id) {
                    assert_eq!(n, log.docs[&id].nch as usize);
                    for (j, &row) in answer.doc_queries[offset..offset + n].iter().enumerate() {
                        let pos = store.index(row);
                        let v = &store.db.row(pos)[uokvs::NONCE..];
                        assert_eq!(&v[..4], &id.to_le_bytes());
                        assert_eq!(&v[4..6], &(j as u16).to_le_bytes());
                        indices.push(pos);
                    }
                }
                offset += n;
            }
            assert_eq!(offset, answer.doc_queries.len());
            assert_eq!(indices.len(), indices.iter().collect::<HashSet<_>>().len());
            assert!(indices.len() >= docs);
            let start = Instant::now();
            let (rows, cost) = store.bc.read(&prg, &indices, &mut self.coins);
            let wall = start.elapsed().as_secs_f64() * 1000.;
            assert_eq!(rows.len(), indices.len());
            for (row, &pos) in rows.iter().zip(&indices) {
                assert_eq!(row, store.db.row(pos));
            }
            assert_eq!(cost.rows_scanned, 3 * store.db.rows * cost.rounds);
            writeln!(self.output,"{batch},{},{},{docs},{matches},{},{},concurrent,{threads},{},{},{},{},{},{},{wall:.6},{:.6},{}",
                log.total_appends, self.trial, indices.len(), store.db.rows, self.buckets, cost.rounds, cost.keys,
                cost.rows_scanned, cost.up_bytes, cost.down_bytes, cost.pair_wall_s*1000., rows.len()).unwrap();
            self.output.flush().unwrap();
            eprintln!(
                "DocMap batch={batch} docs={docs} rows={} elapsed={wall:.2}ms checked",
                rows.len()
            );
        }
    }

    pub(super) fn finish(self) {
        assert_eq!(
            self.trial, self.trials,
            "not enough distinct edit checkpoints for DocMap samples"
        );
    }
}
