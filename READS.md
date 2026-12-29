# Read-only ValMap comparison

Use the same Rust and native build dependencies as the scale test, including CMake, GMP and OpenSSL development headers. Keep the paired `updatable-okvs` and `twoserver-impl` directories together. From `twoserver-impl` on an otherwise idle benchmark host run

```sh
./run_reads.py --dataset both
```

The default worker pool is 96 threads. The combined run builds once and runs the datasets in separate processes, first the 1% comparison and then four waves on the full trace. There are 5 excluded warmups and 100 measured queries per mode. A single-dataset run uses `--dataset sample` (the default without flags) or `--dataset full`. Use `--variant waves` to select only four waves on both. Overriding the full run with `--variant all` also builds the original walk and FrodoPIR. The full FrodoPIR construction holds multiple large matrices and temporary copies, and its peak memory has not been verified on the 768 GB host.

To queue the benchmark while the current update replay is running, use this command **instead** of the one above, in a persistent terminal session.

```sh
./run_reads.py --dataset both --after "$HOME/two-server-uokvs/results/enwiki-scale-20261221-192848/continuous"
```

The runner checks the cached inputs and waits for the scale runner's `summary.json` before compiling or allocating tables. It accepts a verified timed prefix or completed history with at least one batch. If the report is absent after 25 hours or invalid, the runner stops without starting reads. The existing experiment is never modified. For a preflight alone run `./run_reads.py --dataset both --check-only`. For an independent small test with class-group records run `./run_reads.py --smoke --threads 8`.

The cache root is `~/two-server-uokvs/data-store`, configurable with `TRACES`. Input files are

* `scale-2026-12-01/one-percent.tsv` (override with `--trace`). The sample SHA-256 must match the scale run.
* `enwiki-2026-12-01.tsv` (override with `--full-trace` or `ENWIKI_TRACE`). The full trace must match the scale run's 61,641,041,453-byte length and dated source manifest header. No digest of the complete TSV was recorded. During loading, Rust checks each dataset's event count, split and live chunk count before building the encrypted layouts.

No Wikipedia data is downloaded or regenerated. Cargo may fetch build dependencies. Each run creates a fresh `results/enwiki-reads-YYYYMMDD-HHMMSS/` directory, optionally under `OUT_ROOT`. For `both`, `sample/` and `full/` contain separate logs, raw queries, run metadata and summaries. The root `summary.csv` combines all ten rows and `machine.txt` records the shared build environment. The sample summary is saved before the full run starts. A full-only rerun needs no sample data.

## Workload

The scale run saved timings and counts without a table snapshot. Each run reconstructs its own static 80% base with 8,157-byte payloads. The loader scans the suffix for workload statistics, but there is no replay of updates. Setup and encryption are excluded from read times. The full encrypted table alone occupies about 89.5 GiB. The underlying history loader, plaintext base and placement data need additional RAM. Encryption progress is logged every 1,048,576 rows.

| Input | Base events | Live chunks | Buckets | DocMap reserve factor | ValMap period in appends |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1% | 6,714,076 | 74,677 | 262,144 | 32 | 1,000,000 |
| Full | 700,730,199 | 2,939,378 | 8,388,608 | 0.2 | 10,000,000 |

Each query fetches **one live ValMap chunk**. A seeded uniform sample with replacement selects the same base indices across layouts. The old replay usually queried a newly written version. Use the new serial measurement as the control for the new parallel measurements. These are in-process measurements and exclude network time. The fixture and sampling coins are for experiments only.

| Input and layout | PIR | Candidates | Extra rows | Upload B | Download B |
| --- | --- | ---: | ---: | ---: | ---: |
| 1% one server | FrodoPIR, width 8 | 4 | 16 | 4,194,304 | 247,584 |
| 1% four waves | DPF | 8 | 56 | 5,456 | 824,832 |
| Full four waves | DPF | 8 | 56 | 6,896 | 824,832 |
| 1% original walk | DPF | 8 | 96 | 5,456 | 1,283,072 |

Every measured query checks the plaintext and uses one round. All DPF modes use the same encrypted table, identical key pairs per draw and the same parallel client checks. Mode order rotates between draws. The combined run produces 700 checked sample measurements and 300 full measurements. To change the counts use `--queries N --warmup W`.

## Interpreting the results

Start with `summary.csv`. Compare `waves/concurrent` to `waves/serial` for the measured speedup on one host, then compare against `one-server/frodo`. Look at `waves/isolated` to estimate performance with a full host per server.

* **serial** runs the original single-threaded DPF server routine twice in sequence.
* **isolated** runs the parallel DPF routine twice in sequence with the full worker pool available to each party.
* **concurrent** runs both independent DPF evaluations together sharing one worker pool and the same read-only database allocation. They can share cache and contend for bandwidth. Scheduling and resource use can differ from two physical servers.
* **frodo** runs the one-server baseline in the same worker pool.

The summary reports means, with separate median and nearest-rank p95 for wall latency. Raw rows are in `queries.csv`. See `queries.log`, `machine.txt` and `run.json` for configuration and progress.

* `setup_s` is one static table build, repeated for context in each row and excluded from latency.
* `wall_ms` is elapsed lookup time through plaintext verification. `cpu_ms` is total process CPU across workers during the lookup, including dispatch.
* `server_a_ms` and `server_b_ms` measure individual evaluations. `server_wall_ms` measures their combined elapsed time, including overlap. For FrodoPIR the second party is zero.
* `critical_est_ms` for serial and isolated is wall time minus the combined server interval plus the slower party's time. This estimates independent hosts with zero network delay. For concurrent and FrodoPIR this field equals measured wall time.
* `reader_key_ms` covers class-group reader key derivation. `open_ms` is elapsed time for all trial decryptions and validation. `kem_work_ms` sums overlapping class-group header decapsulation durations within that interval. Do not add it to wall or CPU time. `other_ms` is the rest of the lookup, including client PIR work.
