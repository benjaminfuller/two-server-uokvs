use std::{fs, process::Command};

#[test]
fn compact_history_reads_have_matching_trials_and_no_replay() {
    let path = std::env::temp_dir().join(format!(
        "doc-read-{}-{}.csv",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let result = Command::new(env!("CARGO_BIN_EXE_mkse2"))
        .args([
            "doc-reads",
            "--trace",
            "../samples/enwiki-64.tsv",
            "--expected-events",
            "4901",
            "--expected-docs",
            "62",
            "--doc-spare",
            "0.2",
            "--val-every",
            "10000000",
            "--sizes",
            "1,10",
            "--queries",
            "2",
            "--threads",
            "4",
            "--buckets",
            "64",
            "--out",
        ])
        .arg(&path)
        .output()
        .unwrap();
    let log = String::from_utf8(result.stderr).unwrap();
    assert!(result.status.success(), "{log}");
    assert!(!log.contains("history replayed"));
    let csv = fs::read_to_string(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let rows: Vec<_> = csv
        .lines()
        .skip(1)
        .map(|s| s.split(',').collect::<Vec<_>>())
        .collect();
    assert_eq!(rows.len(), 4);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row[0], if i < 2 { "1" } else { "10" });
        assert_eq!(row[1], (i % 2).to_string());
        assert_eq!(row[8], "concurrent");
        assert_eq!(row[5], row[23]);
        assert_eq!(row[6], "423");
        assert_eq!(row[7], "4");
        assert_eq!(row[11], "1064");
        if row[0] == "10" {
            assert!(row[12].parse::<usize>().unwrap() > 1);
        }
    }
}
