import { existsSync, readdirSync, rmSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const LOCAL_PREFIXES = [
  'prts_mcp_rust',
  'libprts_mcp_rust',
  'prts_mcp_ghcr',
  'prts_mcp',
  'prts-mcp',
  'prtsctl',
  'package_data',
  'data_compiler',
  'rmcp_probe',
];

function isLocalArtifact(name) {
  return LOCAL_PREFIXES.some(prefix =>
    name === prefix ||
    name === `${prefix}.exe` ||
    name === `${prefix}.d` ||
    name === `${prefix}.pdb` ||
    name.startsWith(`${prefix}-`) ||
    name.startsWith(`${prefix}.`)
  );
}

function removePath(targetPath, stats) {
  if (!existsSync(targetPath)) return;
  rmSync(targetPath, { recursive: true, force: true });
  stats.removed += 1;
}

function pruneProfileDir(profileDir, stats) {
  if (!existsSync(profileDir)) return;
  removePath(join(profileDir, 'incremental'), stats);
  removePath(join(profileDir, 'examples'), stats);
  for (const entry of readdirSync(profileDir, { withFileTypes: true })) {
    if (entry.isDirectory()) {
      if (entry.name === 'deps' || entry.name === '.fingerprint') {
        const subDir = join(profileDir, entry.name);
        for (const item of readdirSync(subDir)) {
          if (isLocalArtifact(item)) removePath(join(subDir, item), stats);
        }
      }
      continue;
    }
    if (isLocalArtifact(entry.name)) removePath(join(profileDir, entry.name), stats);
  }
}

export function pruneTargetDir(targetDir) {
  const stats = { removed: 0 };
  if (!existsSync(targetDir)) return stats;
  removePath(join(targetDir, 'package'), stats);
  removePath(join(targetDir, 'doc'), stats);
  for (const entry of readdirSync(targetDir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const full = join(targetDir, entry.name);
    if (entry.name === 'debug' || entry.name === 'release') {
      pruneProfileDir(full, stats);
    } else if (entry.name.includes('-')) {
      // Cross/explicit triple layout: target/<triple>/{debug,release}
      for (const profile of ['debug', 'release']) {
        pruneProfileDir(join(full, profile), stats);
      }
    }
  }
  return stats;
}

export function pruneCargoHome(cargoHome) {
  const stats = { removed: 0 };
  if (!existsSync(cargoHome)) return stats;
  removePath(join(cargoHome, 'registry', 'src'), stats);
  return stats;
}

function parseArgs(argv) {
  const targets = [];
  const cargoHomes = [];
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--target' && argv[i + 1]) {
      targets.push(resolve(argv[++i]));
    } else if (arg === '--cargo-home' && argv[i + 1]) {
      cargoHomes.push(resolve(argv[++i]));
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  if (targets.length === 0) targets.push(resolve('target'));
  if (cargoHomes.length === 0) cargoHomes.push(resolve(process.env.CARGO_HOME ?? join(homedir(), '.cargo')));
  return { targets, cargoHomes };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { targets, cargoHomes } = parseArgs(process.argv.slice(2));
  let total = 0;
  for (const dir of targets) total += pruneTargetDir(dir).removed;
  for (const dir of cargoHomes) total += pruneCargoHome(dir).removed;
  console.log(`CARGO_CACHE_PRUNED: ${total} entries removed`);
}
