#!/bin/sh
# Runs the ignored `bench_*` tests in release and prints their BENCH lines.
# Usage: scripts/bench.sh [filter]   (e.g. scripts/bench.sh bench_hashing)
# FOLDERFOX_BENCH_DIR: where the data is generated (needs about 3 GB; a real
# disk, not tmpfs). CARGO_PROFILE_RELEASE_LTO=off builds faster: note it in
# the results. Extra cargo arguments: BENCH_CARGO_ARGS (e.g. "--offline").
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
export FOLDERFOX_BENCH_DIR="${FOLDERFOX_BENCH_DIR:-${CARGO_TARGET_DIR:-$root/target}/bench-data}"
mkdir -p "$FOLDERFOX_BENCH_DIR"
# Nothing of the user's own profile is read or written.
config=$(mktemp -d)
trap 'rm -rf "$config"' EXIT
export FOLDERFOX_CONFIG_DIR="$config"
unset FOLDERFOX_PERF_LOG FOLDERFOX_DEBUG
cd "$root"
echo "commit=$(git rev-parse --short HEAD 2>/dev/null || echo unknown) lto=${CARGO_PROFILE_RELEASE_LTO:-thin (Cargo.toml)}"
log="$config/bench.log"
status=0
# shellcheck disable=SC2086
cargo test --release --locked ${BENCH_CARGO_ARGS:-} -p folderfox -p folderfox-index -p folderfox-engine -p folderfox-media -p folderfox-services -p folderfox-git -p folderfox-convert -p folderfox-cloud --bin folderfox --lib -- \
    "${1:-bench_}" --ignored --nocapture --test-threads=1 >"$log" 2>&1 || status=$?
grep -oE 'BENCH(-SKIP)? .*' "$log" || true
if [ "$status" -ne 0 ]; then
    tail -n 40 "$log" >&2
fi
exit "$status"
