import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { copyFileSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { checkManifestHistory, verifyIssueSeal } from './issue-seal.mjs';

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const MANIFEST = '.github/issue-seal.json';
const PUBLIC_KEY = '.github/private-context.pub';
const SEAL_DIR = '.github/pages/seal';
const HTML = `${SEAL_DIR}/index.html`;
const SCRIPT = `${SEAL_DIR}/seal.js`;
const IDENTITY = { repo: '3aKHP/prts-mcp', repo_id: '1204990174' };
const source = JSON.parse(readFileSync(join(REPO_ROOT, MANIFEST), 'utf8'));

function key(key_id, recipient, status = 'active') {
  return {
    key_id, algorithm: 'mlkem768x25519', recipient, status,
    fingerprint_sha256: createHash('sha256').update(recipient).digest('hex'),
    created_at: '2026-12-06T20:03:02Z',
  };
}

const ACTIVE = key('fixture-v1', source.keys[0].recipient);
const RETIRED = key('fixture-v2', 'age1pq1historical', 'retired');
const DOC = { schema_version: 1, manifest_version: 1, ...IDENTITY, keys: [ACTIVE] };
const REVOKED = { ...DOC, manifest_version: 2, keys: [{ ...ACTIVE, status: 'revoked' }] };
const ROTATED = { ...DOC, manifest_version: 2, keys: [
  { ...ACTIVE, status: 'retired' },
  { ...RETIRED, status: 'active' },
] };

function bundle(manifest) {
  const key = manifest.keys.find((entry) => entry.status === 'active');
  const config = {
    schema_version: manifest.schema_version,
    manifest_version: manifest.manifest_version,
    repo_id: manifest.repo_id,
    repo: manifest.repo,
    display_name: 'PRTS-MCP',
    active_key: key ? {
      key_id: key.key_id, algorithm: key.algorithm, recipient: key.recipient,
      fingerprint_sha256: key.fingerprint_sha256, status: key.status, expires_at: key.expires_at ?? '',
    } : null,
  };
  return `(()=>{var R=${JSON.stringify(config).replace(/"([a-z_]+)":/g, '$1:')};})();\n`;
}

function fixture(t, manifest = DOC, overrides = {}) {
  const root = mkdtempSync(join(tmpdir(), 'issue-seal-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  mkdirSync(join(root, SEAL_DIR), { recursive: true });
  for (const name of ['index.html', 'vendor-crypto.js', 'THIRD-PARTY-LICENSES.txt']) {
    const file = join(SEAL_DIR, name);
    copyFileSync(join(REPO_ROOT, file), join(root, file));
  }
  const active = manifest.keys.find((key) => key.status === 'active');
  for (const [file, contents] of Object.entries({
    [MANIFEST]: JSON.stringify(manifest),
    [PUBLIC_KEY]: active ? `${active.recipient}\n` : '# No active issue-seal key\n',
    [SCRIPT]: bundle(manifest),
    ...overrides,
  })) {
    writeFileSync(join(root, file), contents);
  }
  return root;
}

function expectProblem(root, pattern) {
  assert.match(verifyIssueSeal(root).join('\n'), pattern);
}

test('repository issue-seal files are consistent', () => {
  assert.deepEqual(verifyIssueSeal(REPO_ROOT), []);
});

test('manifest identity must match the expected repository and ID', (t) => {
  const repo = 'example/other';
  const repo_id = '123456789';
  expectProblem(fixture(t, { ...DOC, repo }), /repo must be 3aKHP\/prts-mcp/);
  expectProblem(fixture(t, { ...DOC, repo_id }), /repo_id must be .*1204990174/);
  const root = fixture(t, { ...DOC, repo, repo_id });
  assert.deepEqual(verifyIssueSeal(root, { repo, repo_id }), []);
});

test('manifest keys need matching fingerprints and valid dates', (t) => {
  for (const [fields, expected] of [
    [{ fingerprint_sha256: '0'.repeat(64) }, /fingerprint_sha256/],
    [{ created_at: '2026-02-30T10:00:00Z' }, /created_at/],
    [{ expires_at: '2026-12-06T21:03:02+01:00' }, /expires_at/],
    [{ expires_at: '2026-12-07' }, /expires_at/],
  ]) {
    expectProblem(fixture(t, { ...DOC, keys: [{ ...ACTIVE, ...fields }] }), expected);
  }
  const valid = { ...ACTIVE, expires_at: '2026-12-06T21:03:02.0001+01:00' };
  assert.deepEqual(verifyIssueSeal(fixture(t, { ...DOC, keys: [valid] })), []);
});

test('a second active key is rejected', (t) => {
  const manifest = { ...DOC, keys: [ACTIVE, { ...RETIRED, status: 'active' }] };
  expectProblem(fixture(t, manifest), /at most one active key/);
});

test('the public key must match byte-for-byte and the seal directory must be clean', (t) => {
  for (const contents of [ACTIVE.recipient, `${ACTIVE.recipient}\r\n`, `${RETIRED.recipient}\n`]) {
    expectProblem(fixture(t, DOC, { [PUBLIC_KEY]: contents }), /private-context\.pub.*one LF/);
  }
  expectProblem(fixture(t, DOC, { [`${SEAL_DIR}/stray.txt`]: 'extra' }), /stray\.txt.*unexpected/);
});

test('the browser bundle must include active metadata and omit non-active recipients', (t) => {
  const script = bundle(DOC).replace(ACTIVE.fingerprint_sha256, 'stale-fingerprint');
  expectProblem(fixture(t, DOC, { [SCRIPT]: script }), /seal\.js.*missing.*fingerprint_sha256/);
  for (const status of ['retired', 'revoked']) {
    const manifest = { ...DOC, keys: [ACTIVE, { ...RETIRED, status }] };
    const leaking = `${bundle(manifest)}\nconst stale = "${RETIRED.recipient}";\n`;
    expectProblem(fixture(t, manifest, { [SCRIPT]: leaking }), /seal\.js.*non-active recipient/);
  }
});

test('the bundled age parser rejects a malformed hybrid recipient with a matching fingerprint', (t) => {
  const malformed = key('invalid-key', 'age1pq1notavalidkey');
  expectProblem(fixture(t, { ...DOC, keys: [malformed] }), /vendor-crypto\.js could not parse the active recipient/);
});

test('emergency revocation requires a comment-only public key file and a null embedded key', (t) => {
  assert.deepEqual(verifyIssueSeal(fixture(t, REVOKED)), []);
  for (const contents of ['', `${ACTIVE.recipient}\n`, `# ${ACTIVE.recipient}\n`]) {
    expectProblem(fixture(t, REVOKED, { [PUBLIC_KEY]: contents }), /private-context\.pub.*comment-only/);
  }
  expectProblem(fixture(t, REVOKED, { [SCRIPT]: bundle(DOC) }), /seal\.js.*non-active recipient/);
  const staleConfig = bundle(REVOKED).replace('active_key:null', 'active_key:{}') + '/* active_key:null } */';
  expectProblem(fixture(t, REVOKED, { [SCRIPT]: staleConfig }), /seal\.js must embed active_key:null/);
});

test('the actual HTML tags must enforce CSP, disable spellcheck, and load scripts in order', (t) => {
  const html = readFileSync(join(REPO_ROOT, HTML), 'utf8');
  const csp = /<meta\b[^>]*http-equiv="Content-Security-Policy"[^>]*>/;
  const withoutCsp = html.replace(csp, '');
  assert.match(withoutCsp, /connect-src 'none'/);
  for (const invalid of [
    withoutCsp,
    html.replace(csp, '<!-- $& -->'),
    html.replace(csp, '<noscript>$&</noscript>'),
    html.replace("connect-src 'none';", "connect-src https:; connect-src 'none';"),
    html.replace(csp, '').replace('</head>', `<script></script>${html.match(csp)[0]}</head>`),
  ]) {
    expectProblem(fixture(t, DOC, { [HTML]: invalid }), /index\.html needs CSP connect-src/);
  }
  const plaintext = html.replace('id="plaintext" spellcheck="false"', 'id="plaintext" data-spellcheck="false"');
  expectProblem(fixture(t, DOC, { [HTML]: plaintext }), /#plaintext textarea must set spellcheck/);
  const reversed = html.replace(/(<script src="\.\/vendor-crypto\.js"><\/script>)(\s*)(<script src="\.\/seal\.js"><\/script>)/, '$3$2$1');
  expectProblem(fixture(t, DOC, { [HTML]: reversed }), /must load vendor-crypto\.js before seal\.js/);
  const asyncVendor = html.replace('src="./vendor-crypto.js"', 'src="./vendor-crypto.js" async');
  expectProblem(fixture(t, DOC, { [HTML]: asyncVendor }), /must load vendor-crypto\.js before seal\.js/);
});

test('changed manifests must increment their version', () => {
  assert.deepEqual(checkManifestHistory(DOC, structuredClone(DOC)), []);
  assert.match(checkManifestHistory(DOC, { ...ROTATED, manifest_version: 1 }).join('\n'), /manifest_version must increase/);
});

test('historical keys cannot be deleted, rebound, or resurrected', () => {
  assert.match(checkManifestHistory(DOC, { ...ROTATED, keys: [ROTATED.keys[1]] }).join('\n'), /historical key_id .*must remain/);
  const rebound = { ...DOC, manifest_version: 2, keys: [{ ...RETIRED, key_id: ACTIVE.key_id }] };
  assert.match(checkManifestHistory(DOC, rebound).join('\n'), /historical key_id .*changed recipient/);
  const resurrected = { ...DOC, manifest_version: 3 };
  assert.match(checkManifestHistory(REVOKED, resurrected).join('\n'), /revoked key_id .*must stay revoked/);
});

test('manifest history permits key rotation and emergency revocation', () => {
  assert.deepEqual(checkManifestHistory(DOC, ROTATED), []);
  assert.deepEqual(checkManifestHistory(DOC, REVOKED), []);
});
