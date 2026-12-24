import assert from 'node:assert/strict';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

export const REGISTRY = 'ghcr.io/3akhp/prts-mcp';
export const PLATFORMS = Object.freeze([
  Object.freeze(['linux-x64', 'amd64']),
  Object.freeze(['linux-arm64', 'arm64']),
]);
export const SHA256_DIGEST_RE = /^sha256:[0-9a-f]{64}$/;
export const SINGLE_IMAGE_MANIFEST_MEDIA_TYPES = new Set([
  'application/vnd.docker.distribution.manifest.v2+json',
  'application/vnd.oci.image.manifest.v1+json',
]);
export const DEFAULT_READBACK_DELAYS_MS = Object.freeze([1000, 2000, 4000, 8000]);
export const DEFAULT_READ_TIMEOUT_MS = 60_000;

const AUTH_ERROR_RE = new RegExp(
  [
    '\\b(?:unauthorized|unauthenticated|forbidden|denied|access\\s+denied|permission\\s+denied|authentication\\s+required|no\\s+basic\\s+auth\\s+credentials|insufficient_scope|token\\s+expired|bad\\s+credentials|failed\\s+to\\s+authorize)\\b',
    '\\bmay\\s+require\\s+[\'"]?docker\\s+login[\'"]?',
    '\\b(?:http(?:\\/[0-9.]+)?\\s+|status(?:\\s+code)?[:=\\s]+)(?:401|403)\\b',
    '\\b(?:401\\s+unauthorized|403\\s+forbidden)\\b',
  ].join('|'),
  'i',
);

const CLI_OR_LOCAL_ERROR_RE = new RegExp(
  [
    '\\b(?:command\\s+not\\s+found|file\\s+not\\s+found|executable\\s+file\\s+not\\s+found|no\\s+such\\s+file\\s+or\\s+directory)\\b',
    '\\b(?:unknown\\s+(?:flag|shorthand\\s+flag|command)|flag\\s+needs\\s+an\\s+argument|requires\\s+(?:at\\s+least|exactly)\\s+\\d+\\s+argument|invalid\\s+(?:reference\\s+format|argument|template|digest))\\b',
    '\\busage:(?:\\s|$)',
    '\\b(?:cannot\\s+connect\\s+to\\s+the\\s+docker\\s+daemon|is\\s+the\\s+docker\\s+daemon\\s+running|is\\s+not\\s+a\\s+docker\\s+command)\\b',
    '(?:x509:|tls:|\\bcertificate\\s+(?:signed\\s+by|has\\s+expired|is\\s+not\\s+valid|verify\\s+failed)\\b)',
    '\\b(?:manifest[_\\s]+invalid|digest[_\\s]+invalid)\\b',
    '\\b(?:http(?:\\/[0-9.]+)?\\s+|status(?:\\s+code)?[:=\\s]+)400\\b',
    '\\b400\\s+bad\\s+request\\b',
  ].join('|'),
  'i',
);

const TRANSIENT_ERROR_RE = new RegExp(
  [
    '\\b(?:connection\\s+reset(?:\\s+by\\s+peer)?|broken\\s+pipe|unexpected\\s+eof|i\\/o\\s+timeout|client\\.timeout|context\\s+deadline\\s+exceeded|timed?\\s*out|temporary\\s+failure\\s+in\\s+name\\s+resolution|try\\s+again|connection\\s+closed|service\\s+temporarily\\s+unavailable)\\b',
    ':\\s*eof\\b',
    '\\b(?:http(?:\\/[0-9.]+)?\\s+|status(?:\\s+code)?[:=\\s]+)(?:429|500|502|503|504)\\b',
    '\\b(?:429\\s+too\\s+many\\s+requests|too\\s+many\\s+requests|500\\s+internal\\s+server\\s+error|502\\s+bad\\s+gateway|503\\s+service\\s+unavailable|504\\s+gateway\\s+timeout)\\b',
  ].join('|'),
  'i',
);

const ABSENT_ERROR_RE = new RegExp(
  [
    '\\bmanifest[_\\s]+unknown\\b',
    '\\bname[_\\s]+unknown\\b',
    '\\bmanifest\\s+for\\s+\\S+\\s+not\\s+found\\b',
    '\\b404\\s+not\\s+found\\b',
    '(?:^|[\\s"\'(\\[])[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+(?::\\d+)?\\/[a-z0-9._/-]+(?:(?::[a-zA-Z0-9_.-]+)|(?:@sha256:[0-9a-f]{64})):\\s*not\\s+found\\b',
  ].join('|'),
  'i',
);

const CLI_ERROR_CODES = new Set(['ENOENT', 'EACCES', 'EINVAL']);
const TRANSIENT_ERROR_CODES = new Set([
  'ETIMEDOUT',
  'ECONNRESET',
  'EPIPE',
  'EAI_AGAIN',
  'ENETUNREACH',
  'EHOSTUNREACH',
]);

export class DockerReadbackError extends Error {
  constructor(category, message, { retryable = false, cause } = {}) {
    super(message, cause ? { cause } : undefined);
    this.name = 'DockerReadbackError';
    this.category = category;
    this.retryable = retryable;
  }
}

export function isValidSha256Digest(value) {
  return typeof value === 'string' && SHA256_DIGEST_RE.test(value);
}

export function assertValidSha256Digest(value, label) {
  if (!isValidSha256Digest(value)) {
    throw new DockerReadbackError(
      'malformed',
      `Invalid sha256 digest for ${label}: ${JSON.stringify(value)}`,
    );
  }
  return value;
}

export function commandErrorText(error) {
  const parts = [];
  if (error && typeof error === 'object') {
    const stderr = error.stderr == null ? '' : String(error.stderr).trim();
    const stdout = error.stdout == null ? '' : String(error.stdout).trim();
    const message = error.message == null ? '' : String(error.message).trim();
    if (stderr) parts.push(stderr);
    if (stdout) parts.push(stdout);
    if (parts.length === 0 && message) parts.push(message);
  } else if (error != null) {
    const text = String(error).trim();
    if (text) parts.push(text);
  }
  return parts.join('\n');
}

export function classifyRegistryError(error) {
  const message = commandErrorText(error);
  const code = error && typeof error === 'object' ? error.code : undefined;

  if (AUTH_ERROR_RE.test(message)) {
    return { category: 'auth', message };
  }
  if (CLI_ERROR_CODES.has(code) || CLI_OR_LOCAL_ERROR_RE.test(message)) {
    return { category: 'cli', message };
  }
  if (TRANSIENT_ERROR_CODES.has(code) || TRANSIENT_ERROR_RE.test(message)) {
    return { category: 'transient', message };
  }
  if (ABSENT_ERROR_RE.test(message)) {
    return { category: 'absent', message };
  }
  return { category: 'unknown', message: message || 'empty command error output' };
}

export function parseImageInspect(rawText, ref) {
  if (typeof rawText !== 'string' || rawText.trim().length === 0) {
    throw new DockerReadbackError('malformed', `Empty docker image inspect output for ${ref}`);
  }
  let parsed;
  try {
    parsed = JSON.parse(rawText);
  } catch (cause) {
    throw new DockerReadbackError(
      'malformed',
      `Invalid JSON from docker image inspect for ${ref}: ${cause.message}`,
      { cause },
    );
  }
  if (!Array.isArray(parsed) || parsed.length !== 1) {
    throw new DockerReadbackError(
      'malformed',
      `Unexpected docker image inspect payload for ${ref}: expected single-element array`,
    );
  }
  const entry = parsed[0];
  if (!entry || typeof entry !== 'object' || Array.isArray(entry)) {
    throw new DockerReadbackError(
      'malformed',
      `Unexpected docker image inspect entry for ${ref}: expected object`,
    );
  }
  assertValidSha256Digest(entry.Id, `${ref} image Id`);
  if (typeof entry.Architecture !== 'string' || entry.Architecture.length === 0) {
    throw new DockerReadbackError('malformed', `Missing Architecture in docker image inspect for ${ref}`);
  }
  if (typeof entry.Os !== 'string' || entry.Os.length === 0) {
    throw new DockerReadbackError('malformed', `Missing Os in docker image inspect for ${ref}`);
  }
  return entry;
}

export function assertMatchingArchImage(inspected, expected, label) {
  if (inspected.Id !== expected.imageId) {
    throw new DockerReadbackError(
      'identity_conflict',
      `Immutable version image differs for ${label}: expected Id ${expected.imageId}, got ${inspected.Id}`,
    );
  }
  if (inspected.Architecture !== expected.arch) {
    throw new DockerReadbackError(
      'identity_conflict',
      `Immutable version image differs for ${label}: expected architecture ${expected.arch}, got ${inspected.Architecture}`,
    );
  }
  if (inspected.Os !== 'linux') {
    throw new DockerReadbackError(
      'identity_conflict',
      `Immutable version image differs for ${label}: expected os linux, got ${inspected.Os}`,
    );
  }
}

export function isFloatingDockerTag(tag, policy) {
  assert(
    Array.isArray(policy?.dockerTags) && policy.dockerTags.includes(tag),
    `Unexpected Docker tag outside release policy: ${tag}`,
  );
  return tag !== policy.version;
}

export function validateIndexDocument(rawText, expectedManifests, ref) {
  if (typeof rawText !== 'string' || rawText.trim().length === 0) {
    throw new DockerReadbackError('malformed', `Empty manifest index output for ${ref}`);
  }
  let parsed;
  try {
    parsed = JSON.parse(rawText);
  } catch (cause) {
    throw new DockerReadbackError(
      'malformed',
      `Invalid JSON manifest index for ${ref}: ${cause.message}`,
      { cause },
    );
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed) || !Array.isArray(parsed.manifests)) {
    throw new DockerReadbackError(
      'malformed',
      `Malformed manifest index for ${ref}: expected object with manifests array`,
    );
  }
  if (parsed.manifests.length !== expectedManifests.length) {
    throw new DockerReadbackError(
      'structural',
      `Version manifest for ${ref} must map each verified digest to its actual native architecture: expected ${expectedManifests.length} manifests, got ${parsed.manifests.length}`,
    );
  }

  const actual = [];
  for (const manifest of parsed.manifests) {
    if (!manifest || typeof manifest !== 'object' || Array.isArray(manifest)) {
      throw new DockerReadbackError(
        'structural',
        `Version manifest for ${ref} contains a non-object manifest entry`,
      );
    }
    if (!isValidSha256Digest(manifest.digest)) {
      throw new DockerReadbackError(
        'structural',
        `Version manifest for ${ref} contains invalid digest: ${JSON.stringify(manifest.digest)}`,
      );
    }
    const os = manifest.platform?.os;
    const arch = manifest.platform?.architecture;
    if (typeof os !== 'string' || !os || typeof arch !== 'string' || !arch) {
      throw new DockerReadbackError(
        'structural',
        `Version manifest for ${ref} must map each verified digest to its actual native architecture: missing platform descriptor`,
      );
    }
    actual.push({ os, arch, digest: manifest.digest });
  }

  const key = entry => `${entry.os}/${entry.arch}`;
  const sortedActual = [...actual].sort((a, b) => key(a).localeCompare(key(b)));
  const sortedExpected = [...expectedManifests].sort((a, b) => key(a).localeCompare(key(b)));

  const actualPlatforms = sortedActual.map(key);
  const expectedPlatforms = sortedExpected.map(key);
  if (actualPlatforms.join(',') !== expectedPlatforms.join(',')) {
    throw new DockerReadbackError(
      'structural',
      `Version manifest for ${ref} must map each verified digest to its actual native architecture: expected platforms [${expectedPlatforms.join(', ')}], got [${actualPlatforms.join(', ')}]`,
    );
  }

  if (new Set(sortedActual.map(entry => entry.digest)).size !== sortedActual.length) {
    throw new DockerReadbackError(
      'structural',
      `Version manifest for ${ref} must map each verified digest to its actual native architecture: duplicate digest across platforms`,
    );
  }

  const expectedByPlatform = new Map(sortedExpected.map(entry => [key(entry), entry.digest]));
  const expectedDigestOwner = new Map(sortedExpected.map(entry => [entry.digest, key(entry)]));
  for (const entry of sortedActual) {
    const platform = key(entry);
    const owner = expectedDigestOwner.get(entry.digest);
    if (owner && owner !== platform) {
      throw new DockerReadbackError(
        'structural',
        `Version manifest for ${ref} must map each verified digest to its actual native architecture: digest ${entry.digest} belongs to ${owner}, found under ${platform}`,
      );
    }
  }

  const mismatches = sortedActual.filter(entry => entry.digest !== expectedByPlatform.get(key(entry)));
  if (mismatches.length === 0) {
    return { status: 'match', manifests: sortedActual };
  }

  const summary = mismatches
    .map(entry => `${key(entry)} expected ${expectedByPlatform.get(key(entry))}, got ${entry.digest}`)
    .join('; ');
  return {
    status: 'stale',
    manifests: sortedActual,
    message: `Manifest index for ${ref} still references stale digest(s): ${summary}`,
  };
}

export async function retryReadback({
  operation,
  ref,
  delaysMs = DEFAULT_READBACK_DELAYS_MS,
  sleep = ms => delay(ms),
  log = message => console.error(message),
  attemptFn,
}) {
  const maxAttempts = delaysMs.length + 1;
  for (let attempt = 1; attempt <= maxAttempts; attempt++) {
    try {
      return await attemptFn(attempt, maxAttempts);
    } catch (error) {
      const readbackError = error instanceof DockerReadbackError
        ? error
        : new DockerReadbackError('unknown', commandErrorText(error) || String(error), { cause: error });
      if (!readbackError.retryable) {
        throw new DockerReadbackError(
          readbackError.category,
          `${operation} failed for ${ref} on attempt ${attempt}/${maxAttempts} [${readbackError.category}]: ${readbackError.message}`,
          { retryable: false, cause: readbackError },
        );
      }
      if (attempt === maxAttempts) {
        throw new DockerReadbackError(
          readbackError.category,
          `${operation} exhausted ${maxAttempts}/${maxAttempts} attempts for ${ref} [${readbackError.category}]: ${readbackError.message}`,
          { retryable: false, cause: readbackError },
        );
      }
      const waitMs = delaysMs[attempt - 1];
      log(
        `DOCKER_READBACK_RETRY: op=${operation} target=${ref} attempt=${attempt}/${maxAttempts} category=${readbackError.category} waitMs=${waitMs} reason=${readbackError.message.replace(/\s+/g, ' ').trim()}`,
      );
      await sleep(waitMs);
    }
  }
}

export function probeRemoteArchImage({ run, remote, arch, expected, readTimeoutMs = DEFAULT_READ_TIMEOUT_MS }) {
  try {
    run('docker', ['pull', '--platform', `linux/${arch}`, remote], { stdio: 'pipe', timeout: readTimeoutMs });
  } catch (error) {
    const classified = classifyRegistryError(error);
    if (classified.category === 'absent') {
      return { state: 'absent', reason: classified.message };
    }
    return {
      state: 'error',
      category: classified.category,
      error: new DockerReadbackError(
        classified.category,
        `Pre-write pull failed for ${remote} [${classified.category}]: ${classified.message}`,
        { cause: error },
      ),
    };
  }

  try {
    const raw = run('docker', ['image', 'inspect', remote], { stdio: 'pipe', timeout: readTimeoutMs });
    const inspected = parseImageInspect(raw, remote);
    assertMatchingArchImage(inspected, expected, remote);
    return { state: 'found', value: inspected };
  } catch (error) {
    if (error instanceof DockerReadbackError) {
      return { state: 'error', category: error.category, error };
    }
    const classified = classifyRegistryError(error);
    return {
      state: 'error',
      category: classified.category,
      error: new DockerReadbackError(
        classified.category,
        `Pre-write inspect failed for ${remote} [${classified.category}]: ${classified.message}`,
        { cause: error },
      ),
    };
  }
}

export function parseSingleImageDescriptor(rawText, ref) {
  const trimmed = typeof rawText === 'string' ? rawText.trim() : '';
  const parts = trimmed ? trimmed.split(/\s+/) : [];
  if (parts.length !== 2) {
    throw new DockerReadbackError(
      'malformed',
      `Unexpected manifest descriptor for ${ref}: expected "<mediaType> <digest>", got ${JSON.stringify(trimmed)}`,
    );
  }
  const [mediaType, digest] = parts;
  if (!SINGLE_IMAGE_MANIFEST_MEDIA_TYPES.has(mediaType)) {
    throw new DockerReadbackError(
      'structural',
      `Expected single-architecture image manifest for ${ref}, got mediaType ${JSON.stringify(mediaType)}`,
    );
  }
  assertValidSha256Digest(digest, `remote manifest ${ref}`);
  return { mediaType, digest };
}

export function readAndBindArchDigestOnce({
  run,
  registry = REGISTRY,
  remote,
  arch,
  expected,
  allowTransientRetry = false,
  readTimeoutMs = DEFAULT_READ_TIMEOUT_MS,
}) {
  let descriptorRaw;
  try {
    descriptorRaw = run(
      'docker',
      ['buildx', 'imagetools', 'inspect', remote, '--format', '{{.Manifest.MediaType}} {{.Manifest.Digest}}'],
      {
        stdio: 'pipe',
        timeout: readTimeoutMs,
      },
    );
  } catch (error) {
    const classified = classifyRegistryError(error);
    const retryable = allowTransientRetry && (classified.category === 'absent' || classified.category === 'transient');
    throw new DockerReadbackError(
      classified.category,
      `Failed to read remote manifest digest for ${remote}: ${classified.message}`,
      { retryable, cause: error },
    );
  }

  const { digest } = parseSingleImageDescriptor(descriptorRaw, remote);

  const digestRef = `${registry}@${digest}`;
  try {
    run('docker', ['pull', '--platform', `linux/${arch}`, digestRef], {
      stdio: 'pipe',
      timeout: readTimeoutMs,
    });
  } catch (error) {
    const classified = classifyRegistryError(error);
    const retryable = allowTransientRetry && (classified.category === 'absent' || classified.category === 'transient');
    throw new DockerReadbackError(
      classified.category,
      `Failed to verify remote manifest digest ${digestRef} via pull: ${classified.message}`,
      { retryable, cause: error },
    );
  }

  let inspectRaw;
  try {
    inspectRaw = run('docker', ['image', 'inspect', digestRef], {
      stdio: 'pipe',
      timeout: readTimeoutMs,
    });
  } catch (error) {
    const classified = classifyRegistryError(error);
    throw new DockerReadbackError(
      classified.category,
      `Failed to inspect pulled digest image ${digestRef}: ${classified.message}`,
      { retryable: false, cause: error },
    );
  }

  const pulled = parseImageInspect(inspectRaw, digestRef);
  assertMatchingArchImage(pulled, expected, `${remote} (${digestRef})`);
  if (!Array.isArray(pulled.RepoDigests) || !pulled.RepoDigests.includes(digestRef)) {
    throw new DockerReadbackError(
      'identity_conflict',
      `Pulled image ${digestRef} RepoDigests does not bind ${digestRef}`,
      { retryable: false },
    );
  }
  return digest;
}

export function probeRemoteIndex({ run, ref, expectedManifests, readTimeoutMs = DEFAULT_READ_TIMEOUT_MS }) {
  let raw;
  try {
    raw = run('docker', ['buildx', 'imagetools', 'inspect', ref, '--raw'], {
      stdio: 'pipe',
      timeout: readTimeoutMs,
    });
  } catch (error) {
    const classified = classifyRegistryError(error);
    if (classified.category === 'absent') {
      return { state: 'absent', reason: classified.message };
    }
    return {
      state: 'error',
      category: classified.category,
      error: new DockerReadbackError(
        classified.category,
        `Pre-write index inspect failed for ${ref} [${classified.category}]: ${classified.message}`,
        { cause: error },
      ),
    };
  }

  try {
    const validated = validateIndexDocument(raw, expectedManifests, ref);
    if (validated.status === 'match') {
      return { state: 'found', value: validated.manifests };
    }
    return {
      state: 'error',
      category: 'conflict',
      error: new DockerReadbackError(
        'conflict',
        `Immutable version manifest conflict for ${ref}: ${validated.message}`,
      ),
    };
  } catch (error) {
    const readbackError = error instanceof DockerReadbackError
      ? error
      : new DockerReadbackError('malformed', String(error), { cause: error });
    return { state: 'error', category: readbackError.category, error: readbackError };
  }
}

export function readAndVerifyIndexOnce({
  run,
  ref,
  expectedManifests,
  allowStaleDigest = false,
  readTimeoutMs = DEFAULT_READ_TIMEOUT_MS,
}) {
  let raw;
  try {
    raw = run('docker', ['buildx', 'imagetools', 'inspect', ref, '--raw'], {
      stdio: 'pipe',
      timeout: readTimeoutMs,
    });
  } catch (error) {
    const classified = classifyRegistryError(error);
    const retryable = classified.category === 'absent' || classified.category === 'transient';
    throw new DockerReadbackError(
      classified.category,
      `Failed to read manifest index for ${ref}: ${classified.message}`,
      { retryable, cause: error },
    );
  }

  const validated = validateIndexDocument(raw, expectedManifests, ref);
  if (validated.status === 'match') {
    return validated.manifests;
  }
  if (allowStaleDigest) {
    throw new DockerReadbackError('stale_digest', validated.message, { retryable: true });
  }
  throw new DockerReadbackError(
    'conflict',
    `Immutable version manifest conflict for ${ref}: ${validated.message}`,
    { retryable: false },
  );
}

export async function publishDocker({
  directory,
  manifest,
  policy,
  readJson,
  run,
  registry = REGISTRY,
  delaysMs = DEFAULT_READBACK_DELAYS_MS,
  sleep = ms => delay(ms),
  readTimeoutMs = DEFAULT_READ_TIMEOUT_MS,
  logInfo = message => console.log(message),
  logError = message => console.error(message),
}) {
  assert(
    Array.isArray(policy?.dockerTags) && policy.dockerTags[0] === policy.version,
    'Release policy must place the immutable version tag first in dockerTags',
  );

  // Phase 1: load, audit, and preflight BOTH single-architecture images before any push.
  const prepared = [];
  for (const [id, arch] of PLATFORMS) {
    const receipt = readJson(join(directory, `${id}-image.json`));
    assert.equal(receipt.commit, manifest.commit);
    assertValidSha256Digest(receipt.imageId, `${id} receipt imageId`);
    assert(typeof receipt.image === 'string' && receipt.image.length > 0, `Missing image tag in ${id}-image.json`);

    const file = join(directory, `prts-mcp-${policy.version}-${id}.docker.tar.gz`);
    run('docker', ['load', '--input', file], { stdio: 'inherit' });
    const actual = parseImageInspect(
      run('docker', ['image', 'inspect', receipt.image], { stdio: 'pipe', timeout: readTimeoutMs }),
      receipt.image,
    );
    assertMatchingArchImage(actual, { imageId: receipt.imageId, arch }, receipt.image);

    const remote = `${registry}:${policy.version}-${id}`;
    const expected = { imageId: actual.Id, arch };
    const preflight = probeRemoteArchImage({ run, remote, arch, expected, readTimeoutMs });
    if (preflight.state === 'error') {
      throw preflight.error;
    }

    let existingDigest;
    if (preflight.state === 'found') {
      // Reuse path: bind digest without post-write absent retries before any push occurs.
      existingDigest = readAndBindArchDigestOnce({
        run,
        registry,
        remote,
        arch,
        expected,
        allowTransientRetry: false,
        readTimeoutMs,
      });
      logInfo(`DOCKER_EXISTING_VERIFIED: ${remote} (${existingDigest})`);
    } else {
      logInfo(`DOCKER_PREFLIGHT_ABSENT: ${remote}`);
    }

    prepared.push({ id, arch, receipt, expected, remote, preflight, existingDigest });
  }

  // Phase 2: push only absent single-architecture images and bind their remote manifest digests.
  const sources = [];
  const digests = [];
  for (const item of prepared) {
    let digest = item.existingDigest;
    if (!digest) {
      run('docker', ['tag', item.receipt.image, item.remote]);
      run('docker', ['push', item.remote], { stdio: 'inherit' });
      digest = await retryReadback({
        operation: 'post-push digest readback',
        ref: item.remote,
        delaysMs,
        sleep,
        log: logError,
        attemptFn: () =>
          readAndBindArchDigestOnce({
            run,
            registry,
            remote: item.remote,
            arch: item.arch,
            expected: item.expected,
            allowTransientRetry: true,
            readTimeoutMs,
          }),
      });
    }
    sources.push(`${registry}@${digest}`);
    digests.push(digest);
  }

  const expectedManifests = [
    { os: 'linux', arch: 'amd64', digest: digests[0] },
    { os: 'linux', arch: 'arm64', digest: digests[1] },
  ];

  // Phase 3: verify or create multi-arch index tags.
  for (const tag of policy.dockerTags) {
    const ref = `${registry}:${tag}`;
    const floating = isFloatingDockerTag(tag, policy);
    if (!floating) {
      const preflight = probeRemoteIndex({ run, ref, expectedManifests, readTimeoutMs });
      if (preflight.state === 'error') {
        throw preflight.error;
      }
      if (preflight.state === 'found') {
        logInfo(`DOCKER_INDEX_EXISTING_VERIFIED: ${ref}`);
        continue;
      }
    }

    run('docker', ['buildx', 'imagetools', 'create', '--tag', ref, ...sources], { stdio: 'inherit' });
    await retryReadback({
      operation: floating ? 'floating tag index readback' : 'immutable tag index readback',
      ref,
      delaysMs,
      sleep,
      log: logError,
      attemptFn: () =>
        readAndVerifyIndexOnce({
          run,
          ref,
          expectedManifests,
          allowStaleDigest: floating,
          readTimeoutMs,
        }),
    });
  }

  logInfo(`DOCKER_PUBLICATION_PASS: ${policy.version} both verified native architectures`);
  return { sources, digests };
}
