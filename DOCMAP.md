# Parallel DocMap reads

Keep the extracted `twoserver-impl` and `updatable-okvs` folders together. The build uses the same native dependencies as the Wikipedia scale run. Run these commands from the extracted `twoserver-impl` on the benchmark server.

```sh
./run_docmap.py --check-only
./run_docmap.py --dataset both --threads 96
```

To queue the job behind the December 29 ValMap read experiment, replace the second command with

```sh
./run_docmap.py --dataset both --threads 96 \
    --after-reads "$HOME/two-server-uokvs/results/enwiki-reads-20261229-182010"
```

This option checks for the existing `full/run.json` and waits for a complete `full/summary.csv` with all three four-wave timings. If the preceding run fails it keeps waiting until interrupted. Without the option, start on an idle host.

## Inputs and outputs

The 1% sample runs first. The full job runs in a new process after the sample exits. Both reuse the ValMap runner's cached file checks and 80% chronological base. Neither task downloads Wikipedia or replays update batches. The loader scans the suffix for statistics. From the default root `~/two-server-uokvs/data-store` (override with `TRACES`), the paths are

* `scale-2026-12-01/one-percent.tsv` for the sample with 63,845 base articles. Override with `--trace`.
* `enwiki-2026-12-01.tsv` for full English Wikipedia with 6,461,802 base articles. Override with `--full-trace` or `ENWIKI_TRACE`.

Each run creates `results/enwiki-docmap-YYYYMMDD-HHMMSS/` with `machine.txt`, a combined `summary.csv`, and one folder per dataset. Each folder has its own `run.json`, `queries.log`, `queries.csv` and `summary.csv`. Every verified trial is flushed to disk. The sample summary is saved before the full job starts. Use `--dataset full` or `--dataset sample` to run just one.

## Measurement

The benchmark reconstructs the live DocMap from the history and uses the log's keyword search to obtain actual document row pointers. The compact layout uses the same row order and simulated ciphertext format as the dynamic DocMap. The traces contain article lengths and keyword changes, so the payloads are synthetic. Every retrieved row is checked byte for byte. The measured interval covers client assignment, DPF key generation, both servers and answer reconstruction. Setup, keyword lookup, ValMap retrieval, network delay, output verification and real article decryption are excluded.

By default each dataset runs five trials at each of 1, 10, 100 and 1,000 documents, with one excluded warmup per DPF mode at the smallest result size. Use `--queries N` and `--sizes 1,10,100,1000` to change these. We shuffle exact-frequency keywords with a fixed seed and cycle if necessary. If no exact match exists we sample the requested number of distinct articles from a keyword with the closest larger result, also deterministically. The raw `matches` column shows the untrimmed count and `exact_matches` counts exact trials. The run stops if no keyword matches enough articles. Results contain plaintext keywords.

* **serial** uses serial key generation and the original per-bucket DPF routine on each server in sequence.
* **isolated** parallelizes client key generation and bucket evaluation. Each server uses the entire worker pool in turn.
* **concurrent** runs both servers on one shared pool over the same read-only allocation. They may share cache and contend for memory bandwidth. This is also the default implementation in the dynamic DocMap reader.

The order rotates across trials. All three modes use the same document pointers, assignments, DPF key pairs and padded traffic per trial. `--parallel-only` runs just concurrent DPF. The regular default produces 60 measured reads per dataset. For a small build and functional check, use `./run_docmap.py --smoke --threads 8 --buckets 64 --queries 2 --frodo-sample`.

To include the more expensive one-server baseline use `--frodo-sample`. It runs width-32 FrodoPIR on trial zero of each sample size after DPF. Compare with the matching trial in the raw CSV. Frodo wall time includes offline client preparation, recorded as `prep_ms`. Frodo's backend counts real requests in the final partial batch and reports scans in groups of 32. The full job uses DPF only.

## Capacity and interpretation

Each 1,024-byte document chunk occupies a 1,059-byte simulated ciphertext, aligned to 1,064 bytes in the DPF database. Documents can span many rows. We place each row in three distinct buckets. A pass requests one answer from every nonempty bucket per server, using dummy queries to fill unused buckets. Overflow takes another pass. At 4,096 occupied buckets the two servers return 8,716,288 bytes per pass. `--buckets N` changes the layout for the entire job. Increasing N can reduce passes for large results and increases response traffic for small ones.

The 73,231,040 peak live rows in the full history imply at most 290.3 GiB for the compact reference and three coded copies together, before indices, allocator overhead and workload setup. The static benchmark holds just one coded database for both simulated parties. The log and history structures are dropped before the coded copies are built. Peak RSS on the 96-core host has yet to be measured.

Summary columns are means except `median_ms`, `max_passes` and counts. `wall_ms` measures local retrieval and `cpu_ms` sums process CPU over workers. `server_a_ms` and `server_b_ms` are per-party elapsed times. `server_wall_ms` measures both evaluations including any overlap. `rows_scanned` counts physical rows per server. `up_bytes` and `down_bytes` include both DPF parties. A pass is a database scan, not a measured network round.
