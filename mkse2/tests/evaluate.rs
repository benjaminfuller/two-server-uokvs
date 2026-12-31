use std::{fs, process::Command};

fn rows(args: &[&str]) -> (Vec<Vec<String>>, String) {
    let result = Command::new(env!("CARGO_BIN_EXE_mkse2"))
        .arg("evaluate")
        .args(["--kem", "scalar", "--bytes", "125", "--checks", "0"])
        .args(args)
        .output()
        .unwrap();
    let log = String::from_utf8(result.stderr).unwrap();
    let csv = String::from_utf8(result.stdout).unwrap();
    assert!(result.status.success(), "{csv}\n{log}");
    let mut lines = csv.lines();
    let width = lines.next().unwrap().split(',').count();
    let rows = lines
        .map(|line| {
            let fields: Vec<_> = line.split(',').map(String::from).collect();
            assert_eq!(fields.len(), width);
            assert_eq!(fields[1], "ok");
            fields
        })
        .collect();
    (rows, log)
}

#[test]
fn trace_materializes_only_the_live_prefix_and_queries_the_updated_tables() {
    let path = std::env::temp_dir().join(format!("mkse2-eval-{}.tsv", std::process::id()));
    fs::write(
        &path,
        concat!(
            "# events include a delete, a re-insertion and an unchanged edit\n",
            "1\tins\t1\t0\t100\tapple,orange\t\n",
            "2\tins\t2\t0\t100\told\t\n",
            "3\tedit\t1\t0\t200\tpear\torange\n",
            "4\tdel\t2\t0\t0\t\t\n",
            "5\tins\t2\t0\t100\tapple\t\n",
            "6\tins\t3\t0\t100\ttemporary\t\n",
            "7\tdel\t3\t0\t0\t\t\n",
            "8\tedit\t1\t0\t300\t\t\n",
            "# Only the next two writes belong to the measured run\n\n",
            "9\tins\t4\t0\t100\tpear\t\n",
            "10\tedit\t2\t0\t200\tplum\t\n",
        ),
    )
    .unwrap();
    let docs = path.with_extension("docmap.csv");
    let (r, log) = rows(&[
        "--doc-out",
        docs.to_str().unwrap(),
        "--doc-trials",
        "1",
        "--doc-sizes",
        "1,2",
        "--doc-buckets",
        "8",
        "--record-threads",
        "2",
        "--trace",
        path.to_str().unwrap(),
        "--b",
        "4", // two document version records and two keyword postings
        "--batches",
        "0",
        "--t",
        "1",
    ]);
    assert!(
        log.contains("base_events=8 replay_events=2 base_articles=2"),
        "{log}"
    );
    assert!(log.contains("history replayed 2/2 events, halted=false"));
    let results = fs::read_to_string(&docs).unwrap();
    let samples: Vec<_> = results.lines().skip(1).map(|l| l.split(',').collect::<Vec<_>>()).collect();
    assert_eq!(samples.len(), 2);
    for (i, sample) in samples.iter().enumerate() {
        assert_eq!(sample[0], "1");
        assert_eq!(sample[3], (i + 1).to_string());
        assert_eq!(&sample[7..10], &["concurrent", "2", "8"]);
        assert_eq!(sample[5], sample[17]);
    }
    fs::remove_file(docs).unwrap();
    assert_eq!(r.len(), 3);
    for row in &r {
        assert_eq!(row[5..11], ["2", "3", "1", "31", "2", "1"]);
        assert_eq!(row[38..40], ["3", "1"]);
        assert_eq!(row[47], "2");
        assert_eq!(row[48], if row[0] == "one-server" { "frodo" } else { "concurrent" });
    }
    assert_eq!(r[0][21], "1"); // the original ring merged
    assert_eq!(r[1][22], "0");
    assert_eq!(r[2][20], "348");
    assert_eq!(r[2][22], "14");
    assert_eq!(r[2][45], "14");
    assert!(r[2][46].parse::<u64>().unwrap() > 0);
    assert_eq!(r[2][26], "870");
    assert!(r[2][31].parse::<usize>().unwrap() > 0);
    fs::remove_file(path).unwrap();
}

#[test]
fn default_eight_mark_controller_uses_one_field_layer_per_wave() {
    let (r, _) = rows(&["--variant", "waves", "--mu", "128", "--batches", "1"]);
    let wave = &r[0];
    assert_eq!(wave[12], "8");
    assert_eq!(wave[22], "14");
    assert_eq!(wave[24], "6080000");
    assert_eq!(wave[26], "870");
    assert_eq!(wave[29..32], ["177283", "363920", "39099158"]);
    assert_eq!(wave[45..47], ["14", "4382712"]);
    let expected = std::thread::available_parallelism().map_or(1, usize::from).min(96);
    assert_eq!(wave[47], expected.to_string());
    assert_eq!(wave[48], "concurrent");
    assert!(wave[49].parse::<f64>().unwrap() >= 0.0);
}

#[test]
fn frodo_sees_two_successive_hint_updates() {
    let (r, _) = rows(&["--variant", "one-server", "--batches", "2", "--mu", "128"]);
    assert_eq!(r[0][38..40], ["114", "2"]);
    assert!(r[0][37].parse::<usize>().unwrap() > 0);
}

#[test]
fn docmap_repack_changes_the_valmap_epoch() {
    let path = std::env::temp_dir().join(format!("mkse2-repack-{}.tsv", std::process::id()));
    let mut text = String::from("1\tins\t1\t0\t100\ta\t\n");
    for t in 2..=8 {
        text.push_str(&format!("{t}\tedit\t1\t0\t100\t\t\n"));
    }
    // The second large revision exhausts the virgin row budget. The
    // committed base after repacking includes the first revision's new word.
    text.push_str("9\tedit\t1\t0\t102400\tb\t\n10\tedit\t1\t0\t102400\tc\t\n");
    fs::write(&path, text).unwrap();
    let (r, log) = rows(&[
        "--variant",
        "one-server",
        "--trace",
        path.to_str().unwrap(),
        "--b",
        "4",
    ]);
    assert_eq!(r.len(), 2, "{log}");
    // A large document emits several version records. The first batches
    // only contain padding until its new posting is folded into the rebuild.
    assert_eq!(&r[0][5..7], ["1", "1"]);
    assert_eq!(r[0][9], "0");
    assert_eq!(&r[1][5..7], ["2", "3"]);
    assert_eq!(r[1][9], "1");
    assert_eq!(r[1][44], "1");
    // More unused document rows allow successive updates in a single epoch.
    let (r, log) = rows(&[
        "--variant",
        "one-server",
        "--trace",
        path.to_str().unwrap(),
        "--b",
        "4",
        "--doc-spare",
        "3",
    ]);
    assert_eq!(r.len(), 1, "{log}");
    assert_eq!(r[0][44], "0");
    assert_eq!(&r[0][5..8], ["1", "3", "7"]);
    assert_eq!(r[0][9], "2");
    fs::remove_file(path).unwrap();
}

#[test]
fn productive_merge_routes_each_source_at_most_once() {
    use mkse2::{
        apply::one_hot,
        walk::{MergeCoins, PItem, RefTable, SharedTable, WCfg},
    };
    use rand::{SeedableRng, rngs::StdRng};

    let cfg = WCfg {
        mu: 64,
        s: 8,
        t: 8,
        alpha: 10,
        sigma: 64,
        r: 1,
        ring_b: 32,
        productive: false,
        merge_walks: 1,
    };
    let mut coins = StdRng::seed_from_u64(83);
    for occupied in [0, 1, 4] {
        let mut plain = RefTable::new(cfg.clone());
        // Test both a displaced stash dummy and an unused ring source.
        plain.ring = (0..32).map(|_| PItem::dummy(8, 0)).collect();
        for i in 0..occupied {
            plain.ring[31 - i] = PItem::new(vec![i as u64; 8], i as u64 + 1, 0);
        }
        // A real stash entry must leave a distinct dummy behind when moved.
        plain.stash[0] = PItem::new(vec![7; 8], 100, 0);
        let mut shared = SharedTable::from_ref(&plain, 17);
        let c = MergeCoins::draw(&cfg, &mut coins);
        let expected = plain.merge(&c);
        let (out, dest, _) = shared.merge(&c);
        let mut sources: Vec<_> = dest.iter().map(|w| one_hot(w)).collect();
        assert_eq!(out.dset, expected.dset);
        assert_eq!(sources, expected.dest_src);
        assert!(sources.iter().all(|&j| j < 64 + 32 + out.dset.len()));
        sources.sort_unstable();
        sources.dedup();
        assert_eq!(sources.len(), dest.len());
        shared.check_against(&plain, None).unwrap();
    }
}

#[test]
fn capped_baselines_report_the_common_prefix() {
    let dir = std::env::temp_dir().join(format!("mkse2-matched-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("matched.csv");
    let (r, _) = rows(&[
        "--mu",
        "128",
        "--batches",
        "3",
        "--naive-batches",
        "1",
        "--one-batches",
        "2",
        "--matched-out",
        path.to_str().unwrap(),
    ]);
    assert_eq!(
        r.iter().map(|r| r[7].as_str()).collect::<Vec<_>>(),
        ["1", "2", "3"]
    );
    let text = fs::read_to_string(&path).unwrap();
    let (first, _) = rows(&["--mu", "128", "--batches", "1"]);
    assert_eq!(text.lines().count(), 4);
    for (line, expected) in text.lines().skip(1).zip(first) {
        let fields: Vec<_> = line.split(',').collect();
        for i in [
            0, 1, 4, 5, 6, 7, 8, 9, 10, 20, 21, 22, 24, 25, 26, 38, 39, 40, 41,
        ] {
            assert_eq!(fields[i], expected[i]);
        }
    }
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn preflight_and_epoch_pilot_use_the_same_rebuilds_as_full_replay() {
    let file = std::env::temp_dir().join(format!("mkse2-plan-{}.tsv", std::process::id()));
    let mut text = String::from("1\tins\t1\t0\t100\ta\t\n");
    for t in 2..=8 {
        text.push_str(&format!("{t}\tedit\t1\t0\t100\t\t\n"));
    }
    text.push_str("9\tedit\t1\t0\t102400\tb\t\n10\tedit\t1\t0\t102400\tc\t\n");
    fs::write(&file, text).unwrap();
    let args = ["--trace", file.to_str().unwrap(), "--b", "4"];
    let plan = Command::new(env!("CARGO_BIN_EXE_mkse2"))
        .args([
            "evaluate",
            "--plan-only",
            "--kem",
            "scalar",
            "--bytes",
            "125",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let csv = String::from_utf8(plan.stdout).unwrap();
    let planned: Vec<Vec<_>> = csv
        .lines()
        .skip(1)
        .map(|line| line.split(',').collect())
        .collect();
    let (full, _) = rows(&args);
    let mut pilot_args = args.to_vec();
    pilot_args.extend(["--pilot-per-epoch", "1"]);
    let (pilot, _) = rows(&pilot_args);
    assert_eq!((planned.len(), full.len(), pilot.len()), (2, 6, 6));
    for (i, (actual, first)) in full.iter().zip(&pilot).enumerate() {
        let planned = &planned[i / 3];
        assert_eq!(planned[7], "ok");
        for (k, col) in [44, 4, 5, 7, 9, 10, 7].iter().enumerate() {
            assert_eq!(planned[k], actual[*col]);
        }
        assert_eq!(first[7], "1");
        for col in [0, 3, 4, 5, 44] {
            assert_eq!(first[col], actual[col]);
        }
    }
    fs::remove_file(file).unwrap();
}

#[test]
fn optimized_only_captures_exact_prefix_and_finishes_the_epoch() {
    let path = std::env::temp_dir().join(format!("mkse2-optimized-{}.csv", std::process::id()));
    let args = [
        "--variant",
        "optimized",
        "--mu",
        "512",
        "--load",
        "0.1",
        "--optimized-capacity",
        "62",
        "--record-threads",
        "2",
    ];
    let mut replay = args.to_vec();
    replay.extend([
        "--batches",
        "3",
        "--matched-batches",
        "2",
        "--matched-out",
        path.to_str().unwrap(),
    ]);
    let (all, _) = rows(&replay);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0][0], "optimized");
    assert_eq!(all[0][7], "3");
    assert_eq!(all[0][22], "12");
    let prefix = fs::read_to_string(&path).unwrap();
    fs::remove_file(path).unwrap();
    let mut limited = args.to_vec();
    limited.extend(["--batches", "2"]);
    let (expected, _) = rows(&limited);
    assert_eq!(prefix.lines().count(), 2);
    let mut lines = prefix.lines();
    let header = lines.next().unwrap();
    let data = lines.next().unwrap();
    for ((name, got), want) in header.split(',').zip(data.split(',')).zip(&expected[0]) {
        if !name.ends_with("_s") {
            assert_eq!(got, want, "{name}");
        }
    }
}
