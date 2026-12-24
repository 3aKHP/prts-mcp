import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { run, zipMemberPattern } from '../release/common.mjs';

export const requiredChecks = ['pip-command','module','empty-transport','invalid-transport','uvx','pipx','http-parent-exit','management-cli','first-sync-offline-cache','empty-offline','legacy-upgrade','missing-native','uninstall'];
export function parseNativePypiInventory(nativeSums, os) {
  const entries = new Map();
  for (const line of nativeSums.trim().split(/\r?\n/)) {
    const match = /^([0-9a-f]{64})  (.+)$/.exec(line);
    assert(match, `Invalid native SHA256SUMS entry: ${line}`);
    assert(!entries.has(match[2]), `Duplicate native SHA256SUMS entry: ${match[2]}`);
    entries.set(match[2], match[1]);
  }
  const suffix = os === 'win32' ? '.exe' : '';
  const nativeSha256 = entries.get(`bin/prts-mcp-ghcr${suffix}`);
  const managementSha256 = entries.get(`bin/prtsctl${suffix}`);
  const thirdPartySha256 = entries.get('THIRD-PARTY.json');
  assert.match(nativeSha256 ?? '', /^[0-9a-f]{64}$/);
  assert.match(managementSha256 ?? '', /^[0-9a-f]{64}$/);
  assert.match(thirdPartySha256 ?? '', /^[0-9a-f]{64}$/);
  const licenseFiles = Object.fromEntries(
    [...entries.entries()]
      .filter(([name]) => name === 'LICENSE' || name === 'NOTICE' || name.startsWith('licenses/'))
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
  );
  assert(Object.keys(licenseFiles).length > 0, 'Expected native license inventory is required');
  return { nativeSha256, managementSha256, thirdPartySha256, licenseFiles };
}
export function readNativeArchivePypiInventory(archive, os, zipEntries = null) {
  const entries = zipEntries ?? (archive.endsWith('.zip') ? run('unzip', ['-Z1', archive]).trim().split(/\r?\n/) : null);
  const nativeSums = entries
    ? run('unzip', ['-p', archive, zipMemberPattern(entries, 'SHA256SUMS')])
    : run('tar', ['-xOzf', archive, './SHA256SUMS']);
  return parseNativePypiInventory(nativeSums, os);
}
export function verifyPypi(directory, id, version, commit, nativeSha256, managementSha256, expectedLicenseFiles, expectedThirdPartySha256) {
  const receipt = JSON.parse(readFileSync(join(directory,'package.json')));
  const evidence = JSON.parse(readFileSync(join(directory,'pypi-evidence.json')));
  assert.equal(receipt.schema,'prts-mcp-pypi/v1');
  assert.equal(receipt.productVersion,version);assert.equal(receipt.commit,commit);assert.equal(receipt.platform,id);
  assert.equal(receipt.nativeSha256,nativeSha256);assert.equal(receipt.managementSha256,managementSha256);
  assert.match(expectedThirdPartySha256 ?? '', /^[0-9a-f]{64}$/, 'Expected native THIRD-PARTY.json digest is required');
  assert.equal(receipt.thirdPartySha256, expectedThirdPartySha256);
  assert(expectedLicenseFiles && typeof expectedLicenseFiles === 'object' && !Array.isArray(expectedLicenseFiles) && Object.keys(expectedLicenseFiles).length > 0, 'Expected native license inventory is required');
  assert.deepEqual(receipt.licenseFiles, expectedLicenseFiles);
  for(const [key,value] of Object.entries(receipt)) assert.deepEqual(evidence[key],value);
  // Acceptance evidence extends the exact package receipt.
  assert(evidence.native);assert.equal(evidence.arch,id.endsWith('arm64')?'arm64':'x64');
  const checks=[...requiredChecks];
  if(id!=='windows-x64')checks.splice(checks.indexOf('missing-native'),0,'readonly-install');
  assert.deepEqual(evidence.checks,checks);
  assert(!/[\\/]/.test(receipt.filename));
  execFileSync(process.platform==='win32'?'python':'python3', ['tools/pypi/check_wheel.py',join(directory,'wheels',receipt.filename),join(directory,'package.json')], {stdio:'inherit'});
  return receipt;
}
