//! Microbenchmarks behind the cost estimates in the two-server design sketch.
//!
//!   ddh        re-encryption cost per bucket of L group elements (Ristretto):
//!              fixed-base refresh (R2 DEM, replicated records; also client
//!              decryption) and hash-to-curve plus variable-base refresh
//!              (shares with item-key shares, S-A)
//!   dpf-write  server cost of one DPF write: full-domain expansion with
//!              l-byte outputs over n entries (linear-OKVS alternative)
//!   dpf-read   server cost of one two-server DPF read: control-bit expansion
//!              plus XOR scan over n rows of l bytes
//!   check      correctness checks of the DPF
//!
//! Arguments are key=value. All timings are single-threaded.

use bench::dpf;

use curve25519_dalek::ristretto::{RistrettoBasepointTable, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use rand::{rngs::StdRng, Rng, RngCore, SeedableRng};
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

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let cmd = argv.get(1).map(|s| s.as_str()).unwrap_or("");
    let a = args(argv.get(2..).unwrap_or(&[]));
    match cmd {
        "ddh" => ddh(&a),
        "dpf-write" => dpf_write(&a),
        "dpf-read" => dpf_read(&a),
        "check" => check(),
        _ => {
            eprintln!(
                "usage: bench <ddh|dpf-write|dpf-read|check> [key=value ...]\n\
                 ddh:       L=256 reps=20\n\
                 dpf-write: logn=20 l=256 reps=3 db_gb=16\n\
                 dpf-read:  logn=20 l=256 reps=3 db_gb=16"
            );
            std::process::exit(2)
        }
    }
}

fn ddh(a: &HashMap<String, String>) {
    let l = get(a, "L", 256);
    let reps = get(a, "reps", 20);
    let mut rng = StdRng::seed_from_u64(1);
    println!("# ddh L={l} reps={reps} (Ristretto255, single thread)");
    let bases: Vec<RistrettoPoint> = (0..l).map(|_| RistrettoPoint::random(&mut rng)).collect();
    let t0 = Instant::now();
    let tables: Vec<RistrettoBasepointTable> = bases.iter().map(RistrettoBasepointTable::create).collect();
    println!("one-time precomputation of {l} fixed-base tables: {:.1} ms", t0.elapsed().as_secs_f64() * 1e3);
    let mut bucket: Vec<RistrettoPoint> = (0..l).map(|_| RistrettoPoint::random(&mut rng)).collect();

    // Fixed-base refresh: multiply element i by g_i^r (R2 DEM; client decryption
    // computes the same g_i^sigma).
    let t = Instant::now();
    for _ in 0..reps {
        let r = Scalar::random(&mut rng);
        for (m, tb) in bucket.iter_mut().zip(&tables) {
            *m += tb * &r;
        }
    }
    let fixed = t.elapsed().as_secs_f64() * 1e3 / reps as f64;
    println!("fixed-base refresh per bucket: {fixed:.2} ms");

    // S-A refresh: element i times (H(n',i) / H(n,i))^{k_i}: two hash-to-curve
    // evaluations and one variable-base multiplication per element.
    let k = Scalar::random(&mut rng);
    let t = Instant::now();
    for _ in 0..reps {
        for m in bucket.iter_mut() {
            let mut u = [0u8; 64];
            rng.fill_bytes(&mut u);
            let h_new = RistrettoPoint::from_uniform_bytes(&u);
            rng.fill_bytes(&mut u);
            let h_old = RistrettoPoint::from_uniform_bytes(&u);
            *m += (h_new - h_old) * k;
        }
    }
    let var = t.elapsed().as_secs_f64() * 1e3 / reps as f64;
    println!("hash-to-curve + variable-base refresh per bucket (S-A): {var:.2} ms");
    println!("paper estimate: about 13 ms per bucket (256 exponentiations)");
}

fn dpf_write(a: &HashMap<String, String>) {
    let logn = get(a, "logn", 20) as u32;
    let l = get(a, "l", 256);
    assert!(l % 16 == 0, "l must be a multiple of 16");
    let reps = get(a, "reps", 3);
    let db_gb = get(a, "db_gb", 16) as f64;
    let n = 1usize << logn;
    let prg = dpf::Prg::new();
    let mut rng = StdRng::seed_from_u64(2);
    let mut acc = vec![0u8; n * l];
    let beta: Vec<u8> = (0..l).map(|_| rng.r#gen()).collect();
    println!("# dpf-write n=2^{logn} l={l} bytes (share size {:.2} GB), single thread", (n * l) as f64 / 1e9);
    let mut tot = 0.0;
    for _ in 0..reps {
        let alpha = rng.gen_range(0..n as u64);
        let (k0, _) = dpf::keygen(&prg, alpha, &beta, logn, &mut rng);
        let t = Instant::now();
        dpf::eval_write(&prg, &k0, &mut acc);
        tot += t.elapsed().as_secs_f64();
    }
    let per = tot / reps as f64;
    let gbps = (n * l) as f64 / 1e9 / per;
    println!("one write: {:.3} s  ({:.3} GB of share per second per core)", per, gbps);
    println!(
        "extrapolated to a {db_gb} GB share: {:.1} core-seconds per write (paper estimate: about 16)",
        db_gb / gbps
    );
    std::hint::black_box(&acc);
}

fn dpf_read(a: &HashMap<String, String>) {
    let logn = get(a, "logn", 20) as u32;
    let l = get(a, "l", 256);
    let reps = get(a, "reps", 3);
    let db_gb = get(a, "db_gb", 16) as f64;
    let n = 1usize << logn;
    let prg = dpf::Prg::new();
    let mut rng = StdRng::seed_from_u64(3);
    let mut db = vec![0u8; n * l];
    rng.fill_bytes(&mut db);
    println!("# dpf-read n=2^{logn} l={l} bytes (database {:.2} GB), single thread", (n * l) as f64 / 1e9);
    let (mut te, mut tt) = (0.0, 0.0);
    for _ in 0..reps {
        let alpha = rng.gen_range(0..n as u64);
        let (k0, k1) = dpf::keygen(&prg, alpha, &[], logn, &mut rng);
        let t = Instant::now();
        let _ = dpf::eval_leaves(&prg, &k0);
        te += t.elapsed().as_secs_f64();
        let t = Instant::now();
        let a0 = dpf::eval_read(&prg, &k0, &db, l);
        tt += t.elapsed().as_secs_f64();
        let a1 = dpf::eval_read(&prg, &k1, &db, l);
        let rec: Vec<u8> = a0.iter().zip(&a1).map(|(x, y)| x ^ y).collect();
        assert_eq!(&rec[..], &db[alpha as usize * l..(alpha as usize + 1) * l], "DPF read is wrong");
    }
    let expand = te / reps as f64;
    let total = tt / reps as f64;
    let scan = (total - expand).max(1e-9);
    let gbps = (n * l) as f64 / 1e9 / scan;
    println!("expansion of 2^{logn} control bits: {:.3} s; XOR scan: {:.3} s ({:.2} GB/s); answers verified", expand, scan, gbps);
    let rows_16 = db_gb * 1e9 / l as f64;
    println!(
        "extrapolated to {db_gb} GB of {l}-byte rows: expansion {:.2} s + scan {:.2} s per query per core (paper estimate: about 1 s per scan)",
        expand * rows_16 / n as f64,
        db_gb / gbps
    );
}

fn check() {
    let prg = dpf::Prg::new();
    let mut rng = StdRng::seed_from_u64(4);
    for logn in [1u32, 5, 10] {
        let n = 1usize << logn;
        for _ in 0..20 {
            let alpha = rng.gen_range(0..n as u64);
            let l = 32;
            let beta: Vec<u8> = (0..l).map(|_| rng.r#gen()).collect();
            let (k0, k1) = dpf::keygen(&prg, alpha, &beta, logn, &mut rng);
            let mut a0 = vec![0u8; n * l];
            let mut a1 = vec![0u8; n * l];
            dpf::eval_write(&prg, &k0, &mut a0);
            dpf::eval_write(&prg, &k1, &mut a1);
            for x in 0..n {
                let r: Vec<u8> = (0..l).map(|i| a0[x * l + i] ^ a1[x * l + i]).collect();
                if x as u64 == alpha {
                    assert_eq!(r, beta, "wrong value at alpha");
                } else {
                    assert!(r.iter().all(|&b| b == 0), "nonzero off alpha");
                }
            }
            let (_, t0) = dpf::eval_leaves(&prg, &k0);
            let (_, t1) = dpf::eval_leaves(&prg, &k1);
            for x in 0..n {
                assert_eq!((t0[x] ^ t1[x]) as u64, (x as u64 == alpha) as u64, "control bits wrong");
            }
        }
    }
    println!("DPF checks passed (domains 2^1, 2^5, 2^10; 20 random points each)");
}
