#!/usr/bin/env bash
set -euo pipefail
warm_cache="${PRTS_NATIVE_WARM_CACHE:-0}"
rust_toolchain="${PRTS_RUST_TOOLCHAIN:?PRTS_RUST_TOOLCHAIN is required}"
run_msrv="${PRTS_NATIVE_MSRV:-1}"
msrv_version="${PRTS_MSRV_VERSION:-}"
msrv_covered_by="${PRTS_MSRV_COVERED_BY:-}"
if [ "$run_msrv" != "0" ] && [ "$run_msrv" != "1" ]; then
  echo "PRTS_NATIVE_MSRV must be 0 or 1, got: ${run_msrv}" >&2
  exit 1
fi
if [ "$run_msrv" = "1" ] && [ -z "$msrv_version" ]; then
  echo "PRTS_MSRV_VERSION is required when PRTS_NATIVE_MSRV=1" >&2
  exit 1
fi
out="artifacts/native/${PRTS_NATIVE_ID}"
if [ "$warm_cache" = "1" ]; then
  mkdir -p "$CARGO_HOME" "$RUSTUP_HOME"
else
  mkdir -p "$out" "$CARGO_HOME" "$RUSTUP_HOME"
fi
rustup_version="1.29.4"
case "$PRTS_NATIVE_TARGET" in
  x86_64-unknown-linux-gnu)
    rustup_sha256="dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13"
    ;;
  aarch64-unknown-linux-gnu)
    rustup_sha256="62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125"
    ;;
  *)
    echo "Unsupported PRTS_NATIVE_TARGET for pinned rustup-init: ${PRTS_NATIVE_TARGET}" >&2
    exit 1
    ;;
esac
curl --proto '=https' --tlsv1.2 -sSf \
  "https://static.rust-lang.org/rustup/archive/${rustup_version}/${PRTS_NATIVE_TARGET}/rustup-init" \
  -o /tmp/rustup-init
printf '%s  %s\n' "$rustup_sha256" /tmp/rustup-init | sha256sum -c -
chmod +x /tmp/rustup-init
/tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain "$rust_toolchain"
rm -f /tmp/rustup-init
export PATH="$CARGO_HOME/bin:$PATH"
if [ "$run_msrv" = "1" ]; then
  rustup toolchain install "$msrv_version" --profile minimal
  CARGO_TARGET_DIR=/work/.native-cache/msrv-target cargo +"$msrv_version" check --locked --bins --example package_data --example data_compiler --target "$PRTS_NATIVE_TARGET"
fi
test_args=(--locked --target "$PRTS_NATIVE_TARGET" --lib --test native_text_corpus --test regex_corpus --test cli --test cli_inspection --test cli_process --test runtime_control --test runtime_jobs --test service_systemd --test cli_sync --test story_index --test data_backends --test database_sync --test release_signing --example package_data --example data_compiler)
if [ "$warm_cache" = "1" ]; then
  cargo test --no-run "${test_args[@]}"
else
  cargo test "${test_args[@]}"
fi
cargo build --locked --release --bins --example package_data --example data_compiler --target "$PRTS_NATIVE_TARGET"
if [ "$warm_cache" = "1" ]; then
  echo "Linux native cache warmed: ${PRTS_NATIVE_ID} (${PRTS_NATIVE_TARGET})"
  exit 0
fi
cargo metadata --locked --format-version 1 --filter-platform "$PRTS_NATIVE_TARGET" > "$out/cargo-metadata.json"
rustc --print sysroot > "$out/rust-sysroot.txt"
rustc -vV > "$out/compiler.txt"
gcc --version >> "$out/compiler.txt"
ldd --version >> "$out/compiler.txt"
if [ "$run_msrv" = "1" ]; then
  echo "msrvCheck: ${msrv_version}" >> "$out/compiler.txt"
elif [ -n "$msrv_covered_by" ]; then
  echo "msrvCheck: null (covered by ${msrv_covered_by})" >> "$out/compiler.txt"
else
  echo "msrvCheck: null" >> "$out/compiler.txt"
fi
# The packer runs on the host, where this container's sysroot is not mounted at
# /work. Copy the standard-library notices before leaving the build container.
cp -R "$(rustc --print sysroot)/share/doc/rust" "$out/rust-notices"
