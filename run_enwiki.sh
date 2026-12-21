#!/usr/bin/env bash
# Download a pinned history export, prepare the trace and execute all three tables.
set -euo pipefail
cd "$(dirname "$0")"
if [[ -z "${ENWIKI_DUMP_DIR:-}" && -z "${ENWIKI_TRACE:-}" ]]; then
  export ENWIKI_DATE=${ENWIKI_DATE:-2026-12-01}
fi
export ONLY=enwiki
exec ./run_server.sh
