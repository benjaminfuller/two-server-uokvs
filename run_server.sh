#!/usr/bin/env bash
# Full-size runs of the simulations and microbenchmarks for the two-server paper.
# Usage:  ./run_server.sh            (default sizes; needs about 10 GB of RAM)
#         BIG=1 ./run_server.sh      (benchmarks at 16 GB, needs about 40 GB of RAM)
#         ONLY=sim ./run_server.sh   (simulations only; ONLY=bench benchmarks only; ONLY=ring the landing-ring grid only)
# Results go to results/<host>-<date>/, one text file per experiment.
set -euo pipefail
cd "$(dirname "$0")"

export RUSTFLAGS="${RUSTFLAGS:--C target-cpu=native}"
cargo build --release
SIM="${CARGO_TARGET_DIR:-target}/release/sim"
BENCH="${CARGO_TARGET_DIR:-target}/release/bench"

OUT="${OUT_ROOT:-results}/$(hostname -s)-$(date +%Y%m%d-%H%M)"
mkdir -p "$OUT"
{
  echo "host: $(hostname)"
  echo "date: $(date -Iseconds)"
  echo "commit: $(git rev-parse --short HEAD 2>/dev/null || echo none)"
  echo "cpu: $(lscpu 2>/dev/null | grep -m1 'Model name' | sed 's/.*: *//' || sysctl -n machdep.cpu.brand_string)"
  echo "cores: $(nproc 2>/dev/null || sysctl -n hw.ncpu)"
  echo "rustc: $(rustc --version)"
} > "$OUT/machine.txt"
cat "$OUT/machine.txt"

MU=${MU:-$((1 << 20))}
OPS=$((4 * MU))
run() { local name=$1; shift; echo "== $name: $*"; "$@" | tee "$OUT/$name.txt"; }

if [[ -z "${ONLY:-}" || "${ONLY:-}" == "sim" ]]; then
  # Table 3 of the paper (relay padding), at the paper's size and at 2^20.
  run relay_20000 $SIM relay mu=20000 s=4,8,16
  run relay_1M    $SIM relay mu=$MU s=4,8,16

  # Revealed-address uniformity and update linkage, three seeds.
  for seed in 1 2 3; do
    run "uniformity_seed$seed" $SIM uniformity mu=$MU ops=$OPS seed=$seed
  done

  # Kill-mark collisions, without and with sweep visits, and a delete-heavy mix.
  run marks_sweep0  $SIM marks mu=$MU ops=$OPS sweep=0
  run marks_sweep10 $SIM marks mu=$MU ops=$OPS sweep=10
  run marks_heavy   $SIM marks mu=$MU ops=$OPS mix=0.2,0.4,0.4,0.0

  # Stash and load: kill marks vs tombstones, productive padding on/off,
  # several s and epoch lengths. Run in parallel, one process per setting.
  jobs=()
  for s in 4 6 8; do
    for epoch in $MU $((MU / 2)); do
      for km in 1 0; do
        for pp in 1 0; do
          name="stash_s${s}_epoch${epoch}_km${km}_pp${pp}"
          ( $SIM stash mu=$MU ops=$OPS s=$s epoch=$epoch killmarks=$km productive=$pp > "$OUT/$name.txt" ) &
          jobs+=($!)
          if (( ${#jobs[@]} >= $(nproc 2>/dev/null || echo 4) )); then wait "${jobs[0]}"; jobs=("${jobs[@]:1}"); fi
        done
      done
    done
  done
  wait
  echo "== stash grid"; for f in "$OUT"/stash_*.txt; do echo "-- $(basename "$f" .txt)"; tail -n +2 "$f"; done | tee "$OUT/stash_summary.txt"
fi

if [[ -z "${ONLY:-}" || "${ONLY:-}" == "sim" || "${ONLY:-}" == "ring" ]]; then
  # Landing ring: rewrite the visible stash every B operations; compare with no ring.
  jobs=()
  for s in 6 8; do
    for epoch in $MU $((MU / 2)); do
      for B in 0 16 32 64; do
        name="ring_s${s}_epoch${epoch}_B${B}"
        ( $SIM stash mu=$MU ops=$OPS s=$s epoch=$epoch ring=$B ring_r=2 > "$OUT/$name.txt" ) &
        jobs+=($!)
        if (( ${#jobs[@]} >= $(nproc 2>/dev/null || echo 4) )); then wait "${jobs[0]}"; jobs=("${jobs[@]:1}"); fi
      done
    done
  done
  wait
  echo "== ring grid"; for f in "$OUT"/ring_*.txt; do echo "-- $(basename "$f" .txt)"; tail -n +2 "$f"; done | tee "$OUT/ring_summary.txt"
fi

if [[ -z "${ONLY:-}" || "${ONLY:-}" == "bench" ]]; then
  run bench_check $BENCH check
  run bench_ddh   $BENCH ddh L=256 reps=200
  if [[ "${BIG:-0}" == "1" ]]; then
    run bench_dpf_write $BENCH dpf-write logn=21 l=8192 reps=3 db_gb=16
    run bench_dpf_read  $BENCH dpf-read  logn=21 l=8192 reps=5 db_gb=16
  else
    run bench_dpf_write $BENCH dpf-write logn=19 l=8192 reps=3 db_gb=16
    run bench_dpf_read  $BENCH dpf-read  logn=20 l=8192 reps=5 db_gb=16
  fi
fi
echo "results in $OUT"
