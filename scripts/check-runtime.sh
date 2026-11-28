#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
case "${1:-}" in
  ""|--full) ;;
  *) echo 'Usage: scripts/check-runtime.sh [--full]' >&2; exit 2 ;;
esac
command -v cargo >/dev/null
command -v rustc >/dev/null
command -v cc >/dev/null
cargo --version
rustc --version
cc --version | head -n 1
cargo metadata --locked --no-deps --format-version 1 >/dev/null
command -v node >/dev/null
node tools/ci/versions.mjs
if [[ "${1:-}" == --full ]]; then
  command -v node >/dev/null
  command -v npm >/dev/null
  command -v bun >/dev/null
  node -e 'if (Number(process.versions.node.split(".")[0]) < 22) process.exit(1)'
  cargo fmt --all -- --check
  cargo build --locked --release --bins --example package_data --example data_compiler
  PRTS_SKIP_DATA_COMPILER_BUILD=1 node tools/prepare-validation.mjs
  cargo clippy --locked --all-targets -- -D warnings
  cargo test --locked
  cargo test --locked --example package_data
  node -e 'import("./tools/wiki-replay.mjs").then(m => m.ensureWikiCerts())'

  verify_log_dir="$(mktemp -d "${TMPDIR:-/tmp}/prts-verify-XXXXXX")"
  verify_pids=()
  verify_logs_emitted=0
  cleanup_verify() {
    for pid in "${verify_pids[@]:-}"; do
      if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
        kill "$pid" 2>/dev/null || true
      fi
    done
    if (( verify_logs_emitted == 0 )) && [[ -d "$verify_log_dir" ]]; then
      for f in json.log sqlite.log lifecycle.log regexp.log; do
        if [[ -s "$verify_log_dir/$f" ]]; then
          printf '=== partial %s (interrupted) ===\n' "$f"
          cat "$verify_log_dir/$f"
        fi
      done
    fi
    rm -rf "$verify_log_dir"
  }
  trap cleanup_verify EXIT
  node tools/verify.mjs --all >"$verify_log_dir/json.log" 2>&1 &
  pid_json=$!; verify_pids+=("$pid_json")
  node tools/verify.mjs --all --backend sqlite >"$verify_log_dir/sqlite.log" 2>&1 &
  pid_sqlite=$!; verify_pids+=("$pid_sqlite")
  node tools/verify-p8-lifecycle.mjs --images-volume .runtime/fixtures/ts-images-v1 >"$verify_log_dir/lifecycle.log" 2>&1 &
  pid_lifecycle=$!; verify_pids+=("$pid_lifecycle")
  node tools/check-native-regexp.mjs >"$verify_log_dir/regexp.log" 2>&1 &
  pid_regexp=$!; verify_pids+=("$pid_regexp")

  rc_regexp=0; wait "$pid_regexp" || rc_regexp=$?
  printf '=== check-native-regexp.mjs (exit %d) ===\n' "$rc_regexp"
  cat "$verify_log_dir/regexp.log"
  rc_lifecycle=0; wait "$pid_lifecycle" || rc_lifecycle=$?
  printf '=== verify-p8-lifecycle.mjs (exit %d) ===\n' "$rc_lifecycle"
  cat "$verify_log_dir/lifecycle.log"
  rc_json=0; wait "$pid_json" || rc_json=$?
  printf '=== verify.mjs --all (exit %d) ===\n' "$rc_json"
  cat "$verify_log_dir/json.log"
  rc_sqlite=0; wait "$pid_sqlite" || rc_sqlite=$?
  printf '=== verify.mjs --all --backend sqlite (exit %d) ===\n' "$rc_sqlite"
  cat "$verify_log_dir/sqlite.log"
  verify_logs_emitted=1

  if (( rc_json != 0 || rc_sqlite != 0 || rc_lifecycle != 0 || rc_regexp != 0 )); then
    exit 1
  fi
fi
