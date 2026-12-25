import { join } from 'node:path';
import { verifiedSnapshot } from './verify-snapshot.mjs';
import { root, json, run, sha } from './common.mjs';
import { publishNpm } from './npm-publication.mjs';

const { directory, manifest, policy } = verifiedSnapshot();
if (process.env.RUST_NPM_PUBLISH_ENABLED !== 'true') {
  throw new Error('npm publication requires maintainer identity setup and enablement');
}

await publishNpm({
  directory,
  manifest,
  policy,
  run,
  sha,
  writeJson: json,
  receiptPath: join(root, 'artifacts/npm-publication.json'),
});
