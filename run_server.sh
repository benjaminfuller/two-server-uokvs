#!/usr/bin/env bash
# Full-size runs of the simulations and microbenchmarks for the two-server paper.
# Usage:  ./run_server.sh            (default sizes; needs about 10 GB of RAM)
#         BIG=1 ./run_server.sh      (benchmarks at 16 GB, needs about 40 GB of RAM)
#         ONLY=sim ./run_server.sh   (simulations only; ONLY=bench benchmarks only; ONLY=ring the landing-ring grid only;
#                                     ONLY=mkse the 2PC walk checks and the MKSE benchmark on Enron)
# The MKSE stage needs updatable-okvs (branch two-server-lib) checked out next to
# this repository (../updatable-okvs) and the Enron data at ./data (DATA=...).
# Results go to results/<host>-<date>/, one text file per experiment.
set -euo pipefail
cd "$(dirname "$0")"

export RUSTFLAGS="${RUSTFLAGS:--C target-cpu=native}"
# frodo-pir (a dependency of updatable-okvs) uses portable_simd
export RUSTC_BOOTSTRAP=1
cargo build --release
SIM="${CARGO_TARGET_DIR:-target}/release/sim"
BENCH="${CARGO_TARGET_DIR:-target}/release/bench"
MKSE2="${CARGO_TARGET_DIR:-target}/release/mkse2"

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
      # productive padding only at ring merges (one ring slot per operation)
      for B in 16 32 64; do
        for W in 1 2; do
          name="ringmw_s${s}_epoch${epoch}_B${B}_W${W}"
          ( $SIM stash mu=$MU ops=$OPS s=$s epoch=$epoch ring=$B ring_r=1 productive=0 merge_walks=$W > "$OUT/$name.txt" ) &
          jobs+=($!)
          if (( ${#jobs[@]} >= $(nproc 2>/dev/null || echo 4) )); then wait "${jobs[0]}"; jobs=("${jobs[@]:1}"); fi
        done
      done
    done
  done
  wait
  echo "== ring grid"; for f in "$OUT"/ring_*.txt "$OUT"/ringmw_*.txt; do echo "-- $(basename "$f" .txt)"; tail -n +2 "$f"; done | tee "$OUT/ring_summary.txt"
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
if [[ -z "${ONLY:-}" || "${ONLY:-}" == "mkse" ]]; then
  # The 2PC walk against the plaintext reference (records decrypted after every shuffle).
  run walk_check_s8   $MKSE2 walk-check ops=5000 seed=1
  run walk_check_s4   $MKSE2 walk-check ops=5000 seed=2 s=4 load=0.4
  run walk_check_perop $MKSE2 walk-check ops=5000 seed=3 productive=1 r=2 merge_walks=0
  run walk_check_mw2   $MKSE2 walk-check ops=5000 seed=4 merge_walks=2
  # Cost per ValMap operation at 2^18 and 2^20 buckets: productive walks at ring
  # merges (the default) against productive padding inside every operation.
  for mu in 262144 1048576; do
    run "walk_bench_mu${mu}_merge" $MKSE2 walk-bench mu=$mu ops=256
    run "walk_bench_mu${mu}_perop" $MKSE2 walk-bench mu=$mu ops=256 productive=1 r=2 merge_walks=0
  done
  # The MKSE workload on Enron: 80% setup, then a replay prefix with sampled searches.
  DATA=${DATA:-data}
  if [[ -f "$DATA/keyword_file_map.json" ]]; then
    for mode in merge perop; do
      if [[ $mode == merge ]]; then pp="--productive 0 --merge-walks 1 --ring-r 1"; else pp="--productive 1 --merge-walks 0 --ring-r 2"; fi
      run "mkse_enron_$mode" $MKSE2 mkse --data "$DATA" --build-frac 0.8 --order fileid \
        --max-appends "${MKSE_APPENDS:-200000}" --search-every 20000 --search-sample 4 --twopc-ops "${TWOPC_OPS:-512}" \
        $pp --label enron_$mode --out-prefix "$OUT/mkse/enron_$mode" --summary "$OUT/mkse_summary.csv"
    done
  else
    echo "no $DATA/keyword_file_map.json: skipping the Enron MKSE runs (set DATA)"
  fi
  # Timestamped traces (build them with updatable-okvs/data/enron_trace.py and
  # wiki_trace.py): setup with the first 80% of events, then replay in order.
  TRACES=${TRACES:-traces}
  for tr in enron wiki; do
    if [[ -f "$TRACES/$tr.tsv" ]]; then
      run "mkse_trace_$tr" $MKSE2 mkse --trace "$TRACES/$tr.tsv" --build-frac 0.8 \
        --max-appends "${MKSE_APPENDS:-200000}" --search-every 20000 --search-sample 4 --twopc-ops "${TWOPC_OPS:-512}" \
        --label trace_$tr --out-prefix "$OUT/mkse/trace_$tr" --summary "$OUT/mkse_summary.csv"
    else
      echo "no $TRACES/$tr.tsv: skipping the $tr trace run (set TRACES)"
    fi
  done
fi
echo "results in $OUT"
