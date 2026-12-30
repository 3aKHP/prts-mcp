import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { lstatSync, readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { isDeepStrictEqual, parseArgs } from 'node:util';
import { runInNewContext } from 'node:vm';

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const MANIFEST = '.github/issue-seal.json';
const PUBLIC_KEY = '.github/private-context.pub';
const SEAL_DIR = '.github/pages/seal';
const SEAL_FILES = ['index.html', 'seal.js', 'vendor-crypto.js', 'THIRD-PARTY-LICENSES.txt'];
// Update these pins only after reviewing a rebuilt bundle (including key rotations).
const SCRIPT_SHA256 = {
  'vendor-crypto.js': '0bc565ab6fc82fa9722983d0aa438e489f209242464210b3b6a3d6fd72f4efd2',
  'seal.js': '0f68e3577dd704e059b8de0b5ef618cad1497a05fc784b0586a0776f068d3722',
};
// The split bundle starts with esbuild's config literal, with one level of nesting for active_key.
const CONFIG_TOKEN = /(?:"(?:[^"\\]|\\.)*"|[^{}"])/.source;
const EMBEDDED_CONFIG = new RegExp(
  String.raw`^\s*\(\(\)\s*=>\s*\{\s*(?:var|let|const)\s+[\w$]+\s*=\s*(\{(?:${CONFIG_TOKEN}|\{${CONFIG_TOKEN}*\})*\})\s*;`,
);

function timestamp(value) {
  if (typeof value !== 'string') return null;
  const match = /^(\d{4}-\d{2}-\d{2})T((?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d)(?:\.(\d+))?(Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/i.exec(value);
  if (!match) return null;
  const [, date, time, fraction = '', zone] = match;
  const midnight = Date.parse(date);
  if (!Number.isFinite(midnight) || new Date(midnight).toISOString().slice(0, 10) !== date) return null;
  return { second: Date.parse(`${date}T${time}${zone}`), fraction: fraction.replace(/0+$/, '') };
}

function checkManifest(manifest, repo, repoId) {
  const problems = [];
  if (manifest?.schema_version !== 1) problems.push('schema_version must be 1');
  if (!Number.isInteger(manifest?.manifest_version) || manifest.manifest_version < 1) {
    problems.push('manifest_version must be a positive integer');
  }
  if (manifest?.repo !== repo) problems.push(`repo must be ${repo}`);
  if (manifest?.repo_id !== repoId || typeof repoId !== 'string' || !/^\d+$/.test(repoId)) {
    problems.push(`repo_id must be the repository ID string ${repoId}`);
  }
  if (!Array.isArray(manifest?.keys) || manifest.keys.length === 0) {
    return [...problems, 'keys must be a non-empty array'];
  }

  const keyIds = new Set();
  const recipients = new Set();
  let activeCount = 0;
  for (const [index, key] of manifest.keys.entries()) {
    const label = `keys[${index}]`;
    const { key_id, algorithm, status, recipient, fingerprint_sha256, created_at, expires_at } = key ?? {};
    if (typeof key_id !== 'string' || !/^[a-z0-9][a-z0-9._-]{0,63}$/.test(key_id) || keyIds.has(key_id)) {
      problems.push(`${label} must have a valid, unique key_id`);
    }
    keyIds.add(key_id);
    if (algorithm !== 'mlkem768x25519') problems.push(`${label} has an unsupported algorithm`);
    if (!['active', 'retired', 'revoked'].includes(status)) problems.push(`${label} has an invalid status`);
    if (status === 'active') activeCount++;
    if (typeof recipient !== 'string' || !/^age1pq1[a-z0-9]+$/.test(recipient)) {
      problems.push(`${label} recipient must be a lowercase age1pq1 key`);
    } else if (fingerprint_sha256 !== createHash('sha256').update(recipient).digest('hex')) {
      problems.push(`${label} fingerprint_sha256 does not match the recipient`);
    }
    if (recipients.has(recipient)) problems.push(`${label} must have a unique recipient`);
    recipients.add(recipient);
    const created = timestamp(created_at);
    if (!created) problems.push(`${label} created_at must be an RFC3339 timestamp`);
    if (expires_at !== undefined) {
      const expires = timestamp(expires_at);
      if (!expires || (created && (expires.second < created.second ||
          (expires.second === created.second && expires.fraction <= created.fraction)))) {
        problems.push(`${label} expires_at must be an RFC3339 timestamp after created_at`);
      }
    }
  }
  if (activeCount > 1) problems.push('keys may contain at most one active key');
  return problems;
}

function canonicalJson(value) {
  return JSON.stringify(value, (_key, entry) => {
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) return entry;
    return Object.fromEntries(Object.keys(entry).sort().map((key) => [key, entry[key]]));
  });
}

export function checkManifestHistory(prev, next) {
  const problems = [];
  if (canonicalJson(prev) !== canonicalJson(next) && !(next.manifest_version > prev.manifest_version)) {
    problems.push('manifest_version must increase when the manifest changes');
  }
  const nextKeys = new Map(next.keys.map((key) => [key.key_id, key]));
  for (const oldKey of prev.keys) {
    const key = nextKeys.get(oldKey.key_id);
    if (!key) {
      problems.push(`historical key_id ${oldKey.key_id} must remain in the manifest`);
      continue;
    }
    for (const field of ['recipient', 'algorithm', 'fingerprint_sha256']) {
      if (key[field] !== oldKey[field]) problems.push(`historical key_id ${oldKey.key_id} changed ${field}`);
    }
    if (oldKey.status === 'revoked' && key.status !== 'revoked') {
      problems.push(`revoked key_id ${oldKey.key_id} must stay revoked`);
    }
  }
  return problems;
}

function checkHtml(html, problems) {
  const tags = /<!--[\s\S]*?(?:-->|$)|<(\/?)([a-z][\w:-]*)((?:"[^"]*"|'[^']*'|[^<>"'])*)>/gi;
  const scripts = [];
  let inHead = false;
  let policy;
  let plaintext;
  for (let tag; (tag = tags.exec(html));) {
    const [, closing, name, source] = tag;
    const element = name?.toLowerCase();
    if (element === 'head') inHead = !closing;
    if (element === 'body') inHead = false;
    if (!element || closing) continue;

    const attrs = new Map();
    for (const [, name, doubleQuoted, singleQuoted, bare] of source.matchAll(
      /([^\s=/'"<>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g,
    )) {
      const attr = name.toLowerCase();
      if (!attrs.has(attr)) attrs.set(attr, doubleQuoted ?? singleQuoted ?? bare ?? '');
    }
    if (element === 'script') scripts.push(attrs.size === 1 ? attrs.get('src') : undefined);
    if (element === 'meta' && inHead && scripts.length === 0 &&
        attrs.get('http-equiv')?.toLowerCase() === 'content-security-policy') {
      policy ??= attrs.get('content') ?? '';
    }
    if (element === 'textarea' && attrs.get('id') === 'plaintext') plaintext ??= attrs;
    if (['script', 'style', 'title', 'textarea', 'template', 'noscript'].includes(element)) {
      const end = new RegExp(`</${element}\\s*>`, 'gi');
      end.lastIndex = tags.lastIndex;
      tags.lastIndex = end.exec(html) ? end.lastIndex : html.length;
    }
  }

  const directives = new Map();
  for (const part of (policy ?? '').split(';')) {
    const [name, ...values] = part.trim().split(/\s+/);
    if (!directives.has(name.toLowerCase())) directives.set(name.toLowerCase(), values.join(' '));
  }
  for (const name of ['default-src', 'script-src', 'connect-src', 'form-action', 'base-uri']) {
    const value = name === 'script-src' ? "'self'" : "'none'";
    if (directives.get(name) !== value) problems.push(`index.html needs CSP ${name} ${value} before the first script`);
  }
  if (directives.has('script-src-elem') && directives.get('script-src-elem') !== "'self'") {
    problems.push("index.html needs CSP script-src-elem 'self' when set");
  }
  if (plaintext?.get('spellcheck')?.toLowerCase() !== 'false') {
    problems.push('index.html #plaintext textarea must set spellcheck="false"');
  }
  if (!isDeepStrictEqual(scripts, ['./vendor-crypto.js', './seal.js'])) {
    problems.push('index.html must load exactly ./vendor-crypto.js followed by ./seal.js');
  }
}

function checkEmbeddedConfig(seal, manifest, active, problems) {
  const literal = EMBEDDED_CONFIG.exec(seal)?.[1];
  let embedded;
  try {
    // Quote bare property names while preserving string values.
    embedded = JSON.parse(literal?.replace(/"(?:[^"\\]|\\.)*"|([a-zA-Z_$][\w$]*)(?=\s*:)/g,
      (token, name) => name ? JSON.stringify(name) : token));
  } catch {
    problems.push('seal.js must start with the embedded config object');
    return;
  }
  for (const field of ['schema_version', 'manifest_version', 'repo_id', 'repo']) {
    if (embedded[field] !== manifest[field]) problems.push(`seal.js ${field} must match the manifest`);
  }
  if (!active) {
    if (embedded.active_key !== null) problems.push('seal.js must embed active_key:null when no key is active');
    return;
  }
  const { key_id, algorithm, recipient, fingerprint_sha256, status, expires_at } = active;
  if (!isDeepStrictEqual(embedded.active_key, {
    key_id, algorithm, recipient, fingerprint_sha256, status, expires_at: expires_at ?? '',
  })) {
    problems.push('seal.js active_key must match the manifest');
  }
}

function checkPublishedKey(root, manifest, problems) {
  const pub = readFileSync(join(root, PUBLIC_KEY));
  const scripts = new Map();
  for (const [name, expected] of Object.entries(SCRIPT_SHA256)) {
    const bytes = readFileSync(join(root, SEAL_DIR, name));
    if (createHash('sha256').update(bytes).digest('hex') !== expected) {
      problems.push(`${name} SHA-256 mismatch`);
    }
    scripts.set(name, bytes.toString('utf8'));
  }
  const verified = problems.length === 0;
  const seal = scripts.get('seal.js');
  const active = manifest.keys.find((key) => key.status === 'active');
  checkEmbeddedConfig(seal, manifest, active, problems);
  for (const key of manifest.keys) {
    if (key.status !== 'active' && seal.includes(key.recipient)) {
      problems.push(`seal.js contains the non-active recipient for ${key.key_id}`);
    }
  }
  if (!active) {
    const lines = pub.toString('utf8').split(/\r?\n/).filter(Boolean);
    if (lines.length === 0 || lines.some((line) => !line.startsWith('#') || line.includes('age1pq1'))) {
      problems.push(`${PUBLIC_KEY} must be comment-only with no recipient when no key is active`);
    }
    return;
  }

  if (!pub.equals(Buffer.from(`${active.recipient}\n`))) {
    problems.push(`${PUBLIC_KEY} must match the active recipient followed by one LF`);
  }
  // Only execute the exact bytes verified above. node:vm is not a sandbox.
  if (!verified) return;
  try {
    const ctx = { crypto: globalThis.crypto, TextEncoder, TextDecoder };
    const vendor = scripts.get('vendor-crypto.js');
    runInNewContext(vendor, ctx, { filename: 'vendor-crypto.js', timeout: 1000 });
    const encrypter = new ctx.__ISSUE_SEAL_AGE__.Encrypter();
    encrypter.addRecipient(active.recipient);
  } catch (error) {
    problems.push(`vendor-crypto.js could not parse the active recipient: ${error.message}`);
  }
}

export function verifyIssueSeal(root, { repo = '3aKHP/prts-mcp', repo_id = '1204990174', base } = {}) {
  const dir = join(root, SEAL_DIR);
  if (!lstatSync(dir, { throwIfNoEntry: false })?.isDirectory()) return [`${SEAL_DIR} must be a directory`];
  const problems = readdirSync(dir).filter((name) => !SEAL_FILES.includes(name))
    .map((name) => `${SEAL_DIR}/${name} is an unexpected entry`);
  for (const file of [MANIFEST, PUBLIC_KEY, ...SEAL_FILES.map((name) => `${SEAL_DIR}/${name}`)]) {
    if (!lstatSync(join(root, file), { throwIfNoEntry: false })?.isFile()) {
      problems.push(`${file} must be a regular file`);
    }
  }
  if (problems.length > 0) return problems;

  let manifest;
  try {
    manifest = JSON.parse(readFileSync(join(root, MANIFEST), 'utf8'));
  } catch (error) {
    return [`${MANIFEST}: ${error.message}`];
  }
  problems.push(...checkManifest(manifest, repo, repo_id).map((problem) => `${MANIFEST}: ${problem}`));
  if (problems.length === 0) checkPublishedKey(root, manifest, problems);
  checkHtml(readFileSync(join(root, SEAL_DIR, 'index.html'), 'utf8'), problems);
  if (base !== undefined && problems.length === 0) {
    const prev = readBaseManifest(root, base);
    if (prev !== undefined) problems.push(...checkManifestHistory(prev, manifest));
  }
  return problems;
}

function readBaseManifest(root, base) {
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', stdio: 'pipe' });
  const tree = git('rev-parse', '--verify', '--end-of-options', `${base}^{tree}`).trim();
  if (!git('ls-tree', '--name-only', tree, '--', MANIFEST).trim()) return undefined;
  return JSON.parse(git('show', `${tree}:${MANIFEST}`));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const { values: { base } } = parseArgs({ options: { base: { type: 'string' } } });
    const problems = verifyIssueSeal(REPO_ROOT, { base });
    for (const problem of problems) console.error(`ISSUE_SEAL_DRIFT: ${problem}`);
    if (problems.length > 0) process.exitCode = 1;
    else console.log('ISSUE_SEAL_PASS: manifest, public key, and seal page are consistent');
  } catch (error) {
    console.error(`ISSUE_SEAL_ERROR: ${error.message}`);
    process.exitCode = 1;
  }
}
