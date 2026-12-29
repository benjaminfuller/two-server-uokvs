use std::{collections::HashMap, process::Command};

#[test]
fn static_reads_match_across_modes_without_replay() {
    let result = Command::new(env!("CARGO_BIN_EXE_mkse2"))
        .args([
            "read-only",
            "--trace",
            "../samples/enwiki-64.tsv",
            "--expected-events",
            "4901",
            "--doc-spare",
            "0.2",
            "--val-every",
            "10000000",
            "--mu",
            "8192",
            "--expected-live",
            "2744",
            "--kem",
            "scalar",
            "--bytes",
            "125",
            "--threads",
            "2",
            "--queries",
            "2",
            "--warmup",
            "1",
        ])
        .output()
        .unwrap();
    let log = String::from_utf8(result.stderr).unwrap();
    assert!(result.status.success(), "{log}");
    assert!(!log.contains("history replayed"));
    let csv = String::from_utf8(result.stdout).unwrap();
    let mut lines = csv.lines();
    let header: Vec<_> = lines.next().unwrap().split(',').collect();
    let mut seen = HashMap::new();
    let mut draws = HashMap::new();
    let mut wire = HashMap::new();
    for line in lines {
        let row: HashMap<_, _> = header.iter().copied().zip(line.split(',')).collect();
        let (v, mode, q) = (row["variant"], row["mode"], row["query"]);
        assert!(matches!(q, "0" | "1"));
        assert_eq!(row["checked"], "1");
        assert_eq!(row["rounds"], "1");
        assert_eq!(row["live"], "2744");
        assert_eq!(
            *draws.entry(q).or_insert(row["base_index"]),
            row["base_index"]
        );
        let sizes = (row["up_bytes"], row["down_bytes"]);
        assert_eq!(*wire.entry(v).or_insert(sizes), sizes);
        assert!(seen.insert((v, mode, q), ()).is_none());
        for (&name, value) in &row {
            if name.ends_with("_ms") {
                let t = value.parse::<f64>().unwrap();
                assert!(t.is_finite() && t >= 0.0);
            }
        }
    }
    assert_eq!(seen.len(), 14);
    for q in ["0", "1"] {
        assert!(seen.contains_key(&("one-server", "frodo", q)));
        for v in ["waves", "naive"] {
            for mode in ["serial", "isolated", "concurrent"] {
                assert!(seen.contains_key(&(v, mode, q)));
            }
        }
    }
}
