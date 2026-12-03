import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { appendFileSync, readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const DOCS_ONLY_PATTERNS = [
  /^[^/]+\.md$/,
  /^docs\/.+\.(md|png|svg|jpg|jpeg|webp)$/,
  /^\.agents\/.+\.md$/,
];
const MAX_DOCS_ONLY_FILES = 300;
const ORDINARY_JOBS = ['workflow-lint', 'msrv', 'rust-validation', 'cargo-source', 'tooling-tests', 'pypi-python'];
const EXPENSIVE_JOBS = ['msrv', 'rust-validation', 'cargo-source', 'tooling-tests', 'pypi-python', 'native'];

export function shouldRun(eventName, event) {
  if (eventName !== 'pull_request') return true;
  if (event.action === 'edited') return Boolean(event.changes?.base);
  if (['labeled', 'unlabeled'].includes(event.action)) return event.label?.name === 'ci:full';
  return true;
}

export function requiresFull(eventName, event) {
  if (eventName !== 'pull_request') {
    assert.ok(['push', 'workflow_dispatch'].includes(eventName), `Unexpected CI event: ${eventName}`);
    return false;
  }
  const pr = event.pull_request;
  assert.ok(pr?.base?.ref && pr?.head?.sha && Array.isArray(pr.labels), 'Incomplete PR event');
  return pr.base.ref === 'main' || pr.labels.some(label => label.name === 'ci:full');
}

export function isDocsOnlyFiles(files) {
  if (!Array.isArray(files) || files.length === 0 || files.length >= MAX_DOCS_ONLY_FILES) return false;
  return files.every(file =>
    typeof file === 'string' &&
    file.length > 0 &&
    !file.includes('..') &&
    DOCS_ONLY_PATTERNS.some(pattern => pattern.test(file))
  );
}

export function selectScope(eventName, event, files = null) {
  if (requiresFull(eventName, event)) return 'full';
  if (eventName === 'pull_request' && isDocsOnlyFiles(files)) return 'docs';
  return 'ordinary';
}

export function verifyGate(scope, needs) {
  assert.ok(['full', 'ordinary', 'docs'].includes(scope), 'Missing or invalid verification scope');
  if (scope === 'docs') {
    assert.equal(needs['workflow-lint']?.result, 'success', 'workflow-lint must succeed');
    for (const job of EXPENSIVE_JOBS) {
      assert.equal(needs[job]?.result, 'skipped', `${job} must be skipped in docs scope`);
    }
    return;
  }
  for (const job of ORDINARY_JOBS) {
    assert.equal(needs[job]?.result, 'success', `${job} must succeed`);
  }
  assert.equal(needs.native?.result, scope === 'full' ? 'success' : 'skipped',
    'Native verification must match the selected tier and succeed when selected');
}

export function verifyCurrentPr(event, current) {
  assert.equal(current.state, 'open', 'PR is no longer open');
  assert.equal(current.head.sha, event.pull_request.head.sha, 'PR HEAD changed; use the latest PR run');
  assert.equal(current.base.ref, event.pull_request.base.ref, 'PR base changed; use the latest PR run');
  assert.equal(requiresFull('pull_request', { pull_request: current }), requiresFull('pull_request', event),
    'PR verification tier changed; use the latest PR run');
}

function parsePaginatedJson(raw) {
  const trimmed = raw.trim();
  if (trimmed.length === 0) return [];
  try {
    return JSON.parse(trimmed);
  } catch {
    return trimmed.split(/\r?\n/).filter(Boolean).map(line => JSON.parse(line));
  }
}

export function githubApi(path, extraArgs = []) {
  const stdout = execFileSync('gh', ['api', ...extraArgs, path], { encoding: 'utf8', timeout: 30_000, maxBuffer: 8 * 1024 * 1024 });
  if (extraArgs.includes('--paginate') && extraArgs.includes('--jq')) {
    return parsePaginatedJson(stdout);
  }
  return JSON.parse(stdout);
}

export function fetchPrFiles(event, api = githubApi) {
  assert.ok(Number.isSafeInteger(event.number) && event.number > 0, 'Missing PR number');
  const pages = api(
    `repos/${process.env.GITHUB_REPOSITORY}/pulls/${event.number}/files?per_page=100`,
    ['--paginate', '--jq', '[.[] | {filename, previous_filename}]'],
  );
  if (!Array.isArray(pages)) return [];
  const entries = Array.isArray(pages[0]) ? pages.flat() : pages;
  const files = [];
  for (const entry of entries) {
    if (!entry || typeof entry.filename !== 'string' || entry.filename.length === 0) {
      return [];
    }
    files.push(entry.filename);
    if (entry.previous_filename != null) {
      if (typeof entry.previous_filename !== 'string' || entry.previous_filename.length === 0) {
        return [];
      }
      files.push(entry.previous_filename);
    }
  }
  return files;
}

export function resolveLiveScope(eventName, event, api = githubApi) {
  if (requiresFull(eventName, event)) return 'full';
  if (eventName !== 'pull_request') return 'ordinary';
  return selectScope(eventName, event, fetchPrFiles(event, api));
}

export function verifyLivePr(eventName, event) {
  if (eventName !== 'pull_request') return;
  assert.ok(Number.isSafeInteger(event.number) && event.number > 0, 'Missing PR number');
  verifyCurrentPr(event, githubApi(`repos/${process.env.GITHUB_REPOSITORY}/pulls/${event.number}`));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const event = JSON.parse(readFileSync(process.env.GITHUB_EVENT_PATH, 'utf8'));
  const eventName = process.env.GITHUB_EVENT_NAME;
  const run = shouldRun(eventName, event);
  const full = String(requiresFull(eventName, event));
  switch (process.argv[2]) {
    case 'select': {
      let scope = full === 'true' ? 'full' : 'ordinary';
      if (!run) {
        appendFileSync(process.env.GITHUB_OUTPUT, `run=${run}\nfull=${full}\nscope=${scope}\n`);
        console.log('CI metadata update: existing verification continues unchanged');
        break;
      }
      verifyLivePr(eventName, event);
      scope = resolveLiveScope(eventName, event);
      // Preserve the selected result identity even when a later step fails.
      // Failed lint still prevents all expensive dependent jobs from starting.
      appendFileSync(process.env.GITHUB_OUTPUT, `run=${run}\nfull=${full}\nscope=${scope}\n`);
      const label = scope === 'full' ? 'full (five platforms)' : scope === 'docs' ? 'docs (fast path)' : 'ordinary (Linux)';
      console.log(`CI scope: ${label}; PR HEAD: ${event.pull_request?.head?.sha ?? process.env.GITHUB_SHA}`);
      break;
    }
    case 'gate': {
      verifyLivePr(eventName, event);
      assert.equal(run, true, 'Metadata-only events do not produce a CI gate');
      const scope = resolveLiveScope(eventName, event);
      assert.equal(process.env.CI_FULL, full, 'Selected tier does not match this event');
      assert.equal(process.env.CI_SCOPE, scope, 'Selected scope does not match this event');
      verifyGate(scope, JSON.parse(process.env.CI_NEEDS));
      const label = scope === 'full' ? 'full, five platforms' : scope === 'docs' ? 'docs, fast path' : 'ordinary, Linux';
      appendFileSync(process.env.GITHUB_STEP_SUMMARY,
        `CI passed: ${label} (${event.pull_request?.head?.sha ?? process.env.GITHUB_SHA}).\n`);
      break;
    }
    default:
      throw new Error('Usage: node tools/ci/policy.mjs select|gate');
  }
}
