#!/usr/bin/env bash
# Resume the scale comparison without running a second import in parallel.
set -euo pipefail
umask 077
cd "$(dirname "$0")"
export TRACES="${TRACES:-$HOME/two-server-uokvs/data-store}"
export ENWIKI_JOBS="${ENWIKI_JOBS:-48}"
export ENWIKI_FORMAT="${ENWIKI_FORMAT:-7z}"
target="${ENWIKI_TRACE:-$TRACES/enwiki-${ENWIKI_DATE:-2026-12-01}.tsv}"
if [[ ! -f "$target" && "$ENWIKI_FORMAT" == 7z ]]; then
    tools="$HOME/.local/share/enwiki-7zip"
    export PATH="$PATH:$tools/usr/bin"
    if ! command -v 7zz >/dev/null && ! command -v 7z >/dev/null && ! command -v bsdtar >/dev/null; then
        # On Ubuntu avoid invoking dpkg configuration or kernel post-install hooks.
        echo "Extracting Ubuntu's 7zip package locally in $tools (no sudo)"
        mkdir -p "$tools"
        (
            cd "$tools"
            tmp=$(mktemp -d)
            cd "$tmp"
            apt-get download 7zip
            dpkg-deb -x ./7zip_*.deb "$tools"
        )
    fi
fi
if [[ "${1:-}" == --check ]]; then
    exec python3 -B samples/prepare_history.py "$target" --check
fi
if command -v pgrep >/dev/null && pgrep -u "$(id -u)" -f '[/]samples/prepare_history[.]py([[:space:]]|$)' >/dev/null; then
    echo "Another importer is still running. Stop it with Ctrl+C in its terminal before resuming." >&2
    exit 1
fi
exec ./run_scale.py auto "$@"
