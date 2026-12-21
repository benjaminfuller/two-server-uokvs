#!/usr/bin/env bash
# Full-size runs of the simulations and microbenchmarks for the two-server paper.
# Usage:  ./run_server.sh            (full suite, including English history)
#         BIG=1 ./run_server.sh      (larger DPF benchmarks within the full suite)
#         ONLY=sim ./run_server.sh   (simulations only; ONLY=bench benchmarks only; ONLY=ring the landing-ring grid only;
#                                     ONLY=mkse the 2PC walk checks and the MKSE benchmark on Enron)
#         ONLY=compare ./run_server.sh  (original walk, owner BFS and wave model)
#         ONLY=evaluate ./run_server.sh (three executed ValMap variants, synthetic)
#         ONLY=enwiki-64 ./run_server.sh (bundled 64-article sample, no dump download)
#         ONLY=enwiki-evaluate ./run_server.sh (execute all three on the last 20%)
#         ONLY=enwiki ./run_server.sh   (unlimited three-way English history comparison)
#         ONLY=enwiki-mkse ./run_server.sh (separate log and DocMap accounting)
#         ./run_enwiki.sh              (download English history and compare all three)
# Use traces/enwiki.tsv, ENWIKI_DUMP_DIR, or ENWIKI_DATE=YYYY-MM-01 for remote import.
# The MKSE stage needs updatable-okvs (branch two-server-lib) checked out next to
# this repository (../updatable-okvs) and the Enron data at ./data (DATA=...).
# Results go to results/<host>-<date>/, one text file per experiment.
set -euo pipefail
cd "$(dirname "$0")"

TRACES=${TRACES:-traces}
ENWIKI_TRACE=${ENWIKI_TRACE:-$TRACES/enwiki${ENWIKI_DATE:+-$ENWIKI_DATE}.tsv}
ONLY=${ONLY:-}
english=false
if [[ -z "$ONLY" || "$ONLY" == enwiki || "$ONLY" == enwiki-evaluate || "$ONLY" == enwiki-64 ]]; then english=true; fi

prepare_history() {
  local python=${PYTHON:-python3} data=../updatable-okvs/data
  local -a source_args
  if [[ "$ONLY" == enwiki-64 ]]; then
    # Never fall through to the full-history downloader for the small run.
    "$python" - "$ENWIKI_TRACE" <<'PY'
import hashlib, pathlib, sys
trace = pathlib.Path(sys.argv[1])
if hashlib.sha256(trace.read_bytes()).hexdigest() != "04fd41752ee8fa942e187d939586aa701b05eb78f5ce52ff04664d35a59cc8d1":
    sys.exit("Bundled enwiki-64 trace checksum mismatch")
print(f"Verified {trace} (64 articles, 4901 events)")
PY
    return
  fi
  if [[ ! -s "$ENWIKI_TRACE" ]]; then
    if [[ -n "${ENWIKI_DUMP_DIR:-}" ]]; then
      source_args=(--directory "$ENWIKI_DUMP_DIR")
    elif [[ -n "${ENWIKI_DATE:-}" ]]; then
      source_args=(--date "$ENWIKI_DATE")
    elif [[ "$ONLY" == mkse ]]; then
      return 0
    else
      echo "Missing $ENWIKI_TRACE. Use ./run_enwiki.sh to download, or supply ENWIKI_DUMP_DIR or ENWIKI_DATE." >&2
      return 2
    fi
    mkdir -p "$TRACES"
    if ! "$python" -c 'import nltk, tqdm' >/dev/null 2>&1; then
      local venv="$TRACES/.enwiki-venv"
      if [[ ! -x "$venv/bin/python" ]]; then "$python" -m venv "$venv"; fi
      python="$venv/bin/python"
      if ! "$python" -c 'import nltk, tqdm' >/dev/null 2>&1; then
        "$python" -m pip install -r "$data/requirements.txt"
      fi
    fi
    echo "Preparing $ENWIKI_TRACE from ${source_args[*]}"
    "$python" "$data/enwiki_trace.py" "$ENWIKI_TRACE" "${source_args[@]}" --jobs "${ENWIKI_JOBS:-2}"
  fi
  local header
  header=$(head -n 1 "$ENWIKI_TRACE")
  if [[ -n "${ENWIKI_DATE:-}" && "$header" != "# enwiki $ENWIKI_DATE "* ]]; then
    echo "Expected an enwiki $ENWIKI_DATE trace in $ENWIKI_TRACE" >&2
    return 2
  fi
  if grep -Eqi 'enwiki-subset|simplewiki|sample 0\.|changes-only True' <<<"$header"; then
    echo "Expected a complete English Wikipedia article trace in $ENWIKI_TRACE" >&2
    return 2
  fi
  echo "Input $ENWIKI_TRACE ($header)"
}

export RUSTFLAGS="${RUSTFLAGS:--C target-cpu=native}"
# frodo-pir (a dependency of updatable-okvs) uses portable_simd
export RUSTC_BOOTSTRAP=1
EVAL_KEM=${EVAL_KEM:-class-group}
if [[ "$english" == true || "$ONLY" == evaluate ]]; then
  case "$EVAL_KEM" in
    class-group|scalar) ;;
    *) echo "EVAL_KEM must be class-group or scalar" >&2; exit 2 ;;
  esac
fi
if [[ ( "$english" == true || "$ONLY" == evaluate ) && "$EVAL_KEM" == class-group ]]; then
  if [[ "$(uname -s)" == Darwin ]] && command -v brew >/dev/null 2>&1; then
    prefix=$(brew --prefix)
    ssl=$(brew --prefix openssl@3)
    export CMAKE_PREFIX_PATH="$ssl:$prefix${CMAKE_PREFIX_PATH:+:$CMAKE_PREFIX_PATH}"
    export LIBRARY_PATH="$prefix/lib:$ssl/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
  fi
  cargo build --release --locked --features mkse2/class-group
else
  cargo build --release --locked
fi
SIM="${CARGO_TARGET_DIR:-target}/release/sim"
BENCH="${CARGO_TARGET_DIR:-target}/release/bench"
MKSE2="${CARGO_TARGET_DIR:-target}/release/mkse2"

OUT="${OUT_ROOT:-results}/$(hostname -s)-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$OUT"
{
  echo "host: $(hostname)"
  echo "date: $(date -Iseconds)"
  echo "commit: $(git rev-parse --short HEAD 2>/dev/null || echo none)"
  echo "cpu: $(lscpu 2>/dev/null | grep -m1 'Model name' | sed 's/.*: *//' || sysctl -n machdep.cpu.brand_string 2>/dev/null || uname -m)"
  echo "cores: $(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || getconf _NPROCESSORS_ONLN)"
  echo "rustc: $(rustc --version)"
} > "$OUT/machine.txt"
cat "$OUT/machine.txt"

MU=${MU:-$((1 << 20))}
OPS=$((4 * MU))
run() { local name=$1; shift; echo "== $name: $*"; "$@" | tee "$OUT/$name.txt"; }

if [[ "$ONLY" == enwiki-64 ]]; then ENWIKI_TRACE=samples/enwiki-64.tsv; fi
if [[ "$english" == true || "$ONLY" == enwiki-mkse || "$ONLY" == mkse ]]; then
  prepare_history 2>&1 | tee "$OUT/prepare_enwiki.log"
fi

# Use the same table parameters for both workloads. The full history run
# always measures every scheduled batch on all three implementations.
run_evaluation() {
  local label=$1
  shift
  local -a eval_opts=(--kem "$EVAL_KEM" --pir "${EVAL_PIR:-frodo}"
    --seed "${EVAL_SEED:-1}" --bytes "${EVAL_BYTES:-8157}" --checks "${EVAL_CHECKS:-1}"
    --t "${EVAL_T:-8}" --load "${EVAL_LOAD:-0.45}" --one-s "${EVAL_ONE_S:-4}")
  if [[ -n "${EVAL_RECORD_THREADS:-}" ]]; then eval_opts+=(--record-threads "$EVAL_RECORD_THREADS"); fi
  if [[ -n "${EVAL_MU:-}" ]]; then eval_opts+=(--mu "$EVAL_MU"); fi
  run "$label" "$MKSE2" evaluate "${eval_opts[@]}" "$@" --out "$OUT/$label.csv" 2>&1 | tee "$OUT/$label.log"
}

if [[ -z "$ONLY" || "$ONLY" == evaluate ]]; then
  run_evaluation evaluate --variant "${EVAL_VARIANT:-all}" --batches "${EVAL_BATCHES:-1}" --wave-rounds "${EVAL_WAVE_ROUNDS:-14}"
fi
if [[ "$ONLY" == enwiki-64 ]]; then
  # Keep all updates in a single epoch for this small, frequently edited set.
  run_evaluation evaluate_enwiki_64 --trace "$ENWIKI_TRACE" --build-frac 0.8 --max-events 0 \
    --doc-spare 32 --b 100 --theta 1 --variant all --batches 0 --wave-rounds 14
elif [[ "$english" == true ]]; then
  selection=(--variant all --batches 0 --wave-rounds 14)
  if [[ "$ONLY" == enwiki-evaluate ]]; then
    selection=(--variant "${EVAL_VARIANT:-all}" --batches "${EVAL_BATCHES:-0}" --wave-rounds "${EVAL_WAVE_ROUNDS:-14}")
  fi
  run_evaluation evaluate_enwiki --trace "$ENWIKI_TRACE" --build-frac 0.8 --max-events 0 \
    --b "${EVAL_B:-3000}" --theta "${EVAL_THETA:-203}" "${selection[@]}"
fi

if [[ -z "${ONLY:-}" || "${ONLY:-}" == "compare" ]]; then
  # 32 batches of 31 replacements span exactly 31 ring merges.
  run placement_compare "$MKSE2" compare mu="${COMPARE_MU:-1024}" load="${COMPARE_LOAD:-0.45}" \
    batches="${COMPARE_BATCHES:-32}" L="${COMPARE_L:-256}" seed="${COMPARE_SEED:-1}"
fi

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
if [[ -z "${ONLY:-}" || "${ONLY:-}" == enwiki-mkse || ( "${ONLY:-}" == mkse && -s "$ENWIKI_TRACE" ) ]]; then
  # Keep the prefix benchmark above separate. Replay every English article
  # event, using the first 80% to materialize the base and measuring the last 20%.
  run mkse_trace_enwiki "$MKSE2" mkse --trace "$ENWIKI_TRACE" --stream-trace --build-frac 0.8 \
    --max-appends 0 --max-events 0 --waves --s 8 --b "${ENWIKI_BATCH_APPENDS:-10000}" \
    --search-every "${ENWIKI_SEARCH_EVERY:-50000000}" --search-sample "${ENWIKI_SEARCH_SAMPLE:-4}" \
    --reads "${ENWIKI_READS:-1}" --twopc-ops "${TWOPC_OPS:-512}" \
    --label trace_enwiki --out-prefix "$OUT/mkse/trace_enwiki" --summary "$OUT/mkse_summary.csv" 2>&1 | tee "$OUT/enwiki.log"
fi
echo "results in $OUT"
