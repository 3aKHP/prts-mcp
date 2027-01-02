import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { root, config, id, out, run, flags, buildEnv, json, version, rustToolchain, msrvVersion } from './common.mjs';

const extraArgs = process.argv.slice(3);
const unknownArg = extraArgs.find(arg => arg !== '--warm-cache');
if (unknownArg !== undefined) {
  throw new Error(`Unknown argument for build.mjs: ${JSON.stringify(unknownArg)} (expected optional --warm-cache)`);
}
const warmCache = extraArgs.includes('--warm-cache');
if (!warmCache) {
  mkdirSync(out, { recursive: true });
}
if (config.os === 'linux') {
  // A native container shares the host CPU; no QEMU/cross toolchain is used.
  const dockerArgs = ['run', '--rm', '--user', `${process.getuid()}:${process.getgid()}`,
    '-v', `${root}:/work`, '-w', '/work',
    '-e', 'CARGO_HOME=/work/.native-cache/cargo', '-e', 'RUSTUP_HOME=/work/.native-cache/rustup',
    '-e', `RUSTFLAGS=${flags}`, '-e', `PRTS_NATIVE_TARGET=${config.target}`, '-e', `PRTS_NATIVE_ID=${id}`,
    '-e', `PRTS_RUST_TOOLCHAIN=${rustToolchain}`,
    '-e', `PRTS_NATIVE_MSRV=${config.msrvCheck ? '1' : '0'}`,
    '-e', `PRTS_MSRV_VERSION=${msrvVersion}`,
    '-e', `PRTS_MSRV_COVERED_BY=${config.msrvCoveredBy ?? ''}`];
  for (const key of ['CARGO_INCREMENTAL', 'CARGO_PROFILE_DEV_DEBUG']) {
    if (process.env[key] !== undefined) {
      dockerArgs.push('-e', `${key}=${process.env[key]}`);
    }
  }
  if (warmCache) {
    dockerArgs.push('-e', 'PRTS_NATIVE_WARM_CACHE=1');
  }
  dockerArgs.push(config.builder, 'bash', 'tools/native/linux-build.sh');
  run('docker', dockerArgs, { stdio: 'inherit' });
} else {
  if (config.msrvCheck) {
    run('rustup', ['toolchain', 'install', msrvVersion, '--profile', 'minimal'], { stdio: 'inherit' });
    run('cargo', [`+${msrvVersion}`, 'check', '--locked', '--bins', '--example', 'package_data', '--example', 'data_compiler', '--target', config.target], {
      stdio: 'inherit',
      env: { ...buildEnv, CARGO_TARGET_DIR: join(root, '.native-cache', 'msrv-target') },
    });
  }
  // Only suites that use tracked fixtures or construct their own data.
  const suites = [
    'native_text_corpus', 'regex_corpus', 'cli', 'cli_inspection', 'cli_process',
    'runtime_control', 'runtime_jobs', 'service_systemd', 'cli_sync', 'story_index',
    'data_backends', 'database_sync', 'custom_data_source', 'release_selection_corpus',
    'release_signing', 'emudhra_trust_regression', 'images_lock', 'images_sync',
    'images_transfer_bounds', 'images_v2', 'gamedata_cases', 'gamemode_vfs', 'skeleton',
  ];
  run('cargo', ['test', ...(warmCache ? ['--no-run'] : []), '--locked', '--target', config.target, '--lib',
    ...suites.flatMap((suite) => ['--test', suite]),
    '--example', 'package_data', '--example', 'data_compiler'], { stdio: 'inherit' });
  run('cargo', ['build', '--locked', '--release', '--bins', '--example', 'package_data', '--example', 'data_compiler', '--target', config.target], { stdio: 'inherit' });
  if (!warmCache) {
    writeFileSync(join(out, 'cargo-metadata.json'), run('cargo', ['metadata', '--locked', '--format-version', '1',
      '--filter-platform', config.target]));
    writeFileSync(join(out, 'rust-sysroot.txt'), run('rustc', ['--print', 'sysroot']).trim());
    json(join(out, 'compiler.json'), {
      rustc: run('rustc', ['-vV']),
      msrvCheck: config.msrvCheck ? msrvVersion : null,
      msrvCoveredBy: config.msrvCoveredBy ?? null,
      cCompiler: config.os === 'win32' ? run('clang-cl', ['--version']) : run('cc', ['--version']),
      flags,
    });
  }
}
if (warmCache) {
  console.log(`NATIVE_CACHE_WARMED: ${id} (${config.target})`);
  process.exit(0);
}
// A moved checkout must not accidentally reuse metadata from another build.
const meta = JSON.parse(readFileSync(join(out, 'cargo-metadata.json')));
if (!meta.packages.some(p => p.name === 'prts-mcp' && p.version === version)) {
  throw new Error('Native build metadata does not identify the current product');
}
