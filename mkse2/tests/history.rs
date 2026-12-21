use std::{fs, process::Command};

#[test]
fn replay_streamed_history_with_four_wave_accounting() {
    let root = std::env::temp_dir().join(format!("mkse2-trace-test-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let trace = root.join("enwiki.tsv");
    fs::write(
        &trace,
        concat!(
            "# enwiki test\n",
            "1\tins\t2\t0\t700\tapple,orange\t\n",
            "2\tedit\t2\t3\t1700\t\t\n",
            "3\tedit\t2\t4\t800\tbanana\tapple\n",
            "4\tins\t5\t1\t12\tapple\t\n",
            "5\tdel\t2\t0\t0\t\t\n",
            "6\tins\t2\t1\t500\tbanana\t\n",
        ),
    )
    .unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_mkse2"))
        .current_dir(&root)
        .args([
            "mkse",
            "--trace",
            "enwiki.tsv",
            "--stream-trace",
            "--build-frac",
            "0",
            "--max-appends",
            "0",
            "--waves",
            "--b",
            "4",
            "--theta",
            "1",
            "--k",
            "31",
            "--twopc-ops",
            "1",
            "--search-sample",
            "1",
            "--out-prefix",
            "results/english",
        ])
        .output()
        .unwrap();
    let log = String::from_utf8(result.stdout).unwrap();
    assert!(
        result.status.success(),
        "{log}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("history replayed 6/6 events, halted=false")
    );
    assert!(log.contains("waves=4 Q=56"));
    assert!(log.contains("probes/batch=348"));
    assert!(log.contains("rounds=unmeasured status=ok"));
    let csv = fs::read_to_string(root.join("results/english_search.csv")).unwrap();
    let mut rows = csv.lines();
    let header = rows.next().unwrap();
    assert!(header.ends_with("waves_buffer_down_model,waves_val_total_down_model"));
    assert!(csv.lines().count() >= 3);
    for row in rows {
        let fields: Vec<_> = row.split(',').collect();
        assert_eq!(fields.len(), header.split(',').count());
        assert_eq!(fields[8], "786432");
        assert_eq!(fields[20], "458752");
        assert_eq!(
            fields[21].parse::<usize>().unwrap(),
            458752 + fields[7].parse::<usize>().unwrap()
        );
    }
    fs::remove_dir_all(root).unwrap();
}
