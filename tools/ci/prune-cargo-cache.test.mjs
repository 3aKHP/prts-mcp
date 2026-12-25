import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import {
  discoverIntegrationTestStems,
  discoverLocalTargetStems,
  expandHome,
  parseArgs,
  pruneCargoHome,
  pruneTargetDir,
} from './prune-cargo-cache.mjs';

test('pruneTargetDir removes incremental, package, doc, bin, and integration test outputs while preserving third-party deps', () => {
  const dir = mkdtempSync(join(tmpdir(), 'prts-prune-cache-'));
  try {
    const target = join(dir, 'target');
    const paths = [
      'target/package/prts-mcp.crate',
      'target/doc/index.html',
      'target/tmp/test-scratch.bin',
      'target/debug/incremental/session/s.bin',
      'target/debug/examples/data_compiler',
      'target/debug/prts-mcp-rust',
      'target/debug/deps/libprts_mcp_rust-abc123.rlib',
      'target/debug/deps/prts_mcp_ts_bun-abc123',
      'target/debug/deps/database_sync-777888',
      'target/debug/deps/libserde-def456.rlib',
      'target/debug/.fingerprint/prts_mcp_rust-abc123/invoked.timestamp',
      'target/debug/.fingerprint/serde-def456/invoked.timestamp',
      'target/debug/build/prts-mcp-abc123/out/lib.a',
      'target/debug/build/libsqlite3-sys-def456/out/libsqlite3.a',
      'target/x86_64-unknown-linux-gnu/release/prtsctl',
      'target/x86_64-unknown-linux-gnu/release/deps/libtokio-999.rlib',
      'target/x86_64-unknown-linux-gnu/release/deps/prts_mcp_ghcr-111',
      'target/x86_64-unknown-linux-gnu/release/build/prts-mcp-222/output',
      'target/x86_64-unknown-linux-gnu/release/build/ring-333/out/libring.a',
      'target/x86_64-unknown-linux-gnu/release/incremental/x.bin',
    ];
    for (const rel of paths) {
      const full = join(dir, rel);
      mkdirSync(join(full, '..'), { recursive: true });
      writeFileSync(full, 'x');
    }

    const stats = pruneTargetDir(target, { extraPrefixes: ['database_sync'] });
    assert.ok(stats.removed > 0);
    assert.equal(existsSync(join(dir, 'target/package')), false);
    assert.equal(existsSync(join(dir, 'target/doc')), false);
    assert.equal(existsSync(join(dir, 'target/tmp')), false);
    assert.equal(existsSync(join(dir, 'target/debug/incremental')), false);
    assert.equal(existsSync(join(dir, 'target/debug/examples')), false);
    assert.equal(existsSync(join(dir, 'target/debug/prts-mcp-rust')), false);
    assert.equal(existsSync(join(dir, 'target/debug/deps/libprts_mcp_rust-abc123.rlib')), false);
    assert.equal(existsSync(join(dir, 'target/debug/deps/prts_mcp_ts_bun-abc123')), false);
    assert.equal(existsSync(join(dir, 'target/debug/deps/database_sync-777888')), false);
    assert.equal(existsSync(join(dir, 'target/debug/.fingerprint/prts_mcp_rust-abc123')), false);
    assert.equal(existsSync(join(dir, 'target/debug/build/prts-mcp-abc123')), false);
    assert.equal(existsSync(join(dir, 'target/x86_64-unknown-linux-gnu/release/prtsctl')), false);
    assert.equal(existsSync(join(dir, 'target/x86_64-unknown-linux-gnu/release/deps/prts_mcp_ghcr-111')), false);
    assert.equal(existsSync(join(dir, 'target/x86_64-unknown-linux-gnu/release/build/prts-mcp-222')), false);
    assert.equal(existsSync(join(dir, 'target/x86_64-unknown-linux-gnu/release/incremental')), false);

    // Third-party dependencies must remain intact.
    assert.equal(existsSync(join(dir, 'target/debug/deps/libserde-def456.rlib')), true);
    assert.equal(existsSync(join(dir, 'target/debug/.fingerprint/serde-def456/invoked.timestamp')), true);
    assert.equal(existsSync(join(dir, 'target/debug/build/libsqlite3-sys-def456/out/libsqlite3.a')), true);
    assert.equal(existsSync(join(dir, 'target/x86_64-unknown-linux-gnu/release/deps/libtokio-999.rlib')), true);
    assert.equal(existsSync(join(dir, 'target/x86_64-unknown-linux-gnu/release/build/ring-333/out/libring.a')), true);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('pruneCargoHome removes extracted registry/src but preserves registry/cache and index', () => {
  const dir = mkdtempSync(join(tmpdir(), 'prts-prune-home-'));
  try {
    const cargo = join(dir, 'cargo');
    for (const rel of ['registry/src/index/serde-1.0/lib.rs', 'registry/cache/index/serde-1.0.crate', 'registry/index/meta']) {
      const full = join(cargo, rel);
      mkdirSync(join(full, '..'), { recursive: true });
      writeFileSync(full, 'x');
    }
    const stats = pruneCargoHome(cargo);
    assert.equal(stats.removed, 1);
    assert.equal(existsSync(join(cargo, 'registry/src')), false);
    assert.equal(existsSync(join(cargo, 'registry/cache/index/serde-1.0.crate')), true);
    assert.equal(existsSync(join(cargo, 'registry/index/meta')), true);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('discoverLocalTargetStems scans tests and examples and prunes matching example outputs', () => {
  const dir = mkdtempSync(join(tmpdir(), 'prts-prune-stems-'));
  try {
    for (const rel of [
      'tests/my-integration.rs',
      'examples/story_index_digest.rs',
      'examples/custom-probe.rs',
      'target/debug/deps/my_integration-111',
      'target/debug/deps/story_index_digest-222',
      'target/debug/deps/custom_probe-333.d',
      'target/debug/deps/libanyhow-444.rlib',
    ]) {
      const full = join(dir, rel);
      mkdirSync(join(full, '..'), { recursive: true });
      writeFileSync(full, 'x');
    }

    assert.deepEqual(discoverIntegrationTestStems(dir), ['my_integration']);
    const stems = discoverLocalTargetStems(dir).sort();
    assert.deepEqual(stems, ['custom_probe', 'my_integration', 'story_index_digest']);

    const stats = pruneTargetDir(join(dir, 'target'), { extraPrefixes: stems });
    assert.equal(stats.removed, 3);
    assert.equal(existsSync(join(dir, 'target/debug/deps/my_integration-111')), false);
    assert.equal(existsSync(join(dir, 'target/debug/deps/story_index_digest-222')), false);
    assert.equal(existsSync(join(dir, 'target/debug/deps/custom_probe-333.d')), false);
    assert.equal(existsSync(join(dir, 'target/debug/deps/libanyhow-444.rlib')), true);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('expandHome handles tilde paths across Unix and Windows and parseArgs rejects missing values', () => {
  assert.equal(expandHome('~', '/home/tester'), '/home/tester');
  assert.equal(expandHome('~/.cargo', '/home/tester'), join('/home/tester', '.cargo'));
  assert.equal(expandHome('~\\.cargo', '/home/tester'), join('/home/tester', '.cargo'));
  assert.equal(expandHome('/abs/path', '/home/tester'), '/abs/path');
  assert.throws(() => parseArgs(['--target']), /Missing value for --target/);
  assert.throws(() => parseArgs(['--cargo-home', '--target', 'x']), /Missing value for --cargo-home/);
});
