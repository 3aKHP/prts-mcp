#!/usr/bin/env bash
set -euo pipefail
warm_cache="${PRTS_NATIVE_WARM_CACHE:-0}"
out="artifacts/native/${PRTS_NATIVE_ID}"
if [ "$warm_cache" = "1" ]; then
  mkdir -p "$CARGO_HOME" "$RUSTUP_HOME"
else
  mkdir -p "$out" "$CARGO_HOME" "$RUSTUP_HOME"
fi
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/prts-rustup.sh
bash /tmp/prts-rustup.sh -y --no-modify-path --profile minimal --default-toolchain 1.96.1
export PATH="$CARGO_HOME/bin:$PATH"
rustup toolchain install 1.89.0 --profile minimal
CARGO_TARGET_DIR=/work/.native-cache/msrv-target cargo +1.89.0 check --locked --bins --example package_data --example data_compiler --target "$PRTS_NATIVE_TARGET"
test_args=(--locked --target "$PRTS_NATIVE_TARGET" --lib --test native_text_corpus --test regex_corpus --test cli --test cli_inspection --test cli_process --test runtime_control --test runtime_jobs --test service_systemd --test cli_sync --test story_index --test data_backends --test database_sync --example package_data --example data_compiler)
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
# The packer runs on the host, where this container's sysroot is not mounted at
# /work. Copy the standard-library notices before leaving the build container.
cp -R "$(rustc --print sysroot)/share/doc/rust" "$out/rust-notices"
