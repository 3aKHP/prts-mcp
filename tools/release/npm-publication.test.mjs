import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  DEFAULT_POLL_BACKOFF_MS,
  DEFAULT_POLL_TIMEOUT_MS,
  DEFAULT_REQUEST_TIMEOUT_MS,
  RECEIPT_SCHEMA,
  REGISTRY_ORIGIN,
  assertPublishedTags,
  dependencyWaves,
  fetchRegistryJson,
  pollDelayMs,
  publishNpm,
  waitForPublishedPackage,
} from './npm-publication.mjs';

const STANDARD_NAMES = [
  '@3akhp/prts-mcp-linux-x64',
  '@3akhp/prts-mcp-linux-arm64',
  '@3akhp/prts-mcp-windows-x64',
  '@3akhp/prts-mcp-darwin-arm64',
  '@3akhp/prts-mcp-darwin-x64',
  '@3akhp/prts-mcp-data',
  '@3akhp/prts-mcp-runtime',
  'prts-mcp',
  'prts-mcp-ts',
];

function makePackages(version = '3.3.1-rc.1', names = STANDARD_NAMES) {
  return names.map((name, i) => ({
    name,
    version,
    filename: `pkg-${i}.tgz`,
    sha256: String(i).repeat(64).slice(0, 64),
    integrity: `sha512-integrity-${i}`,
  }));
}

function makePolicy(version = '3.3.1-rc.1') {
  const prerelease = version.includes('-');
  return {
    version,
    tag: `v${version}`,
    prerelease,
    npmTag: prerelease ? 'next' : 'latest',
  };
}

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

test('dependencyWaves groups internal dependencies in wave 1 with runtime last, entries in wave 2, and rejects unknown packages', () => {
  const reordered = [
    '@3akhp/prts-mcp-runtime',
    '@3akhp/prts-mcp-linux-x64',
    'prts-mcp',
    '@3akhp/prts-mcp-linux-arm64',
    '@3akhp/prts-mcp-windows-x64',
    '@3akhp/prts-mcp-darwin-arm64',
    '@3akhp/prts-mcp-darwin-x64',
    '@3akhp/prts-mcp-data',
    'prts-mcp-ts',
  ];
  const waves = dependencyWaves(makePackages('3.3.1', reordered));
  assert.equal(waves.length, 2);
  assert.equal(waves[0].name, 'dependencies');
  assert.deepEqual(
    waves[0].packages.map(p => p.name),
    [
      '@3akhp/prts-mcp-linux-x64',
      '@3akhp/prts-mcp-linux-arm64',
      '@3akhp/prts-mcp-windows-x64',
      '@3akhp/prts-mcp-darwin-arm64',
      '@3akhp/prts-mcp-darwin-x64',
      '@3akhp/prts-mcp-data',
      '@3akhp/prts-mcp-runtime',
    ],
  );
  assert.equal(waves[1].name, 'entries');
  assert.deepEqual(waves[1].packages.map(p => p.name), ['prts-mcp', 'prts-mcp-ts']);

  const entriesOnly = dependencyWaves(makePackages('3.3.1', ['prts-mcp']));
  assert.equal(entriesOnly.length, 1);
  assert.equal(entriesOnly[0].name, 'entries');

  assert.throws(
    () => dependencyWaves(makePackages('3.3.1', [...STANDARD_NAMES, '@other/unknown-pkg'])),
    /Unexpected npm package in release snapshot: @other\/unknown-pkg/,
  );
});

test('pollDelayMs follows bounded backoff curve and clamps to tail delay', () => {
  assert.deepEqual(DEFAULT_POLL_BACKOFF_MS, [2000, 4000, 8000, 10_000]);
  assert.equal(DEFAULT_POLL_TIMEOUT_MS, 1_800_000);
  assert.equal(DEFAULT_REQUEST_TIMEOUT_MS, 30_000);
  assert.deepEqual(
    [1, 2, 3, 4, 5, 6].map(attempt => pollDelayMs(attempt)),
    [2000, 4000, 8000, 10_000, 10_000, 10_000],
  );
  assert.deepEqual(
    [1, 2, 3].map(attempt => pollDelayMs(attempt, [500, 1500])),
    [500, 1500, 1500],
  );
});

test('fetchRegistryJson uses no-store, returns undefined on 404, throws on non-OK, and respects external AbortSignal', async () => {
  const seen = [];
  const fetchImpl = async (url, init) => {
    seen.push({ url, cache: init.cache, aborted: init.signal.aborted });
    if (url.endsWith('/ok')) return jsonResponse({ ok: true });
    if (url.endsWith('/missing')) return jsonResponse({}, 404);
    return jsonResponse({}, 503);
  };

  assert.deepEqual(await fetchRegistryJson(`${REGISTRY_ORIGIN}/ok`, { fetchImpl }), { ok: true });
  assert.equal(await fetchRegistryJson(`${REGISTRY_ORIGIN}/missing`, { fetchImpl }), undefined);
  await assert.rejects(
    () => fetchRegistryJson(`${REGISTRY_ORIGIN}/fail`, { fetchImpl }),
    /Registry returned 503/,
  );
  assert(seen.every(item => item.cache === 'no-store'));

  const controller = new AbortController();
  controller.abort(new Error('wave cancelled'));
  await assert.rejects(
    () => fetchRegistryJson(`${REGISTRY_ORIGIN}/ok`, { fetchImpl, signal: controller.signal }),
    /wave cancelled/,
  );
});

test('waitForPublishedPackage latches version visibility and stops re-querying version endpoint while polling dist-tags', async () => {
  const pkg = makePackages('3.3.1-rc.1', ['@3akhp/prts-mcp-linux-x64'])[0];
  const policy = makePolicy('3.3.1-rc.1');
  let clock = 10_000;
  let versionCalls = 0;
  let tagCalls = 0;
  const sleeps = [];

  const fetchImpl = async url => {
    const path = decodeURIComponent(new URL(url).pathname).slice(1);
    if (path === `${pkg.name}/${pkg.version}`) {
      versionCalls += 1;
      clock += 50;
      return jsonResponse({ dist: { integrity: pkg.integrity } });
    }
    if (path === `-/package/${pkg.name}/dist-tags`) {
      tagCalls += 1;
      clock += 30;
      return jsonResponse({
        latest: '3.3.0',
        next: tagCalls >= 3 ? pkg.version : '3.3.0-rc.9',
      });
    }
    throw new Error(`Unexpected URL: ${url}`);
  };

  const result = await waitForPublishedPackage({
    pkg,
    policy,
    fetchImpl,
    now: () => clock,
    sleep: async ms => {
      sleeps.push(ms);
      clock += ms;
    },
    publishedAtMs: 9_000,
  });

  assert.equal(versionCalls, 1);
  assert.equal(tagCalls, 3);
  assert.deepEqual(sleeps, [2000, 4000]);
  assert.equal(result.pollAttempts, 3);
  assert.equal(result.versionVisibleMs, 50);
  assert.equal(result.tagVisibleMs, 6140);
  assert.equal(result.totalPollMs, 6140);
  assert.equal(result.sincePublishVisibleMs, 7140);
  assert.equal(result.tags.next, pkg.version);
});

test('waitForPublishedPackage clamps backoff sleep to remaining deadline and reports stage diagnostics on timeout', async () => {
  const pkg = makePackages('3.3.1-rc.1', ['@3akhp/prts-mcp-data'])[0];
  const policy = makePolicy('3.3.1-rc.1');

  // Case 1: version never becomes visible -> sleep clamped at deadline, stage=version.
  {
    let clock = 0;
    const sleeps = [];
    await assert.rejects(
      () =>
        waitForPublishedPackage({
          pkg,
          policy,
          timeoutMs: 5000,
          backoffMs: [2000, 4000, 8000],
          now: () => clock,
          sleep: async ms => {
            sleeps.push(ms);
            clock += ms;
          },
          fetchImpl: async () => jsonResponse({}, 404),
        }),
      error => {
        assert.match(error.message, /within thirty minutes/);
        assert.match(error.message, /stage=version/);
        assert.match(error.message, /attempts=3/);
        assert.match(error.message, /timeoutMs=5000/);
        assert.match(error.message, /versionVisible=false/);
        assert.match(error.message, /lastObservedTag=none/);
        return true;
      },
    );
    assert.deepEqual(sleeps, [2000, 3000]);
  }

  // Case 2: version visible immediately, candidate tag stays stale -> stage=candidate tag.
  {
    let clock = 0;
    let versionCalls = 0;
    const sleeps = [];
    await assert.rejects(
      () =>
        waitForPublishedPackage({
          pkg,
          policy,
          timeoutMs: 7000,
          backoffMs: [2000, 4000, 8000],
          now: () => clock,
          sleep: async ms => {
            sleeps.push(ms);
            clock += ms;
          },
          fetchImpl: async url => {
            if (url.includes('/-/package/')) {
              return jsonResponse({ next: '3.3.0-rc.1', latest: '3.3.0' });
            }
            versionCalls += 1;
            return jsonResponse({ dist: { integrity: pkg.integrity } });
          },
        }),
      error => {
        assert.match(error.message, /within thirty minutes/);
        assert.match(error.message, /stage=candidate tag/);
        assert.match(error.message, /attempts=4/);
        assert.match(error.message, /timeoutMs=7000/);
        assert.match(error.message, /versionVisible=true/);
        assert.match(error.message, /lastObservedTag=3\.3\.0-rc\.1/);
        return true;
      },
    );
    assert.equal(versionCalls, 1);
    assert.deepEqual(sleeps, [2000, 4000, 1000]);
  }

  // Case 3: jumping clock mock (like publication.test.mjs) finishes first check and times out without sleeping.
  {
    let clock = 0;
    const sleeps = [];
    await assert.rejects(
      () =>
        waitForPublishedPackage({
          pkg,
          policy,
          now: () => (clock += 1_800_001),
          sleep: async ms => {
            sleeps.push(ms);
          },
          fetchImpl: async () => jsonResponse({}, 404),
        }),
      error => {
        assert.match(error.message, /within thirty minutes/);
        assert.match(error.message, /attempts=1/);
        return true;
      },
    );
    assert.deepEqual(sleeps, []);
  }
});

test('assertPublishedTags protects prerelease initial latest and existing tags for both prerelease and stable releases', () => {
  const logs = [];
  const logInfo = msg => logs.push(msg);
  const prerelease = makePolicy('3.3.1-rc.1');
  const stable = makePolicy('3.3.1');
  const runtimePkg = makePackages('3.3.1-rc.1', ['@3akhp/prts-mcp-runtime'])[0];
  const tsPkg = makePackages('3.3.1-rc.1', ['prts-mcp-ts'])[0];

  // Prerelease initial registration preserves latest on non-prts-mcp-ts packages.
  const firstReg = assertPublishedTags({
    pkg: runtimePkg,
    policy: prerelease,
    meta: { versions: {}, 'dist-tags': {} },
    tags: { latest: runtimePkg.version, next: runtimePkg.version },
    logInfo,
  });
  assert.equal(firstReg.initialLatestPreserved, true);
  assert.deepEqual(logs, [`NPM_INITIAL_LATEST_PRESERVED: ${runtimePkg.name}@${runtimePkg.version}`]);

  // Prerelease initial registration rejects unexpected latest on prts-mcp-ts.
  assert.throws(
    () =>
      assertPublishedTags({
        pkg: tsPkg,
        policy: prerelease,
        meta: { versions: {}, 'dist-tags': {} },
        tags: { latest: tsPkg.version, next: tsPkg.version },
        logInfo,
      }),
    /Unexpected initial latest tag/,
  );

  // Prerelease rejects tampering with existing latest or LTS tags.
  assert.throws(
    () =>
      assertPublishedTags({
        pkg: tsPkg,
        policy: prerelease,
        meta: { versions: {}, 'dist-tags': { latest: '3.3.0', 'lts-2.8': '2.8.1' } },
        tags: { latest: '3.3.0', 'lts-2.8': '3.3.1-rc.1', next: tsPkg.version },
        logInfo,
      }),
    /prts-mcp-ts existing lts-2\.8 tag changed/,
  );

  // Stable release updates latest and preserves existing next and LTS tags.
  const stablePkg = makePackages('3.3.1', ['prts-mcp'])[0];
  assertPublishedTags({
    pkg: stablePkg,
    policy: stable,
    meta: { versions: {}, 'dist-tags': { latest: '3.3.0', next: '3.3.1-rc.1', 'lts-2.8': '2.8.1' } },
    tags: { latest: '3.3.1', next: '3.3.1-rc.1', 'lts-2.8': '2.8.1' },
    logInfo,
  });
  assert.throws(
    () =>
      assertPublishedTags({
        pkg: stablePkg,
        policy: stable,
        meta: { versions: {}, 'dist-tags': { latest: '3.3.0', next: '3.3.1-rc.1' } },
        tags: { latest: '3.3.1', next: '3.3.1' },
        logInfo,
      }),
    /prts-mcp existing next tag changed/,
  );
});

test('publishNpm aborts sibling waits on wave 1 failure, skips wave 2, and writes failed receipt', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'prts-npm-pub-fail-'));
  try {
    const version = '3.3.1-rc.1';
    const packages = makePackages(version);
    const manifest = { commit: 'deadbeef', packages };
    const policy = makePolicy(version);
    const commands = [];
    const logs = [];
    const abortedPackages = new Set();
    const receiptPath = join(dir, 'artifacts/npm-publication.json');

    const pkgByName = new Map(packages.map(p => [p.name, p]));
    const failingPkg = '@3akhp/prts-mcp-linux-x64';
    const fastPkg = '@3akhp/prts-mcp-data';
    let fastVisible = false;
    let sleepingSiblings = 0;
    let releaseFailure;
    const readyToFail = new Promise(resolve => {
      releaseFailure = resolve;
    });
    const maybeFail = () => {
      if (fastVisible && sleepingSiblings >= 1) releaseFailure();
    };

    const fetchImpl = async (url, init) => {
      const path = decodeURIComponent(new URL(url).pathname).slice(1);
      if (!path.startsWith('-/package/') && !path.includes(`/${version}`)) {
        assert.notEqual(path, 'prts-mcp', 'Wave 2 must not be preflighted after Wave 1 failure');
        assert.notEqual(path, 'prts-mcp-ts', 'Wave 2 must not be preflighted after Wave 1 failure');
        return jsonResponse({}, 404);
      }
      if (path === `${failingPkg}/${version}`) {
        await readyToFail;
        return jsonResponse({}, 500);
      }
      if (path === `${fastPkg}/${version}`) {
        return jsonResponse({ dist: { integrity: pkgByName.get(fastPkg).integrity } });
      }
      if (path === `-/package/${fastPkg}/dist-tags`) {
        return jsonResponse({ latest: version, next: version });
      }
      // All other Wave 1 packages stay pending (404) until aborted.
      if (init.signal.aborted) {
        throw init.signal.reason;
      }
      return jsonResponse({}, 404);
    };

    const sleep = (ms, signal) =>
      new Promise((resolve, reject) => {
        if (signal?.aborted) return reject(signal.reason);
        sleepingSiblings += 1;
        maybeFail();
        signal?.addEventListener(
          'abort',
          () => {
            abortedPackages.add(sleepingSiblings);
            reject(signal.reason);
          },
          { once: true },
        );
      });

    await assert.rejects(
      () =>
        publishNpm({
          directory: dir,
          manifest,
          policy,
          run: (cmd, args) => commands.push({ cmd, args }),
          sha: file => {
            const pkg = packages.find(p => file.endsWith(p.filename));
            return pkg.sha256;
          },
          receiptPath,
          fetchImpl,
          sleep,
          logInfo: msg => {
            logs.push(msg);
            if (msg.startsWith('NPM_PACKAGE_VISIBLE:') && msg.includes(fastPkg)) {
              fastVisible = true;
              maybeFail();
            }
          },
        }),
      /Registry returned 500/,
    );

    // Only Wave 1 (7 packages) published; Wave 2 never touched.
    assert.equal(commands.length, 7);
    assert(commands.every(c => c.args[0] === 'publish'));
    assert(abortedPackages.size > 0, 'Pending sibling sleeps must be aborted immediately');

    const receipt = JSON.parse(readFileSync(receiptPath, 'utf8'));
    assert.equal(receipt.schema, RECEIPT_SCHEMA);
    assert.equal(receipt.status, 'failed');
    assert.match(receipt.error, /Registry returned 500/);
    assert.equal(receipt.waves.length, 1);
    assert.equal(receipt.waves[0].name, 'dependencies');
    assert.equal(receipt.waves[0].status, 'failed');
    assert.equal(receipt.packages.length, 7);
    assert.equal(receipt.packages.find(p => p.name === failingPkg).status, 'failed');
    assert.equal(receipt.packages.find(p => p.name === fastPkg).status, 'visible');
    assert(receipt.packages.some(p => p.status === 'aborted'));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('publishNpm supports partial idempotent recovery with tag repair and aborts with zero writes on integrity conflict', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'prts-npm-pub-idempotent-'));
  try {
    const version = '3.3.1-rc.1';
    const packages = makePackages(version);
    const manifest = { commit: 'abc1234', packages };
    const policy = makePolicy(version);

    // Sub-case A: integrity conflict on @3akhp/prts-mcp-runtime (last item in Wave 1) -> zero writes.
    {
      const commands = [];
      const receiptPath = join(dir, 'conflict-receipt.json');
      await assert.rejects(
        () =>
          publishNpm({
            directory: dir,
            manifest,
            policy,
            run: (cmd, args) => commands.push({ cmd, args }),
            sha: file => packages.find(p => file.endsWith(p.filename)).sha256,
            receiptPath,
            fetchImpl: async url => {
              const path = decodeURIComponent(new URL(url).pathname).slice(1);
              if (path === '@3akhp/prts-mcp-runtime') {
                return jsonResponse({
                  versions: { [version]: { dist: { integrity: 'sha512-different-bytes' } } },
                  'dist-tags': { latest: '3.3.0' },
                });
              }
              return jsonResponse({}, 404);
            },
            logInfo: () => {},
          }),
        /A published version cannot be overwritten with different bytes/,
      );
      assert.deepEqual(commands, []);
      const receipt = JSON.parse(readFileSync(receiptPath, 'utf8'));
      assert.equal(receipt.status, 'failed');
      assert.match(receipt.error, /cannot be overwritten/);
    }

    // Sub-case B: partial recovery (1 already verified + tagged, 1 existing needing tag repair, rest fresh).
    {
      const commands = [];
      const logs = [];
      const receiptPath = join(dir, 'recovery-receipt.json');
      const existingDone = '@3akhp/prts-mcp-linux-x64';
      const existingRepair = '@3akhp/prts-mcp-linux-arm64';
      const published = new Set([existingDone, existingRepair]);
      const tagged = new Set([existingDone]);
      const pkgByName = new Map(packages.map(p => [p.name, p]));

      const receipt = await publishNpm({
        directory: dir,
        manifest,
        policy,
        run: (cmd, args) => {
          commands.push({ cmd, args });
          if (args[0] === 'publish') {
            const pkg = packages.find(p => args[1].endsWith(p.filename));
            published.add(pkg.name);
            tagged.add(pkg.name);
          } else if (args[0] === 'dist-tag' && args[1] === 'add') {
            const name = args[2].slice(0, args[2].lastIndexOf('@'));
            tagged.add(name);
          }
        },
        sha: file => packages.find(p => file.endsWith(p.filename)).sha256,
        receiptPath,
        fetchImpl: async url => {
          const path = decodeURIComponent(new URL(url).pathname).slice(1);
          if (path.startsWith('-/package/')) {
            const name = path.slice('-/package/'.length, -'/dist-tags'.length);
            const tags = { latest: '3.3.0' };
            if (tagged.has(name)) tags.next = version;
            return jsonResponse(tags);
          }
          if (path.endsWith(`/${version}`)) {
            const name = path.slice(0, -(version.length + 1));
            if (!published.has(name)) return jsonResponse({}, 404);
            return jsonResponse({ dist: { integrity: pkgByName.get(name).integrity } });
          }
          const pkg = pkgByName.get(path);
          if (!pkg) throw new Error(`Unexpected path: ${path}`);
          if (published.has(pkg.name)) {
            return jsonResponse({
              versions: { [version]: { dist: { integrity: pkg.integrity } } },
              'dist-tags': { latest: '3.3.0', ...(tagged.has(pkg.name) ? { next: version } : {}) },
            });
          }
          return jsonResponse({ versions: {}, 'dist-tags': { latest: '3.3.0' } });
        },
        logInfo: msg => logs.push(msg),
      });

      const publishCalls = commands.filter(c => c.args[0] === 'publish');
      const repairCalls = commands.filter(c => c.args[0] === 'dist-tag');
      assert.equal(publishCalls.length, 7);
      assert.deepEqual(repairCalls.map(c => c.args), [['dist-tag', 'add', `${existingRepair}@${version}`, 'next']]);
      assert(logs.includes(`NPM_EXISTING_VERIFIED: ${existingDone}@${version}`));
      assert(logs.includes(`NPM_EXISTING_VERIFIED: ${existingRepair}@${version}`));

      const persisted = JSON.parse(readFileSync(receiptPath, 'utf8'));
      assert.deepEqual(persisted, receipt);
      assert.equal(receipt.status, 'passed');
      assert.equal(receipt.packages.find(p => p.name === existingDone).reusedExisting, true);
      assert.equal(receipt.packages.find(p => p.name === existingDone).tagRepaired, false);
      assert.equal(receipt.packages.find(p => p.name === existingRepair).reusedExisting, true);
      assert.equal(receipt.packages.find(p => p.name === existingRepair).tagRepaired, true);
      assert.equal(receipt.packages.find(p => p.name === 'prts-mcp').reusedExisting, false);
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('publishNpm emits structured logs and complete schema receipt across both waves', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'prts-npm-pub-success-'));
  try {
    const version = '3.3.1';
    const packages = makePackages(version);
    const manifest = { commit: '0123456789abcdef', packages };
    const policy = makePolicy(version);
    const receiptPath = join(dir, 'artifacts/npm-publication.json');
    const logs = [];
    const published = new Set();
    const pollCounts = new Map();
    const pkgByName = new Map(packages.map(p => [p.name, p]));
    let clock = 1_700_000_000_000;

    const receipt = await publishNpm({
      directory: dir,
      manifest,
      policy,
      run: (_cmd, args) => {
        clock += 100;
        const pkg = packages.find(p => args[1].endsWith(p.filename));
        published.add(pkg.name);
      },
      sha: file => packages.find(p => file.endsWith(p.filename)).sha256,
      receiptPath,
      now: () => clock,
      sleep: async ms => {
        clock += ms;
      },
      fetchImpl: async url => {
        const path = decodeURIComponent(new URL(url).pathname).slice(1);
        if (path.startsWith('-/package/')) {
          const name = path.slice('-/package/'.length, -'/dist-tags'.length);
          const count = (pollCounts.get(name) || 0) + 1;
          pollCounts.set(name, count);
          if (name === '@3akhp/prts-mcp-runtime' && count === 1) {
            return jsonResponse({ latest: '3.3.0', next: '3.3.1-rc.1' });
          }
          return jsonResponse({ latest: version, next: '3.3.1-rc.1' });
        }
        if (path.endsWith(`/${version}`)) {
          const name = path.slice(0, -(version.length + 1));
          if (!published.has(name)) return jsonResponse({}, 404);
          return jsonResponse({ dist: { integrity: pkgByName.get(name).integrity } });
        }
        return jsonResponse({ versions: {}, 'dist-tags': { latest: '3.3.0', next: '3.3.1-rc.1' } });
      },
      logInfo: msg => logs.push(msg),
    });

    assert.equal(receipt.schema, RECEIPT_SCHEMA);
    assert.equal(receipt.status, 'passed');
    assert.equal(receipt.version, version);
    assert.equal(receipt.commit, manifest.commit);
    assert.equal(receipt.npmTag, 'latest');
    assert.equal(receipt.prerelease, false);
    assert.equal(receipt.registry, REGISTRY_ORIGIN);
    assert.equal(receipt.waves.length, 2);
    assert.equal(receipt.waves[0].name, 'dependencies');
    assert.equal(receipt.waves[0].packageCount, 7);
    assert.equal(receipt.waves[0].slowest.name, '@3akhp/prts-mcp-runtime');
    assert.equal(receipt.waves[1].name, 'entries');
    assert.equal(receipt.waves[1].packageCount, 2);
    assert.equal(receipt.packages.length, 9);
    for (const pkgReport of receipt.packages) {
      assert.equal(pkgReport.status, 'visible');
      assert.equal(typeof pkgReport.publishMs, 'number');
      assert.equal(typeof pkgReport.versionVisibleMs, 'number');
      assert.equal(typeof pkgReport.tagVisibleMs, 'number');
      assert.equal(typeof pkgReport.totalPollMs, 'number');
      assert.equal(typeof pkgReport.sincePublishVisibleMs, 'number');
      assert(pkgReport.pollAttempts >= 1);
      assert.equal(pkgReport.reusedExisting, false);
      assert.equal(pkgReport.tagRepaired, false);
    }

    assert.equal(logs.filter(l => l.startsWith('NPM_WAVE_START:')).length, 2);
    assert.equal(logs.filter(l => l.startsWith('NPM_PACKAGE_PUBLISHED:')).length, 9);
    assert.equal(logs.filter(l => l.startsWith('NPM_PACKAGE_VISIBLE:')).length, 9);
    assert.equal(logs.filter(l => l.startsWith('NPM_WAVE_DONE:')).length, 2);
    assert(logs.some(l => l.startsWith('NPM_WAVE_DONE: wave=1/2') && l.includes('slowest=@3akhp/prts-mcp-runtime@3.3.1')));
    assert(logs.includes('NPM_PUBLICATION_PASS: 9 packages 3.3.1 (latest)'));
    assert.deepEqual(JSON.parse(readFileSync(receiptPath, 'utf8')), receipt);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('waitForPublishedPackage fails closed immediately on version dist.integrity mismatch without retrying', async () => {
  const pkg = makePackages('3.3.1-rc.1', ['@3akhp/prts-mcp-linux-x64'])[0];
  const policy = makePolicy('3.3.1-rc.1');
  let versionCalls = 0;
  let tagCalls = 0;
  const sleeps = [];

  await assert.rejects(
    () =>
      waitForPublishedPackage({
        pkg,
        policy,
        fetchImpl: async url => {
          if (url.includes('/-/package/')) {
            tagCalls += 1;
            return jsonResponse({ next: pkg.version });
          }
          versionCalls += 1;
          return jsonResponse({ dist: { integrity: 'sha512-wrong-integrity' } });
        },
        sleep: async ms => {
          sleeps.push(ms);
        },
      }),
    assert.AssertionError,
  );

  assert.equal(versionCalls, 1);
  assert.equal(tagCalls, 0);
  assert.deepEqual(sleeps, []);
});

test('publishNpm isolates writeJson errors in finally without masking original failure or failing a succeeded publish', async () => {
  const version = '3.3.1-rc.1';
  const packages = makePackages(version);
  const manifest = { commit: 'deadbeef', packages };
  const policy = makePolicy(version);
  const pkgByName = new Map(packages.map(p => [p.name, p]));

  // Failure path: writeJson throws, original error propagates and logError records receipt failure.
  {
    const errors = [];
    await assert.rejects(
      () =>
        publishNpm({
          directory: '/tmp/unused',
          manifest,
          policy,
          run: () => {},
          sha: file => packages.find(p => file.endsWith(p.filename)).sha256,
          receiptPath: '/tmp/receipt-fail.json',
          writeJson: () => {
            throw new Error('disk full');
          },
          fetchImpl: async () => jsonResponse({}, 503),
          logInfo: () => {},
          logError: msg => errors.push(msg),
        }),
      /Registry returned 503/,
    );
    assert.equal(errors.length, 1);
    assert.match(errors[0], /NPM_RECEIPT_WRITE_FAILED:.*disk full/);
  }

  // Success path: writeJson throws, publication still resolves and logError records receipt failure.
  {
    const errors = [];
    const receipt = await publishNpm({
      directory: '/tmp/unused',
      manifest,
      policy,
      run: () => {},
      sha: file => packages.find(p => file.endsWith(p.filename)).sha256,
      receiptPath: '/tmp/receipt-pass.json',
      writeJson: () => {
        throw new Error('readonly filesystem');
      },
      fetchImpl: async url => {
        const path = decodeURIComponent(new URL(url).pathname).slice(1);
        if (path.startsWith('-/package/')) return jsonResponse({ latest: '3.3.0', next: version });
        if (path.endsWith(`/${version}`)) {
          const name = path.slice(0, -(version.length + 1));
          return jsonResponse({ dist: { integrity: pkgByName.get(name).integrity } });
        }
        return jsonResponse({ versions: {}, 'dist-tags': { latest: '3.3.0' } });
      },
      logInfo: () => {},
      logError: msg => errors.push(msg),
    });
    assert.equal(receipt.status, 'passed');
    assert.equal(errors.length, 1);
    assert.match(errors[0], /NPM_RECEIPT_WRITE_FAILED:.*readonly filesystem/);
  }
});

test('publishNpm cancels real default timers/promises sleep immediately when a sibling fails', async () => {
  const version = '3.3.1-rc.1';
  const packages = makePackages(version);
  const manifest = { commit: '11223344', packages };
  const policy = makePolicy(version);
  const failingPkg = '@3akhp/prts-mcp-runtime';
  let capturedReceipt = null;
  let siblingPolls = 0;
  let releaseFail;
  const siblingsSleeping = new Promise(resolve => {
    releaseFail = resolve;
  });

  const startMs = Date.now();
  await assert.rejects(
    () =>
      publishNpm({
        directory: '/tmp/unused',
        manifest,
        policy,
        run: () => {},
        sha: file => packages.find(p => file.endsWith(p.filename)).sha256,
        backoffMs: [30_000],
        receiptPath: '/tmp/real-sleep-receipt.json',
        writeJson: (_path, value) => {
          capturedReceipt = value;
        },
        fetchImpl: async url => {
          const path = decodeURIComponent(new URL(url).pathname).slice(1);
          if (!path.startsWith('-/package/') && !path.includes(`/${version}`)) {
            return jsonResponse({}, 404);
          }
          if (path === `${failingPkg}/${version}`) {
            await siblingsSleeping;
            // Yield one event-loop turn so siblings enter default timers/promises delay(30_000).
            await new Promise(resolve => setTimeout(resolve, 25));
            return jsonResponse({}, 502);
          }
          siblingPolls += 1;
          if (siblingPolls >= 6) releaseFail();
          return jsonResponse({}, 404);
        },
        logInfo: () => {},
      }),
    /Registry returned 502/,
  );

  const elapsedMs = Date.now() - startMs;
  assert(elapsedMs < 5000, `Expected immediate abort of 30s default sleep, took ${elapsedMs}ms`);
  assert.equal(capturedReceipt.status, 'failed');
  assert.equal(capturedReceipt.packages.find(p => p.name === failingPkg).status, 'failed');
  const aborted = capturedReceipt.packages.filter(p => p.status === 'aborted');
  assert.equal(aborted.length, 6);
});

test('publishNpm records wave 1 passed and preserves visibility metrics when wave 2 assertPublishedTags fails', async () => {
  const version = '3.3.1-rc.1';
  const packages = makePackages(version);
  const manifest = { commit: '55667788', packages };
  const policy = makePolicy(version);
  const pkgByName = new Map(packages.map(p => [p.name, p]));
  const commands = [];
  let capturedReceipt = null;
  let clock = 50_000;

  await assert.rejects(
    () =>
      publishNpm({
        directory: '/tmp/unused',
        manifest,
        policy,
        run: (cmd, args) => {
          clock += 20;
          commands.push({ cmd, args });
        },
        sha: file => packages.find(p => file.endsWith(p.filename)).sha256,
        receiptPath: '/tmp/wave2-fail-receipt.json',
        writeJson: (_path, value) => {
          capturedReceipt = value;
        },
        now: () => clock,
        sleep: async ms => {
          clock += ms;
        },
        fetchImpl: async url => {
          const path = decodeURIComponent(new URL(url).pathname).slice(1);
          if (path.startsWith('-/package/')) {
            const name = path.slice('-/package/'.length, -'/dist-tags'.length);
            clock += 10;
            if (name === 'prts-mcp-ts') {
              // Existing latest unexpectedly changed to prerelease version.
              return jsonResponse({ latest: version, next: version });
            }
            return jsonResponse({ latest: '3.3.0', next: version });
          }
          if (path.endsWith(`/${version}`)) {
            const name = path.slice(0, -(version.length + 1));
            clock += 15;
            return jsonResponse({ dist: { integrity: pkgByName.get(name).integrity } });
          }
          return jsonResponse({ versions: {}, 'dist-tags': { latest: '3.3.0' } });
        },
        logInfo: () => {},
      }),
    /prts-mcp-ts existing latest tag changed/,
  );

  assert.equal(commands.length, 9);
  assert.equal(capturedReceipt.status, 'failed');
  assert.equal(capturedReceipt.waves.length, 2);
  assert.equal(capturedReceipt.waves[0].name, 'dependencies');
  assert.equal(capturedReceipt.waves[0].status, 'passed');
  assert.equal(capturedReceipt.waves[1].name, 'entries');
  assert.equal(capturedReceipt.waves[1].status, 'failed');

  const wave1Pkgs = capturedReceipt.packages.filter(p => p.wave === 'dependencies');
  assert.equal(wave1Pkgs.length, 7);
  assert(wave1Pkgs.every(p => p.status === 'visible'));

  const tsReport = capturedReceipt.packages.find(p => p.name === 'prts-mcp-ts');
  assert.equal(tsReport.status, 'failed');
  assert.match(tsReport.error, /existing latest tag changed/);
  assert.equal(tsReport.pollAttempts, 1);
  assert.equal(typeof tsReport.versionVisibleMs, 'number');
  assert.equal(typeof tsReport.tagVisibleMs, 'number');
  assert.equal(typeof tsReport.totalPollMs, 'number');
  assert.equal(typeof tsReport.sincePublishVisibleMs, 'number');
});
