import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

export const REGISTRY_ORIGIN = 'https://registry.npmjs.org';
export const DEFAULT_POLL_TIMEOUT_MS = 1_800_000;
export const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;
export const DEFAULT_POLL_BACKOFF_MS = Object.freeze([2000, 4000, 8000, 10_000]);
export const RECEIPT_SCHEMA = 'prts-mcp-npm-publication/v1';

const defaultSleep = (ms, signal) => delay(ms, undefined, signal ? { signal } : undefined);

function defaultWriteJson(path, value) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, JSON.stringify(value, null, 2) + '\n');
}

function sleepWithSignal(sleep, ms, signal) {
  if (!signal) return sleep(ms);
  if (signal.aborted) return Promise.reject(signal.reason);
  if (sleep === defaultSleep) return defaultSleep(ms, signal);
  return new Promise((resolve, reject) => {
    const onAbort = () => reject(signal.reason);
    signal.addEventListener('abort', onAbort, { once: true });
    Promise.resolve(sleep(ms, signal)).then(
      value => {
        signal.removeEventListener('abort', onAbort);
        resolve(value);
      },
      error => {
        signal.removeEventListener('abort', onAbort);
        reject(error);
      },
    );
  });
}

export function dependencyWaves(packages) {
  const leaf = [];
  const runtime = [];
  const entries = [];
  for (const pkg of packages) {
    if (pkg.name === '@3akhp/prts-mcp-runtime') runtime.push(pkg);
    else if (pkg.name === 'prts-mcp' || pkg.name === 'prts-mcp-ts') entries.push(pkg);
    else if (pkg.name.startsWith('@3akhp/prts-mcp-')) leaf.push(pkg);
    else throw new Error(`Unexpected npm package in release snapshot: ${pkg.name}`);
  }
  return [
    { name: 'dependencies', packages: [...leaf, ...runtime] },
    { name: 'entries', packages: entries },
  ].filter(wave => wave.packages.length > 0);
}

export function pollDelayMs(attempt, backoffMs = DEFAULT_POLL_BACKOFF_MS) {
  assert(Array.isArray(backoffMs) && backoffMs.length > 0, 'backoffMs must be a non-empty array');
  const index = Math.min(Math.max(0, attempt - 1), backoffMs.length - 1);
  return backoffMs[index];
}

export async function fetchRegistryJson(
  url,
  { fetchImpl = globalThis.fetch, timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS, signal } = {},
) {
  signal?.throwIfAborted();
  const timeoutSignal = AbortSignal.timeout(timeoutMs);
  const requestSignal = signal ? AbortSignal.any([signal, timeoutSignal]) : timeoutSignal;
  const response = await fetchImpl(url, { cache: 'no-store', signal: requestSignal });
  if (!response.ok) {
    await response.body?.cancel().catch(() => {});
    assert(response.status === 404, `Registry returned ${response.status}`);
    return undefined;
  }
  return await response.json();
}

export async function waitForPublishedPackage({
  pkg,
  policy,
  registryOrigin = REGISTRY_ORIGIN,
  fetchImpl = globalThis.fetch,
  timeoutMs = DEFAULT_POLL_TIMEOUT_MS,
  requestTimeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
  backoffMs = DEFAULT_POLL_BACKOFF_MS,
  now = () => Date.now(),
  sleep = defaultSleep,
  signal,
  publishedAtMs,
}) {
  // npm's version and tag endpoints may become readable at different times.
  const pollStartMs = now();
  const deadline = pollStartMs + timeoutMs;
  const versionEndpoint = `${registryOrigin}/${encodeURIComponent(pkg.name)}/${encodeURIComponent(pkg.version)}`;
  const tagsEndpoint = `${registryOrigin}/-/package/${encodeURIComponent(pkg.name)}/dist-tags`;

  let attempt = 0;
  let versionConfirmed = false;
  let versionVisibleMs = null;
  let lastObservedTag = null;

  while (true) {
    signal?.throwIfAborted();
    attempt += 1;

    if (!versionConfirmed) {
      const version = await fetchRegistryJson(versionEndpoint, {
        fetchImpl,
        timeoutMs: requestTimeoutMs,
        signal,
      });
      if (version) {
        assert.equal(version.dist?.integrity, pkg.integrity);
        versionConfirmed = true;
        versionVisibleMs = Math.max(0, now() - pollStartMs);
      }
    }

    if (versionConfirmed) {
      const tags = await fetchRegistryJson(tagsEndpoint, {
        fetchImpl,
        timeoutMs: requestTimeoutMs,
        signal,
      });
      lastObservedTag = tags && Object.hasOwn(tags, policy.npmTag) ? tags[policy.npmTag] : null;
      if (tags?.[policy.npmTag] === pkg.version) {
        const confirmedAtMs = now();
        const tagVisibleMs = Math.max(0, confirmedAtMs - pollStartMs);
        const totalPollMs = tagVisibleMs;
        const sincePublishVisibleMs = publishedAtMs != null
          ? Math.max(0, confirmedAtMs - publishedAtMs)
          : totalPollMs;
        return {
          tags,
          versionVisibleMs,
          tagVisibleMs,
          totalPollMs,
          sincePublishVisibleMs,
          pollAttempts: attempt,
        };
      }
    }

    const checkNow = now();
    if (!(checkNow < deadline)) {
      const stage = versionConfirmed ? 'candidate tag' : 'version';
      const observed = lastObservedTag == null ? 'none' : lastObservedTag;
      const timeoutError = new Error(
        `${pkg.name}@${pkg.version} ${stage} (${policy.npmTag}) was not readable within thirty minutes after publishing ` +
          `(stage=${stage}, attempts=${attempt}, timeoutMs=${timeoutMs}, versionVisible=${versionConfirmed}, lastObservedTag=${observed})`,
      );
      timeoutError.diagnostics = {
        stage,
        pollAttempts: attempt,
        versionVisible: versionConfirmed,
        versionVisibleMs,
        lastObservedTag,
        totalPollMs: Math.max(0, checkNow - pollStartMs),
      };
      throw timeoutError;
    }

    const waitMs = Math.min(pollDelayMs(attempt, backoffMs), Math.max(0, deadline - checkNow));
    if (waitMs > 0) {
      await sleepWithSignal(sleep, waitMs, signal);
    }
    signal?.throwIfAborted();
  }
}

export function assertPublishedTags({
  pkg,
  policy,
  meta,
  tags,
  logInfo = message => console.log(message),
}) {
  let initialLatestPreserved = false;
  // npm requires latest and creates it on first registration, even under next.
  // Preserve that initial alias; only M5 may deliberately advance stable latest.
  if (policy.prerelease && !meta['dist-tags']?.latest && Object.hasOwn(tags, 'latest')) {
    assert(pkg.name !== 'prts-mcp-ts' && tags.latest === pkg.version, 'Unexpected initial latest tag');
    initialLatestPreserved = true;
    logInfo(`NPM_INITIAL_LATEST_PRESERVED: ${pkg.name}@${tags.latest}`);
  }
  assert.equal(tags[policy.npmTag], pkg.version, `${pkg.name} candidate tag was not confirmed`);
  for (const [tag, value] of Object.entries(meta['dist-tags'] || {})) {
    if (tag === policy.npmTag) continue;
    assert.equal(tags[tag], value, `${pkg.name} existing ${tag} tag changed`);
  }
  return { initialLatestPreserved };
}

export async function publishNpm({
  directory,
  manifest,
  policy,
  run,
  sha,
  writeJson = defaultWriteJson,
  receiptPath,
  registryOrigin = REGISTRY_ORIGIN,
  fetchImpl = globalThis.fetch,
  timeoutMs = DEFAULT_POLL_TIMEOUT_MS,
  requestTimeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
  backoffMs = DEFAULT_POLL_BACKOFF_MS,
  now = () => Date.now(),
  sleep = defaultSleep,
  logInfo = message => console.log(message),
  logError = message => console.error(message),
}) {
  const startedAtMs = now();
  const startedAt = new Date(startedAtMs).toISOString();
  const waveReports = [];
  const packageReports = [];
  let status = 'failed';
  let failureError = null;
  let receipt;

  try {
    const waves = dependencyWaves(manifest.packages);

    for (let waveIndex = 0; waveIndex < waves.length; waveIndex++) {
      const wave = waves[waveIndex];
      const waveNumber = waveIndex + 1;
      const waveStartedAtMs = now();
      const waveReport = {
        wave: waveNumber,
        name: wave.name,
        packageCount: wave.packages.length,
        packages: wave.packages.map(pkg => pkg.name),
        status: 'running',
        durationMs: null,
        slowest: null,
      };
      waveReports.push(waveReport);

      logInfo(
        `NPM_WAVE_START: wave=${waveNumber}/${waves.length} name=${wave.name} packages=${wave.packages.length} names=${wave.packages.map(pkg => pkg.name).join(',')}`,
      );

      try {
        // Phase 1: concurrent preflight (local sha256 + remote conflict check).
        const preflightController = new AbortController();
        let preflightFirstError = null;
        const preflightTasks = wave.packages.map(async pkg => {
          try {
            const file = join(directory, pkg.filename);
            assert.equal(sha(file), pkg.sha256);
            const endpoint = `${registryOrigin}/${encodeURIComponent(pkg.name)}`;
            const meta = (await fetchRegistryJson(endpoint, {
              fetchImpl,
              timeoutMs: requestTimeoutMs,
              signal: preflightController.signal,
            })) || { versions: {}, 'dist-tags': {} };
            const existing = meta.versions?.[pkg.version];
            if (existing) {
              assert.equal(
                existing.dist?.integrity,
                pkg.integrity,
                'A published version cannot be overwritten with different bytes',
              );
            }
            return {
              pkg,
              file,
              endpoint,
              meta,
              existing: Boolean(existing),
              tagRepaired: false,
              publishMs: 0,
              publishedAtMs: null,
            };
          } catch (error) {
            if (!preflightFirstError) {
              preflightFirstError = error;
              preflightController.abort();
            }
            throw error;
          }
        });

        let prepared;
        try {
          prepared = await Promise.all(preflightTasks);
        } catch (error) {
          await Promise.allSettled(preflightTasks);
          throw preflightFirstError || error;
        }

        const wavePackageReports = prepared.map(item => {
          const report = {
            name: item.pkg.name,
            version: item.pkg.version,
            wave: wave.name,
            status: 'pending',
            reusedExisting: item.existing,
            tagRepaired: false,
            publishMs: 0,
            versionVisibleMs: null,
            tagVisibleMs: null,
            totalPollMs: null,
            sincePublishVisibleMs: null,
            pollAttempts: 0,
            initialLatestPreserved: false,
          };
          packageReports.push(report);
          return { item, report };
        });

        // Phase 2: serial write operations (npm publish or missing dist-tag repair).
        for (const { item, report } of wavePackageReports) {
          const { pkg, file, meta, existing } = item;
          try {
            if (existing) {
              logInfo(`NPM_EXISTING_VERIFIED: ${pkg.name}@${pkg.version}`);
              if (meta['dist-tags']?.[policy.npmTag] !== pkg.version) {
                const writeStartMs = now();
                run('npm', ['dist-tag', 'add', `${pkg.name}@${pkg.version}`, policy.npmTag], { stdio: 'inherit' });
                const writeEndMs = now();
                item.tagRepaired = true;
                report.tagRepaired = true;
                item.publishMs = Math.max(0, writeEndMs - writeStartMs);
                item.publishedAtMs = writeEndMs;
              } else {
                item.publishMs = 0;
                item.publishedAtMs = now();
              }
            } else {
              const writeStartMs = now();
              run('npm', ['publish', file, '--access', 'public', '--tag', policy.npmTag, '--ignore-scripts'], {
                stdio: 'inherit',
              });
              const writeEndMs = now();
              item.publishMs = Math.max(0, writeEndMs - writeStartMs);
              item.publishedAtMs = writeEndMs;
            }
            report.publishMs = item.publishMs;
            report.status = existing ? (item.tagRepaired ? 'repaired' : 'existing') : 'published';
            logInfo(
              `NPM_PACKAGE_PUBLISHED: wave=${wave.name} pkg=${pkg.name}@${pkg.version} reusedExisting=${existing} tagRepaired=${item.tagRepaired} publishMs=${item.publishMs}`,
            );
          } catch (error) {
            report.status = 'failed';
            report.error = error instanceof Error ? error.message : String(error);
            throw error;
          }
        }

        // Phase 3: concurrent visibility polling and tag verification with wave-level abort.
        const waitController = new AbortController();
        let waitFirstError = null;
        const waitTasks = wavePackageReports.map(async ({ item, report }) => {
          const { pkg, meta, existing, tagRepaired, publishMs, publishedAtMs } = item;
          try {
            const visibility = await waitForPublishedPackage({
              pkg,
              policy,
              registryOrigin,
              fetchImpl,
              timeoutMs,
              requestTimeoutMs,
              backoffMs,
              now,
              sleep,
              signal: waitController.signal,
              publishedAtMs,
            });
            report.versionVisibleMs = visibility.versionVisibleMs;
            report.tagVisibleMs = visibility.tagVisibleMs;
            report.totalPollMs = visibility.totalPollMs;
            report.sincePublishVisibleMs = visibility.sincePublishVisibleMs;
            report.pollAttempts = visibility.pollAttempts;
            const { initialLatestPreserved } = assertPublishedTags({
              pkg,
              policy,
              meta,
              tags: visibility.tags,
              logInfo,
            });
            report.status = 'visible';
            report.initialLatestPreserved = initialLatestPreserved;
            logInfo(
              `NPM_PACKAGE_VISIBLE: wave=${wave.name} pkg=${pkg.name}@${pkg.version} publishMs=${publishMs} versionVisibleMs=${visibility.versionVisibleMs} tagVisibleMs=${visibility.tagVisibleMs} totalPollMs=${visibility.totalPollMs} sincePublishVisibleMs=${visibility.sincePublishVisibleMs} pollAttempts=${visibility.pollAttempts} reusedExisting=${existing} tagRepaired=${tagRepaired}`,
            );
          } catch (error) {
            if (!waitFirstError) {
              waitFirstError = error;
              waitController.abort();
            }
            if (error?.diagnostics) {
              report.pollAttempts = error.diagnostics.pollAttempts;
              report.versionVisibleMs = error.diagnostics.versionVisibleMs;
              report.totalPollMs = error.diagnostics.totalPollMs;
              report.timeoutStage = error.diagnostics.stage;
              report.lastObservedTag = error.diagnostics.lastObservedTag;
            }
            if (
              waitController.signal.aborted &&
              error !== waitFirstError &&
              (error?.name === 'AbortError' || error === waitController.signal.reason)
            ) {
              report.status = 'aborted';
            } else {
              report.status = 'failed';
              report.error = error instanceof Error ? error.message : String(error);
            }
            throw error;
          }
        });

        try {
          await Promise.all(waitTasks);
        } catch (error) {
          await Promise.allSettled(waitTasks);
          throw waitFirstError || error;
        }

        const waveDurationMs = Math.max(0, now() - waveStartedAtMs);
        const slowest = wavePackageReports.reduce((best, { report }) => {
          if (!best) return report;
          const bestMs = best.sincePublishVisibleMs ?? best.totalPollMs ?? 0;
          const curMs = report.sincePublishVisibleMs ?? report.totalPollMs ?? 0;
          return curMs > bestMs ? report : best;
        }, null);

        waveReport.status = 'passed';
        waveReport.durationMs = waveDurationMs;
        waveReport.slowest = slowest
          ? {
              name: slowest.name,
              version: slowest.version,
              sincePublishVisibleMs: slowest.sincePublishVisibleMs,
              totalPollMs: slowest.totalPollMs,
              pollAttempts: slowest.pollAttempts,
            }
          : null;

        logInfo(
          `NPM_WAVE_DONE: wave=${waveNumber}/${waves.length} name=${wave.name} packages=${wave.packages.length} durationMs=${waveDurationMs} slowest=${slowest ? `${slowest.name}@${slowest.version}(${slowest.sincePublishVisibleMs}ms)` : 'none'}`,
        );
      } catch (error) {
        waveReport.status = 'failed';
        waveReport.durationMs = Math.max(0, now() - waveStartedAtMs);
        throw error;
      }
    }

    status = 'passed';
    logInfo(`NPM_PUBLICATION_PASS: ${manifest.packages.length} packages ${policy.version} (${policy.npmTag})`);
  } catch (error) {
    status = 'failed';
    failureError = error instanceof Error ? error.message : String(error);
    throw error;
  } finally {
    const finishedAtMs = now();
    receipt = {
      schema: RECEIPT_SCHEMA,
      status,
      version: policy.version,
      commit: manifest.commit,
      npmTag: policy.npmTag,
      prerelease: policy.prerelease,
      registry: registryOrigin,
      startedAt,
      finishedAt: new Date(finishedAtMs).toISOString(),
      durationMs: Math.max(0, finishedAtMs - startedAtMs),
      waves: waveReports,
      packages: packageReports,
      ...(failureError ? { error: failureError } : {}),
    };
    if (receiptPath) {
      try {
        writeJson(receiptPath, receipt);
      } catch (receiptError) {
        const detail = receiptError instanceof Error ? receiptError.message : String(receiptError);
        logError(`NPM_RECEIPT_WRITE_FAILED: path=${receiptPath} error=${detail}`);
      }
    }
  }

  return receipt;
}
