import { verifiedSnapshot } from './verify-snapshot.mjs';
import { readJson, run } from './common.mjs';
import { publishDocker } from './docker-publication.mjs';

const { directory, manifest, policy } = verifiedSnapshot();
await publishDocker({ directory, manifest, policy, readJson, run });
