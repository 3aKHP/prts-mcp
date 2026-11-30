import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fetchPrFiles, isDocsOnlyFiles, requiresFull, selectScope, shouldRun, verifyCurrentPr, verifyGate } from './policy.mjs';

const pr = (base = 'develop', labels = []) => ({
  number: 261,
  pull_request: { base: { ref: base }, head: { sha: 'current-head' }, labels: labels.map(name => ({ name })) },
});
const checks = scope => Object.fromEntries([
  ['workflow-lint', 'success'],
  ['msrv', scope === 'docs' ? 'skipped' : 'success'],
  ['rust-validation', scope === 'docs' ? 'skipped' : 'success'],
  ['cargo-source', scope === 'docs' ? 'skipped' : 'success'],
  ['tooling-tests', scope === 'docs' ? 'skipped' : 'success'],
  ['pypi-python', scope === 'docs' ? 'skipped' : 'success'],
  ['native', scope === 'full' ? 'success' : 'skipped'],
].map(([job, result]) => [job, { result }]));

test('only main or the exact opt-in label selects full PR verification', () => {
  for (const action of ['opened', 'synchronize', 'reopened', 'ready_for_review', 'edited', 'labeled', 'unlabeled']) {
    assert.equal(requiresFull('pull_request', { ...pr(), action }), false);
    assert.equal(requiresFull('pull_request', { ...pr('main'), action }), true);
    assert.equal(requiresFull('pull_request', { ...pr('develop', ['ci:full']), action }), true);
  }
  for (const base of ['develop', 'release/v3.0.1', 'fix/v3.0.1-urgent']) {
    assert.equal(requiresFull('pull_request', pr(base)), false);
    assert.equal(requiresFull('pull_request', pr(base, ['ci:full'])), true);
  }
  assert.equal(requiresFull('pull_request', pr('develop', ['ci:Full', 'bug'])), false);
  assert.equal(requiresFull('push', { ref: 'refs/heads/main' }), false);
  assert.equal(requiresFull('workflow_dispatch', pr('main', ['ci:full'])), false);
  assert.throws(() => requiresFull('pull_request', {}));
  assert.throws(() => requiresFull('schedule', {}));
});

test('docs-only file detection is strictly allowlisted and fail-closed', () => {
  assert.equal(isDocsOnlyFiles(['README.md', 'docs/dev/WORKFLOW.md', '.agents/skills/comparative-evaluation/SKILL.md', 'docs/img/diagram.png']), true);
  for (const files of [
    [],
    null,
    ['src/main.rs'],
    ['README.md', 'Cargo.toml'],
    ['tools/experiments/templates/LOCAL-OPERATIONS.md'],
    ['.github/workflows/ci.yml'],
    ['docs/../src/lib.rs'],
    ['docs/script.mjs'],
    ['versions.json'],
    Array.from({ length: 300 }, (_, i) => `docs/p${i}.md`),
  ]) {
    assert.equal(isDocsOnlyFiles(files), false, `expected false for ${JSON.stringify(files)?.slice(0, 80)}`);
  }
});

test('fetchPrFiles includes previous_filename on renames and fails closed on malformed entries', () => {
  const renamed = fetchPrFiles(pr(), () => [[{ filename: 'docs/lib.md', previous_filename: 'src/lib.rs' }]]);
  assert.deepEqual(renamed, ['docs/lib.md', 'src/lib.rs']);
  assert.equal(isDocsOnlyFiles(renamed), false);

  const docsRename = fetchPrFiles(pr(), () => [[{ filename: 'docs/new.md', previous_filename: 'docs/old.md' }]]);
  assert.equal(isDocsOnlyFiles(docsRename), true);

  // Malformed or missing filename must fail closed (empty array -> not docs-only).
  assert.deepEqual(fetchPrFiles(pr(), () => [[{ filename: 'README.md' }, { filename: '' }]]), []);
  assert.deepEqual(fetchPrFiles(pr(), () => [[{ filename: 'README.md', previous_filename: '' }]]), []);
  assert.deepEqual(fetchPrFiles(pr(), () => 'not-an-array'), []);
});

test('selectScope never downgrades main or ci:full PRs to docs scope', () => {
  const docsFiles = ['README.md', 'docs/dev/WORKFLOW.md'];
  assert.equal(selectScope('pull_request', pr('develop'), docsFiles), 'docs');
  assert.equal(selectScope('pull_request', pr('develop'), ['README.md', 'src/lib.rs']), 'ordinary');
  assert.equal(selectScope('pull_request', pr('main'), docsFiles), 'full');
  assert.equal(selectScope('pull_request', pr('develop', ['ci:full']), docsFiles), 'full');
  assert.equal(selectScope('push', { ref: 'refs/heads/develop' }, docsFiles), 'ordinary');
});

test('base and ci:full edits run CI; unrelated metadata does not', () => {
  assert.equal(shouldRun('pull_request', { action: 'edited', changes: { base: { ref: { from: 'develop' } } } }), true);
  for (const changes of [{ title: { from: 'old' } }, { body: { from: 'old' } }, {}]) {
    assert.equal(shouldRun('pull_request', { action: 'edited', changes }), false);
  }
  for (const action of ['labeled', 'unlabeled']) {
    assert.equal(shouldRun('pull_request', { action, label: { name: 'ci:full' } }), true);
    assert.equal(shouldRun('pull_request', { action, label: { name: 'bug' } }), false);
  }
  assert.equal(shouldRun('pull_request', { action: 'synchronize' }), true);
  assert.equal(shouldRun('push', {}), true);
});

test('live PR metadata rejects obsolete HEAD, retargeting and both tier changes', () => {
  const current = event => ({ ...event.pull_request, state: 'open' });
  verifyCurrentPr(pr(), current(pr()));
  assert.throws(() => verifyCurrentPr(pr(), { ...current(pr()), head: { sha: 'new-head' } }));
  assert.throws(() => verifyCurrentPr(pr(), current(pr('other-base'))));
  assert.throws(() => verifyCurrentPr(pr(), current(pr('main'))));
  assert.throws(() => verifyCurrentPr(pr(), current(pr('develop', ['ci:full']))));
  assert.throws(() => verifyCurrentPr(pr('develop', ['ci:full']), current(pr())));
  assert.throws(() => verifyCurrentPr(pr(), { ...current(pr()), state: 'closed' }));
  // Unrelated labels do not invalidate proof for the same head/base/tier.
  verifyCurrentPr(pr(), current(pr('develop', ['bug'])));
});

test('all scopes fail closed for every failed, cancelled, skipped or absent required job', () => {
  for (const scope of ['ordinary', 'full']) {
    verifyGate(scope, checks(scope));
    const required = ['workflow-lint', 'msrv', 'rust-validation', 'cargo-source', 'tooling-tests', 'pypi-python', ...(scope === 'full' ? ['native'] : [])];
    for (const job of required) {
      for (const result of ['failure', 'cancelled', 'skipped', 'neutral', '', undefined]) {
        assert.throws(() => verifyGate(scope, { ...checks(scope), [job]: { result } }), `${scope}/${job}/${result}`);
      }
      const missing = checks(scope);
      delete missing[job];
      assert.throws(() => verifyGate(scope, missing));
    }
  }
  verifyGate('docs', checks('docs'));
  assert.throws(() => verifyGate('docs', { ...checks('docs'), 'workflow-lint': { result: 'failure' } }));
  assert.throws(() => verifyGate('docs', { ...checks('docs'), 'rust-validation': { result: 'success' } }));
  for (const scope of ['', undefined, 'False', 'true']) assert.throws(() => verifyGate(scope, checks('ordinary')));
  assert.throws(() => verifyGate('ordinary', checks('full')));
});

test('real selection and gate entry points handle docs, ordinary, full and stale reruns', () => {
  const dir = mkdtempSync(join(tmpdir(), 'prts-ci-policy-'));
  try {
    const env = { ...process.env, GITHUB_EVENT_NAME: 'pull_request',
      GITHUB_EVENT_PATH: join(dir, 'event.json'), GITHUB_OUTPUT: join(dir, 'output'),
      GITHUB_STEP_SUMMARY: join(dir, 'summary'), GITHUB_REPOSITORY: 'example/repo',
      MOCK_PR_FILE: join(dir, 'current.json'), MOCK_FILES_FILE: join(dir, 'files.json'),
      PATH: `${dir}:${process.env.PATH}` };
    writeFileSync(join(dir, 'gh'), `#!${process.execPath}
      const fs = require('node:fs');
      const args = process.argv.slice(2);
      if (args.includes('--slurp') && (args.includes('--jq') || args.includes('--template'))) {
        process.stderr.write('the \`--slurp\` option is not supported with \`--jq\` or \`--template\`\\n');
        process.exit(1);
      }
      const endpoint = args[args.length - 1];
      if (endpoint === 'repos/example/repo/pulls/261') {
        process.stdout.write(fs.readFileSync(process.env.MOCK_PR_FILE));
      } else if (endpoint === 'repos/example/repo/pulls/261/files?per_page=100') {
        process.stdout.write(fs.readFileSync(process.env.MOCK_FILES_FILE));
      } else {
        process.exit(1);
      }
    `, { mode: 0o755 });
    const setCurrent = event => writeFileSync(env.MOCK_PR_FILE, JSON.stringify({ ...event.pull_request, state: 'open' }));
    const setFiles = names => writeFileSync(env.MOCK_FILES_FILE, JSON.stringify(names.map(filename => ({ filename }))));
    const args = ['tools/ci/policy.mjs'];

    // Multi-page NDJSON output from gh api --paginate --jq (code change on second page must not downgrade to docs)
    writeFileSync(env.GITHUB_EVENT_PATH, JSON.stringify(pr()));
    setCurrent(pr());
    writeFileSync(env.MOCK_FILES_FILE, [
      JSON.stringify([{ filename: 'README.md', previous_filename: null }]),
      JSON.stringify([{ filename: 'src/lib.rs', previous_filename: null }]),
    ].join('\n') + '\n');
    execFileSync(process.execPath, [...args, 'select'], { env });
    assert.equal(readFileSync(env.GITHUB_OUTPUT, 'utf8'), 'run=true\nfull=false\nscope=ordinary\n');

    // Multi-page NDJSON output with docs-only files across all pages
    writeFileSync(env.GITHUB_OUTPUT, '');
    writeFileSync(env.MOCK_FILES_FILE, [
      JSON.stringify([{ filename: 'README.md', previous_filename: null }]),
      JSON.stringify([{ filename: 'docs/dev/WORKFLOW.md', previous_filename: null }]),
    ].join('\n') + '\n');
    execFileSync(process.execPath, [...args, 'select'], { env });
    assert.equal(readFileSync(env.GITHUB_OUTPUT, 'utf8'), 'run=true\nfull=false\nscope=docs\n');

    // Ordinary PR (code change)
    writeFileSync(env.GITHUB_OUTPUT, '');
    setFiles(['src/lib.rs', 'README.md']);
    execFileSync(process.execPath, [...args, 'select'], { env });
    assert.equal(readFileSync(env.GITHUB_OUTPUT, 'utf8'), 'run=true\nfull=false\nscope=ordinary\n');
    execFileSync(process.execPath, [...args, 'gate'], { env: { ...env, CI_FULL: 'false', CI_SCOPE: 'ordinary', CI_NEEDS: JSON.stringify(checks('ordinary')) } });

    // Docs-only PR
    writeFileSync(env.GITHUB_OUTPUT, '');
    setFiles(['README.md', 'docs/dev/WORKFLOW.md']);
    execFileSync(process.execPath, [...args, 'select'], { env });
    assert.equal(readFileSync(env.GITHUB_OUTPUT, 'utf8'), 'run=true\nfull=false\nscope=docs\n');
    execFileSync(process.execPath, [...args, 'gate'], { env: { ...env, CI_FULL: 'false', CI_SCOPE: 'docs', CI_NEEDS: JSON.stringify(checks('docs')) } });
    // Scope mismatch must fail closed.
    assert.notEqual(spawnSync(process.execPath, [...args, 'gate'], {
      env: { ...env, CI_FULL: 'false', CI_SCOPE: 'ordinary', CI_NEEDS: JSON.stringify(checks('ordinary')) },
    }).status, 0);

    // An actual rerun reads the old event with internally consistent outputs.
    // It must still fail if the live PR has since opted into the full tier.
    setFiles(['src/lib.rs']);
    setCurrent(pr('develop', ['ci:full']));
    for (const command of ['select', 'gate']) {
      assert.notEqual(spawnSync(process.execPath, [...args, command], {
        env: { ...env, CI_FULL: 'false', CI_SCOPE: 'ordinary', CI_NEEDS: JSON.stringify(checks('ordinary')) },
      }).status, 0);
    }
    for (const event of [pr('main'), pr('develop', ['ci:full'])]) {
      writeFileSync(env.GITHUB_EVENT_PATH, JSON.stringify(event));
      setCurrent(event);
      for (const [full, scope, needs] of [['false', 'ordinary', checks('ordinary')], ['true', 'full', checks('ordinary')]]) {
        assert.notEqual(spawnSync(process.execPath, [...args, 'gate'], {
          env: { ...env, CI_FULL: full, CI_SCOPE: scope, CI_NEEDS: JSON.stringify(needs) },
        }).status, 0);
      }
      execFileSync(process.execPath, [...args, 'gate'], { env: { ...env, CI_FULL: 'true', CI_SCOPE: 'full', CI_NEEDS: JSON.stringify(checks('full')) } });
    }
    assert.match(readFileSync(env.GITHUB_STEP_SUMMARY, 'utf8'), /full, five platforms.*current-head/);
    const metadata = { ...pr(), action: 'edited', changes: { body: { from: 'old' } } };
    writeFileSync(env.GITHUB_EVENT_PATH, JSON.stringify(metadata));
    // Metadata filtering must not require a successful network lookup.
    writeFileSync(env.MOCK_PR_FILE, 'invalid JSON');
    writeFileSync(env.GITHUB_OUTPUT, '');
    execFileSync(process.execPath, [...args, 'select'], { env });
    assert.match(readFileSync(env.GITHUB_OUTPUT, 'utf8'), /run=false\nfull=false\nscope=ordinary\n$/);
    assert.notEqual(spawnSync(process.execPath, [...args, 'gate'], { env }).status, 0);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
