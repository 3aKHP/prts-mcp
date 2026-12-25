import assert from 'node:assert/strict';
import { basename } from 'node:path';
import { test } from 'node:test';
import { pin, releasePolicy, targets, verifyBundle, verifyVersion, verifyNpmEvidence, verifyDockerEvidence, zipMemberPattern } from './common.mjs';
import { normalizeMsrvVersion, readMsrvVersion, verifyMsrvCoverage } from './collect.mjs';
import {
  DEFAULT_READBACK_DELAYS_MS,
  DockerReadbackError,
  assertValidSha256Digest,
  classifyRegistryError,
  isFloatingDockerTag,
  isValidSha256Digest,
  parseImageInspect,
  parseSingleImageDescriptor,
  publishDocker,
  retryReadback,
  validateIndexDocument,
} from './docker-publication.mjs';

const HEX = c => `sha256:${c.repeat(64)}`;
const DOCKER_MANIFEST_V2 = 'application/vnd.docker.distribution.manifest.v2+json';
const OCI_MANIFEST_V1 = 'application/vnd.oci.image.manifest.v1+json';

test('ZIP metadata lookup handles Windows separators and rejects missing or duplicate identities',()=>{
  assert.equal(zipMemberPattern(['data\\BUNDLE.json'],'data/BUNDLE.json'),'data\\\\BUNDLE.json');
  assert.equal(zipMemberPattern(['data/BUNDLE.json'],'data/BUNDLE.json'),'data/BUNDLE.json');
  assert.throws(()=>zipMemberPattern([],'data/BUNDLE.json'));
  assert.throws(()=>zipMemberPattern(['data/BUNDLE.json','data\\BUNDLE.json'],'data/BUNDLE.json'));
});
test('Cargo product version stays locked',()=>verifyVersion());
test('bundle verification enforces prts-mcp-bundle/v2 archives layout',()=>{
  const valid = {
    schema: 'prts-mcp-bundle/v2',
    layout: 'archives',
    productVersion: '3.3.1-dev.0',
    repo: pin.repo,
    releaseTag: pin.release_tag,
    sourceVersion: pin.source_version,
    assets: pin.assets,
  };
  verifyBundle(valid, '3.3.1-dev.0');
  assert.throws(()=>verifyBundle({ ...valid, schema: 'prts-mcp-bundle/v1' }, '3.3.1-dev.0'));
  assert.throws(()=>verifyBundle({ ...valid, layout: 'extracted' }, '3.3.1-dev.0'));
});
test('candidate releases cannot advance stable channels',()=>{
  const p=releasePolicy('3.0.0-alpha.1','refs/tags/v3.0.0-alpha.1');
  assert.equal(p.npmTag,'next');assert.equal(p.githubLatest,false);assert.deepEqual(p.dockerTags,['3.0.0-alpha.1','next']);
});
test('publication rejects dev, legacy, fork, mismatched tag and premature stable',()=>{
  for(const version of ['3.0.0-dev.0','2.8.2','3.0.0','3.0.0-alpha.01'])assert.throws(()=>releasePolicy(version,`refs/tags/v${version}`));
  assert.throws(()=>releasePolicy('3.0.0-alpha.1','refs/tags/ts/v3.0.0-alpha.1'));
  assert.throws(()=>releasePolicy('3.0.0-alpha.1','refs/tags/v3.0.0-alpha.2'));
  assert.throws(()=>releasePolicy('3.0.0-alpha.1','refs/tags/v3.0.0-alpha.1',{repository:'someone/fork'}));
});
test('stable policy requires explicit M5 enablement',()=>{
  const p=releasePolicy('3.0.0','refs/tags/v3.0.0',{stableEnabled:true});assert.equal(p.npmTag,'latest');assert.equal(p.githubLatest,true);
});
test('same-version npm evidence from different tarballs or CPUs is rejected',()=>{
  const receipt={version:'3.0.0-alpha.1',packages:[{name:'prts-mcp',sha256:'current'}]};
  const evidence={version:receipt.version,packages:receipt.packages,platform:'linux-x64',arch:'x64',native:true,checks:[...Array(17).fill({}),{case:'management-cli',npx:true,globalShim:true,project:true}]};
  verifyNpmEvidence(receipt,evidence,'linux-x64');
  assert.throws(()=>verifyNpmEvidence(receipt,{...evidence,packages:[{name:'prts-mcp',sha256:'previous'}]},'linux-x64'));
  assert.throws(()=>verifyNpmEvidence(receipt,{...evidence,arch:'arm64'},'linux-x64'));
  assert.throws(()=>verifyNpmEvidence(receipt,{...evidence,checks:Array(20).fill({})},'linux-x64'));
  const windows={...evidence,platform:'windows-x64'};
  assert.throws(()=>verifyNpmEvidence(receipt,windows,'windows-x64'));
  verifyNpmEvidence(receipt,{...windows,checks:[...windows.checks,{case:'management-cli-console-cancel',exit:130,cancelled:true}]},'windows-x64');
});
test('self-consistent replacement Docker archive cannot reuse another archive runtime proof',()=>{
  const image={commit:'source',version:'3.0.0-alpha.1',imageId:'image',arch:'amd64'};
  const evidence={...image,platform:'linux-x64',native:true,checks:[...Array(11).fill({}),{case:'management-cli: fixture'}],archiveSha256:'actually-loaded'};
  verifyDockerEvidence(image,evidence,'actually-loaded','linux-x64');
  assert.throws(()=>verifyDockerEvidence(image,evidence,'replacement-with-its-own-sidecar','linux-x64'));
  assert.throws(()=>verifyDockerEvidence(image,{...evidence,commit:'old-source'},'actually-loaded','linux-x64'));
});

test('Docker registry error classifier fails closed on auth, CLI, TLS, transient and unknown errors', () => {
  for (const stderr of [
    'unauthorized: denied: manifest not found',
    'Error response from daemon: pull access denied for ghcr.io/3akhp/prts-mcp, repository does not exist or may require \'docker login\'',
    'permission denied: manifest unknown',
    'unexpected status from HEAD request: 401 Unauthorized',
    'HTTP/1.1 401',
    'HTTP 403 Forbidden: name unknown',
    'ERROR: failed to authorize: failed to fetch oauth token',
  ]) {
    assert.equal(classifyRegistryError({ stderr }).category, 'auth', stderr);
  }

  for (const err of [
    { stderr: 'unknown flag: --raw' },
    { stderr: "docker: 'buildx' is not a docker command." },
    { stderr: 'Usage:  docker [OPTIONS] COMMAND' },
    { stderr: 'Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?' },
    { stderr: 'x509: certificate signed by unknown authority' },
    { stderr: '/bin/sh: docker: command not found' },
    { stderr: 'Error: file not found' },
    { stderr: 'invalid reference format' },
    { stderr: 'HTTP 400 Bad Request' },
    { stderr: 'HTTP/2 400' },
    { code: 'ENOENT', message: 'spawnSync docker ENOENT' },
  ]) {
    assert.equal(classifyRegistryError(err).category, 'cli', JSON.stringify(err));
  }

  for (const err of [
    { stderr: 'read tcp 10.0.0.1:443: read: connection reset by peer' },
    { stderr: 'Client.Timeout exceeded while awaiting headers' },
    { stderr: 'Get "https://ghcr.io/v2/": EOF' },
    { stderr: 'unexpected EOF' },
    { stderr: 'unexpected status from HEAD request: 429 Too Many Requests' },
    { stderr: 'HTTP 500 Internal Server Error' },
    { stderr: '502 Bad Gateway' },
    { stderr: 'unexpected status from GET request: 503 Service Unavailable' },
    { stderr: 'HTTP/2 503' },
    { stderr: 'status code 504: Gateway Timeout' },
    { code: 'ETIMEDOUT', message: 'timed out' },
  ]) {
    assert.equal(classifyRegistryError(err).category, 'transient', JSON.stringify(err));
  }

  for (const stderr of [
    'manifest unknown',
    'name unknown',
    'Error response from daemon: manifest for ghcr.io/3akhp/prts-mcp:3.3.1-linux-x64 not found: manifest unknown',
    'ERROR: ghcr.io/3akhp/prts-mcp:3.3.1: not found',
    'ERROR: ghcr.io/3akhp/prts-mcp@' + HEX('a') + ': not found',
    'unexpected status from HEAD request to https://ghcr.io/v2/3akhp/prts-mcp/manifests/3.3.1: 404 Not Found',
  ]) {
    assert.equal(classifyRegistryError({ stderr }).category, 'absent', stderr);
  }

  for (const err of [
    { stderr: '' },
    { stderr: 'unrecognized registry failure' },
    { stderr: '/usr/local/bin/docker: not found' },
    { stderr: 'error: config.d/credentials: not found' },
    { stderr: 'v1.2/docker: not found' },
    { stderr: 'some arbitrary message not found here' },
  ]) {
    assert.equal(classifyRegistryError(err).category, 'unknown', JSON.stringify(err));
  }
});

test('Docker digest, inspect, floating tag and index validators enforce strict format and structure', () => {
  assert.equal(isValidSha256Digest(HEX('a')), true);
  for (const bad of [
    '',
    'sha256:amd64',
    `sha256:${'A'.repeat(64)}`,
    `sha256:${'a'.repeat(63)}`,
    `sha256:${'a'.repeat(65)}`,
    '<no value>',
    null,
  ]) {
    assert.equal(isValidSha256Digest(bad), false);
    assert.throws(() => assertValidSha256Digest(bad, 'test'), DockerReadbackError);
  }

  for (const badInspect of ['', 'null', '{bad', '[]', '[null]', JSON.stringify([{ Id: 'sha256:short', Architecture: 'amd64', Os: 'linux' }]), JSON.stringify([{ Id: HEX('1'), Architecture: 'amd64' }])]) {
    assert.throws(() => parseImageInspect(badInspect, 'test'), DockerReadbackError);
  }
  const parsed = parseImageInspect(JSON.stringify([{ Id: HEX('1'), Architecture: 'amd64', Os: 'linux' }]), 'test');
  assert.equal(parsed.Id, HEX('1'));

  assert.deepEqual(
    parseSingleImageDescriptor(`${DOCKER_MANIFEST_V2} ${HEX('a')}`, 'ref'),
    { mediaType: DOCKER_MANIFEST_V2, digest: HEX('a') },
  );
  assert.deepEqual(
    parseSingleImageDescriptor(`${OCI_MANIFEST_V1} ${HEX('b')}\n`, 'ref'),
    { mediaType: OCI_MANIFEST_V1, digest: HEX('b') },
  );
  for (const [label, raw, category] of [
    ['oci index', `application/vnd.oci.image.index.v1+json ${HEX('a')}`, 'structural'],
    ['docker manifest list', `application/vnd.docker.distribution.manifest.list.v2+json ${HEX('a')}`, 'structural'],
    ['missing media type', HEX('a'), 'malformed'],
    ['go template missing', `<no value> ${HEX('a')}`, 'malformed'],
    ['invalid digest', `${DOCKER_MANIFEST_V2} sha256:amd64`, 'malformed'],
  ]) {
    assert.throws(
      () => parseSingleImageDescriptor(raw, 'ref'),
      error => error instanceof DockerReadbackError && error.category === category,
      label,
    );
  }

  const stablePolicy = releasePolicy('3.3.1', 'refs/tags/v3.3.1', { stableEnabled: true });
  assert.equal(isFloatingDockerTag('3.3.1', stablePolicy), false);
  assert.equal(isFloatingDockerTag('3', stablePolicy), true);
  assert.equal(isFloatingDockerTag('latest', stablePolicy), true);
  assert.throws(() => isFloatingDockerTag('next', stablePolicy));

  const prereleasePolicy = releasePolicy('3.3.1-rc.1', 'refs/tags/v3.3.1-rc.1');
  assert.equal(isFloatingDockerTag('3.3.1-rc.1', prereleasePolicy), false);
  assert.equal(isFloatingDockerTag('next', prereleasePolicy), true);
  assert.throws(() => isFloatingDockerTag('latest', prereleasePolicy));

  const expected = [
    { os: 'linux', arch: 'amd64', digest: HEX('a') },
    { os: 'linux', arch: 'arm64', digest: HEX('b') },
  ];
  const exact = JSON.stringify({
    manifests: [
      { digest: HEX('b'), platform: { os: 'linux', architecture: 'arm64' } },
      { digest: HEX('a'), platform: { os: 'linux', architecture: 'amd64' } },
    ],
  });
  assert.equal(validateIndexDocument(exact, expected, 'ref').status, 'match');

  const stale = JSON.stringify({
    manifests: [
      { digest: HEX('c'), platform: { os: 'linux', architecture: 'amd64' } },
      { digest: HEX('d'), platform: { os: 'linux', architecture: 'arm64' } },
    ],
  });
  assert.equal(validateIndexDocument(stale, expected, 'ref').status, 'stale');

  for (const [label, payload] of [
    ['empty', ''],
    ['null', 'null'],
    ['bad json', '{'],
    ['missing manifests', '{}'],
    ['missing arch', JSON.stringify({ manifests: [{ digest: HEX('a'), platform: { os: 'linux', architecture: 'amd64' } }] })],
    ['duplicate arch', JSON.stringify({ manifests: [{ digest: HEX('a'), platform: { os: 'linux', architecture: 'amd64' } }, { digest: HEX('b'), platform: { os: 'linux', architecture: 'amd64' } }] })],
    ['swapped arch', JSON.stringify({ manifests: [{ digest: HEX('b'), platform: { os: 'linux', architecture: 'amd64' } }, { digest: HEX('a'), platform: { os: 'linux', architecture: 'arm64' } }] })],
    ['partial swap', JSON.stringify({ manifests: [{ digest: HEX('b'), platform: { os: 'linux', architecture: 'amd64' } }, { digest: HEX('d'), platform: { os: 'linux', architecture: 'arm64' } }] })],
    ['duplicate digest', JSON.stringify({ manifests: [{ digest: HEX('c'), platform: { os: 'linux', architecture: 'amd64' } }, { digest: HEX('c'), platform: { os: 'linux', architecture: 'arm64' } }] })],
    ['invalid digest', JSON.stringify({ manifests: [{ digest: 'sha256:amd64', platform: { os: 'linux', architecture: 'amd64' } }, { digest: HEX('b'), platform: { os: 'linux', architecture: 'arm64' } }] })],
  ]) {
    assert.throws(() => validateIndexDocument(payload, expected, 'ref'), DockerReadbackError, label);
  }
});

test('retryReadback uses default 1/2/4/8s schedule, logs attempts, and stops immediately on non-retryable errors', async () => {
  assert.deepEqual(DEFAULT_READBACK_DELAYS_MS, [1000, 2000, 4000, 8000]);

  const sleeps = [];
  const logs = [];
  let calls = 0;
  const value = await retryReadback({
    operation: 'unit readback',
    ref: 'ghcr.io/3akhp/prts-mcp:3.3.1',
    sleep: async ms => sleeps.push(ms),
    log: line => logs.push(line),
    attemptFn: () => {
      calls++;
      if (calls < 3) throw new DockerReadbackError('absent', 'manifest unknown', { retryable: true });
      return 'ok';
    },
  });
  assert.equal(value, 'ok');
  assert.equal(calls, 3);
  assert.deepEqual(sleeps, [1000, 2000]);
  assert.equal(logs.length, 2);
  assert.match(logs[0], /attempt=1\/5.*category=absent.*waitMs=1000/);

  const exhaustedSleeps = [];
  await assert.rejects(
    () =>
      retryReadback({
        operation: 'unit readback',
        ref: 'ghcr.io/3akhp/prts-mcp:latest',
        sleep: async ms => exhaustedSleeps.push(ms),
        log: () => {},
        attemptFn: () => {
          throw new DockerReadbackError('stale_digest', 'still old', { retryable: true });
        },
      }),
    /exhausted 5\/5 attempts for ghcr\.io\/3akhp\/prts-mcp:latest \[stale_digest\]: still old/,
  );
  assert.deepEqual(exhaustedSleeps, [1000, 2000, 4000, 8000]);

  const hardSleeps = [];
  let hardCalls = 0;
  await assert.rejects(
    () =>
      retryReadback({
        operation: 'unit readback',
        ref: 'ghcr.io/3akhp/prts-mcp:3.3.1',
        sleep: async ms => hardSleeps.push(ms),
        log: () => {},
        attemptFn: () => {
          hardCalls++;
          throw new DockerReadbackError('structural', 'swapped', { retryable: false });
        },
      }),
    /attempt 1\/5 \[structural\]: swapped/,
  );
  assert.equal(hardCalls, 1);
  assert.deepEqual(hardSleeps, []);
});

test('publishDocker exhausts bounded readback retries without replaying push or create, and reuse path skips absent retries', async () => {
  const commit = '0123456789abcdef0123456789abcdef01234567';
  const receipts = {
    'linux-x64-image.json': { commit, image: 'local:linux-x64', imageId: HEX('1') },
    'linux-arm64-image.json': { commit, image: 'local:linux-arm64', imageId: HEX('2') },
  };
  const readJson = filePath => receipts[basename(filePath)];
  const makeError = stderr => Object.assign(new Error(stderr), { stderr });

  // 1. Post-push digest readback exhausts 5 attempts with default [1000, 2000, 4000, 8000] and never replays push.
  {
    const policy = releasePolicy('3.3.1', 'refs/tags/v3.3.1', { stableEnabled: true });
    const calls = [];
    const sleeps = [];
    const run = (cmd, args) => {
      calls.push([cmd, ...args]);
      if (args[0] === 'load' || args[0] === 'tag' || args[0] === 'push') return '';
      if (args[0] === 'image' && args[1] === 'inspect') {
        const isArm = args[2].includes('arm64');
        return JSON.stringify([{ Id: isArm ? HEX('2') : HEX('1'), Architecture: isArm ? 'arm64' : 'amd64', Os: 'linux' }]);
      }
      if (args[0] === 'pull') throw makeError('manifest unknown');
      if (args[0] === 'buildx' && args[2] === 'inspect') throw makeError('manifest unknown');
      throw new Error(`Unexpected command: ${args.join(' ')}`);
    };
    await assert.rejects(
      () => publishDocker({ directory: '/virtual', manifest: { commit }, policy, readJson, run, sleep: async ms => sleeps.push(ms), logInfo: () => {}, logError: () => {} }),
      /post-push digest readback exhausted 5\/5 attempts for ghcr\.io\/3akhp\/prts-mcp:3\.3\.1-linux-x64 \[absent\]/,
    );
    assert.deepEqual(sleeps, [1000, 2000, 4000, 8000]);
    assert.equal(calls.filter(c => c[1] === 'push').length, 1);
    assert.equal(calls.filter(c => c[1] === 'buildx' && c[3] === 'create').length, 0);
  }

  // 2. Reuse path does not retry absent digest readback and performs zero pushes.
  {
    const policy = releasePolicy('3.3.1', 'refs/tags/v3.3.1', { stableEnabled: true });
    const calls = [];
    const sleeps = [];
    const run = (cmd, args) => {
      calls.push([cmd, ...args]);
      if (args[0] === 'load' || args[0] === 'pull') return '';
      if (args[0] === 'image' && args[1] === 'inspect') {
        const isArm = args[2].includes('arm64');
        return JSON.stringify([{ Id: isArm ? HEX('2') : HEX('1'), Architecture: isArm ? 'arm64' : 'amd64', Os: 'linux' }]);
      }
      if (args[0] === 'buildx' && args[2] === 'inspect') throw makeError('manifest unknown');
      throw new Error(`Unexpected command: ${args.join(' ')}`);
    };
    await assert.rejects(
      () => publishDocker({ directory: '/virtual', manifest: { commit }, policy, readJson, run, sleep: async ms => sleeps.push(ms), logInfo: () => {}, logError: () => {} }),
      /Failed to read remote manifest digest for ghcr\.io\/3akhp\/prts-mcp:3\.3\.1-linux-x64/,
    );
    assert.deepEqual(sleeps, []);
    assert.equal(calls.filter(c => c[1] === 'push').length, 0);
    assert.equal(calls.filter(c => c[1] === 'buildx' && c[3] === 'inspect').length, 1);
  }

  // 3. Stable floating tag '3' remains stale until exhausted; single create for '3', never advances 'latest'.
  {
    const policy = releasePolicy('3.3.1', 'refs/tags/v3.3.1', { stableEnabled: true });
    const calls = [];
    const sleeps = [];
    const created = new Set();
    const run = (cmd, args) => {
      calls.push([cmd, ...args]);
      if (args[0] === 'load' || args[0] === 'tag' || args[0] === 'push') return '';
      if (args[0] === 'pull') {
        if (args[3].includes('@sha256:')) return '';
        throw makeError('manifest unknown');
      }
      if (args[0] === 'image' && args[1] === 'inspect') {
        const ref = args[2];
        const isArm = ref.includes('arm64') || ref.endsWith(HEX('b'));
        const digestRef = ref.includes('@sha256:') ? [ref] : undefined;
        return JSON.stringify([{ Id: isArm ? HEX('2') : HEX('1'), Architecture: isArm ? 'arm64' : 'amd64', Os: 'linux', ...(digestRef ? { RepoDigests: digestRef } : {}) }]);
      }
      if (args[0] === 'buildx' && args[2] === 'inspect' && args.includes('--format')) {
        return `${DOCKER_MANIFEST_V2} ${args[3].includes('arm64') ? HEX('b') : HEX('a')}`;
      }
      if (args[0] === 'buildx' && args[2] === 'create') {
        created.add(args[4]);
        return '';
      }
      if (args[0] === 'buildx' && args[2] === 'inspect' && args.includes('--raw')) {
        const ref = args[3];
        if (ref.endsWith(':3.3.1')) {
          if (!created.has(ref)) throw makeError(`ERROR: ${ref}: not found`);
          return JSON.stringify({ manifests: [{ digest: HEX('a'), platform: { os: 'linux', architecture: 'amd64' } }, { digest: HEX('b'), platform: { os: 'linux', architecture: 'arm64' } }] });
        }
        return JSON.stringify({ manifests: [{ digest: HEX('c'), platform: { os: 'linux', architecture: 'amd64' } }, { digest: HEX('d'), platform: { os: 'linux', architecture: 'arm64' } }] });
      }
      throw new Error(`Unexpected command: ${args.join(' ')}`);
    };
    await assert.rejects(
      () => publishDocker({ directory: '/virtual', manifest: { commit }, policy, readJson, run, sleep: async ms => sleeps.push(ms), logInfo: () => {}, logError: () => {} }),
      /floating tag index readback exhausted 5\/5 attempts for ghcr\.io\/3akhp\/prts-mcp:3 \[stale_digest\]/,
    );
    assert.deepEqual(sleeps, [1000, 2000, 4000, 8000]);
    const creates = calls.filter(c => c[1] === 'buildx' && c[3] === 'create').map(c => c[5]);
    assert.deepEqual(creates, ['ghcr.io/3akhp/prts-mcp:3.3.1', 'ghcr.io/3akhp/prts-mcp:3']);
  }
});

test('MSRV version normalization and OS-family representative coverage enforce honest provenance', () => {
  assert.equal(normalizeMsrvVersion('1.89'), '1.89.0');
  assert.equal(normalizeMsrvVersion('1.89.0'), '1.89.0');
  for (const invalid of ['', '1', '1.89.0.1', 'abc', null, undefined]) {
    assert.throws(() => normalizeMsrvVersion(invalid), `expected failure for ${JSON.stringify(invalid)}`);
  }

  const msrv = readMsrvVersion();
  assert.match(msrv, /^\d+\.\d+\.\d+$/);

  // Repo targets.json must cover every OS family and both architectures with at least one representative.
  const representatives = Object.entries(targets).filter(([, cfg]) => cfg.msrvCheck);
  assert.deepEqual(
    representatives.map(([id]) => id).sort(),
    ['darwin-arm64', 'linux-x64', 'windows-x64'],
  );
  assert.deepEqual(
    new Set(representatives.map(([, cfg]) => cfg.os)),
    new Set(Object.values(targets).map(cfg => cfg.os)),
  );
  assert.deepEqual(
    new Set(representatives.map(([, cfg]) => cfg.arch)),
    new Set(Object.values(targets).map(cfg => cfg.arch)),
  );

  const makeValidBuilds = () => new Map(Object.entries(targets).map(([id, cfg]) => [
    id,
    cfg.msrvCheck
      ? { platform: id, minimumRustChecked: msrv, msrvCoveredBy: null }
      : { platform: id, minimumRustChecked: null, msrvCoveredBy: cfg.msrvCoveredBy },
  ]));

  const passed = verifyMsrvCoverage(makeValidBuilds(), targets, msrv);
  assert.equal(passed.msrv, msrv);
  assert.deepEqual(passed.verifiedRepresentatives.sort(), ['darwin-arm64', 'linux-x64', 'windows-x64']);

  // Representative platform missing MSRV check (null) must fail.
  {
    const builds = makeValidBuilds();
    builds.set('linux-x64', { platform: 'linux-x64', minimumRustChecked: null, msrvCoveredBy: null });
    assert.throws(() => verifyMsrvCoverage(builds, targets, msrv), /linux-x64.*must verify MSRV/);
  }

  // Representative platform checking wrong MSRV version must fail.
  {
    const builds = makeValidBuilds();
    builds.set('windows-x64', { platform: 'windows-x64', minimumRustChecked: '1.88.0', msrvCoveredBy: null });
    assert.throws(() => verifyMsrvCoverage(builds, targets, msrv), /windows-x64.*must verify MSRV/);
  }

  // Representative platform with non-null msrvCoveredBy must fail.
  {
    const builds = makeValidBuilds();
    builds.set('darwin-arm64', { platform: 'darwin-arm64', minimumRustChecked: msrv, msrvCoveredBy: 'linux-x64' });
    assert.throws(() => verifyMsrvCoverage(builds, targets, msrv), /darwin-arm64.*msrvCoveredBy: null/);
  }

  // Non-representative platform claiming wrong msrvCoveredBy must fail.
  {
    const builds = makeValidBuilds();
    builds.set('darwin-x64', { platform: 'darwin-x64', minimumRustChecked: null, msrvCoveredBy: 'linux-x64' });
    assert.throws(() => verifyMsrvCoverage(builds, targets, msrv), /darwin-x64.*msrvCoveredBy must match/);
  }

  // Non-representative platform falsely claiming direct MSRV check instead of null must fail.
  {
    const builds = makeValidBuilds();
    builds.set('linux-arm64', { platform: 'linux-arm64', minimumRustChecked: msrv, msrvCoveredBy: 'linux-x64' });
    assert.throws(() => verifyMsrvCoverage(builds, targets, msrv), /linux-arm64.*minimumRustChecked: null/);
  }

  // Missing representative platform in snapshot must fail.
  {
    const builds = makeValidBuilds();
    builds.delete('darwin-arm64');
    assert.throws(() => verifyMsrvCoverage(builds, targets, msrv), /Missing BUILD\.json for platform darwin-arm64/);
  }

  // Cross-OS delegation in target configuration must fail.
  {
    const badTargets = {
      ...targets,
      'darwin-x64': { ...targets['darwin-x64'], msrvCoveredBy: 'linux-x64' },
    };
    const builds = makeValidBuilds();
    builds.set('darwin-x64', { platform: 'darwin-x64', minimumRustChecked: null, msrvCoveredBy: 'linux-x64' });
    assert.throws(() => verifyMsrvCoverage(builds, badTargets, msrv), /across OS families/);
  }

  // Transitive delegation to an unchecked platform must fail.
  {
    const chainedTargets = {
      'linux-x64': { os: 'linux', arch: 'x64', msrvCheck: true },
      'linux-arm64': { os: 'linux', arch: 'arm64', msrvCheck: false, msrvCoveredBy: 'linux-x64' },
      'linux-riscv64': { os: 'linux', arch: 'riscv64', msrvCheck: false, msrvCoveredBy: 'linux-arm64' },
    };
    const builds = new Map([
      ['linux-x64', { minimumRustChecked: msrv, msrvCoveredBy: null }],
      ['linux-arm64', { minimumRustChecked: null, msrvCoveredBy: 'linux-x64' }],
      ['linux-riscv64', { minimumRustChecked: null, msrvCoveredBy: 'linux-arm64' }],
    ]);
    assert.throws(() => verifyMsrvCoverage(builds, chainedTargets, msrv), /must have msrvCheck: true/);
  }

  // Missing target.os must fail rather than matching undefined === undefined.
  {
    const missingOsTargets = {
      'linux-x64': { arch: 'x64', msrvCheck: true },
      'linux-arm64': { arch: 'arm64', msrvCheck: false, msrvCoveredBy: 'linux-x64' },
    };
    const builds = new Map([
      ['linux-x64', { minimumRustChecked: msrv, msrvCoveredBy: null }],
      ['linux-arm64', { minimumRustChecked: null, msrvCoveredBy: 'linux-x64' }],
    ]);
    assert.throws(() => verifyMsrvCoverage(builds, missingOsTargets, msrv), /must declare non-empty os/);
  }
});
