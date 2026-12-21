use std::process::Command;

// One batch after 57 setup insertions crosses exactly one ring merge.
// Small records keep the test cheap without changing the 2PC depth.
fn compare(variant: &str) -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_mkse2"))
        .args([
            "compare",
            "mu=128",
            "load=0.45",
            "batches=1",
            "L=1",
            "seed=1",
        ])
        .arg(format!("variant={variant}"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|s| !s.starts_with('#'))
        .map(String::from)
        .collect()
}

#[test]
fn original_walk_and_owner_bfs_stay_separate() {
    let rows = compare("all");
    assert_eq!(rows.len(), 3);
    for (name, row) in ["naive", "one-server", "waves"].into_iter().zip(&rows) {
        assert_eq!(compare(name), std::slice::from_ref(row));
    }
    assert!(rows[0].contains("backend=original-2pc s=8 alpha=10 sigma=64 ring=32 merges=1"));
    assert!(rows[0].contains("walk_rounds/op=227.00 shuffle_rounds/op=4.00"));
    assert!(rows[0].contains("serial_rounds/batch=7882.00")); // 31 * 231 + 721
    assert!(rows[1].contains("backend=owner-bfs s=4 alpha=20 sigma=16"));
    assert!(rows[1].contains("probes/op=21.00 interserver_rounds/op=0"));
    assert!(rows[2].contains("backend=clear-model s=8 waves=4 Q=56"));
    assert!(rows[2].contains("probes/batch=348 rounds=unmeasured"));
}
