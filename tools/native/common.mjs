// Build/test tooling only. Released programs do not execute Node.
import { fileURLToPath } from 'node:url';
import { readFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { resolve, join } from 'node:path';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';

export const root = fileURLToPath(new URL('../../', import.meta.url));
export const targets = JSON.parse(readFileSync(join(root, 'packaging/native/targets.json')));
export const bins = ['prtsctl', 'prts-mcp', 'prts-mcp-ts', 'prts-mcp-ts-bun', 'prts-mcp-ts-stdio', 'prts-mcp-ghcr'];
export const id = process.argv[2];
export const config = targets[id];
if (!config) throw new Error(`Usage: node tools/native/<build|pack|audit|probe>.mjs <${Object.keys(targets).join('|')}>`);
if (typeof config.msrvCheck !== 'boolean') {
  throw new Error(`Target ${id} in packaging/native/targets.json must declare boolean msrvCheck`);
}
if (typeof config.os !== 'string' || config.os.length === 0) {
  throw new Error(`Target ${id} in packaging/native/targets.json must declare non-empty os`);
}
if (config.msrvCheck) {
  if (config.msrvCoveredBy != null) {
    throw new Error(`Representative target ${id} must not declare msrvCoveredBy`);
  }
} else {
  const coverId = config.msrvCoveredBy;
  if (typeof coverId !== 'string' || coverId.length === 0 || coverId === id || !Object.hasOwn(targets, coverId)) {
    throw new Error(`Target ${id} with msrvCheck=false must declare a valid distinct msrvCoveredBy target`);
  }
  if (targets[coverId].msrvCheck !== true) {
    throw new Error(`Target ${id} msrvCoveredBy target ${coverId} must have msrvCheck: true`);
  }
  if (targets[coverId].os !== config.os) {
    throw new Error(`Target ${id} (${config.os}) cannot delegate MSRV coverage across OS families to ${coverId} (${targets[coverId].os})`);
  }
}
// Cross builds cannot silently masquerade as native runtime evidence.
if (process.platform !== config.os || process.arch !== config.arch) {
  throw new Error(`${id} requires a native ${config.os}/${config.arch} host; got ${process.platform}/${process.arch}`);
}
const cargoToml = readFileSync(join(root, 'Cargo.toml'), 'utf8');
const packageSection = cargoToml.split(/^\[package\][ \t]*\r?$/m)[1]?.split(/^\[/m)[0] ?? '';
export const version = packageSection.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
if (!version) throw new Error('Cargo.toml: missing [package] version');
const rawMsrv = packageSection.match(/^rust-version\s*=\s*"([^"]+)"/m)?.[1];
if (!rawMsrv) throw new Error('Cargo.toml: missing [package] rust-version');
export const msrvVersion = /^\d+\.\d+$/.test(rawMsrv) ? `${rawMsrv}.0` : rawMsrv;
if (!/^\d+\.\d+\.\d+$/.test(msrvVersion)) {
  throw new Error(`Cargo.toml: invalid rust-version "${rawMsrv}"`);
}
const toolchainToml = readFileSync(join(root, 'rust-toolchain.toml'), 'utf8');
const toolchainSection = toolchainToml.split(/^\[toolchain\][ \t]*\r?$/m)[1]?.split(/^\[/m)[0] ?? '';
export const rustToolchain = toolchainSection.match(/^channel\s*=\s*"([^"]+)"/m)?.[1];
if (!rustToolchain || !/^[A-Za-z0-9._-]+$/.test(rustToolchain)) {
  throw new Error(`rust-toolchain.toml: missing or invalid [toolchain] channel ${JSON.stringify(rustToolchain)}`);
}
export const out = resolve(root, 'artifacts/native', id);
export const stage = join(out, 'payload');
export const suffix = config.os === 'win32' ? '.exe' : '';
export const release = join(root, 'target', config.target, 'release');
export const flags = `-C target-cpu=${config.cpu}${config.crt === 'static' ? ' -C target-feature=+crt-static' : ''}`;
export const buildEnv = { ...process.env, RUSTFLAGS: flags,
  ...(config.deploymentTarget ? { MACOSX_DEPLOYMENT_TARGET: config.deploymentTarget } : {}) };
export function run(command, args, options = {}) {
  return execFileSync(command, args, { cwd: root, env: buildEnv, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, ...options });
}
export function json(path, value) {
  mkdirSync(resolve(path, '..'), { recursive: true });
  writeFileSync(path, JSON.stringify(value, null, 2) + '\n');
}
export function sha(path) { return createHash('sha256').update(readFileSync(path)).digest('hex'); }
// PowerShell single-quoted literals preserve Unicode and do not expand $ or
// backticks; only the embedded quote needs escaping. Never pass through a shell.
export function psLiteral(value) { return `'${value.replaceAll("'", "''")}'`; }
