import assert from 'node:assert/strict';
import { cpSync, mkdirSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { createHash } from 'node:crypto';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { root, version, targets, packageNames, verifyVersion, verifyBundle, verifyNpmEvidence, verifyDockerEvidence, zipMemberPattern, readJson, json, sha, run } from './common.mjs';
import { readNativeArchivePypiInventory, verifyPypi } from '../pypi/evidence.mjs';
import { prepareGithubAssets } from './github-assets.mjs';

export function normalizeMsrvVersion(raw) {
  assert.equal(typeof raw, 'string', 'Cargo.toml: missing [package] rust-version');
  const trimmed = raw.trim();
  const normalized = /^\d+\.\d+$/.test(trimmed) ? `${trimmed}.0` : trimmed;
  assert.match(normalized, /^\d+\.\d+\.\d+$/, `Cargo.toml: invalid rust-version "${raw}"`);
  return normalized;
}

export function readMsrvVersion(repoRoot = root) {
  const cargoToml = readFileSync(join(repoRoot, 'Cargo.toml'), 'utf8');
  const packageSection = cargoToml.split(/^\[package\][ \t]*\r?$/m)[1]?.split(/^\[/m)[0] ?? '';
  const raw = packageSection.match(/^rust-version\s*=\s*"([^"]+)"/m)?.[1];
  return normalizeMsrvVersion(raw);
}

export function verifyMsrvCoverage(buildsByPlatform, targetMap = targets, expectedMsrv = readMsrvVersion()) {
  const msrv = normalizeMsrvVersion(expectedMsrv);
  const targetEntries = Object.entries(targetMap);
  assert(targetEntries.length > 0, 'Target map must not be empty');
  const getBuild = id => (buildsByPlatform instanceof Map
    ? buildsByPlatform.get(id)
    : (Object.hasOwn(buildsByPlatform ?? {}, id) ? buildsByPlatform[id] : undefined));
  const verifiedRepresentatives = new Set();

  for (const [id, target] of targetEntries) {
    assert(typeof target?.os === 'string' && target.os.length > 0, `Target ${id} must declare non-empty os`);
    assert.equal(typeof target?.msrvCheck, 'boolean', `Target ${id} must declare boolean msrvCheck`);
    const build = getBuild(id);
    assert(build && typeof build === 'object', `Missing BUILD.json for platform ${id}`);
    if (target.msrvCheck) {
      assert.equal(target.msrvCoveredBy ?? null, null,
        `Representative target ${id} must not declare msrvCoveredBy`);
      assert.equal(build.minimumRustChecked, msrv,
        `Platform ${id} must verify MSRV ${msrv} (got ${JSON.stringify(build.minimumRustChecked)})`);
      assert.equal(build.msrvCoveredBy, null,
        `Platform ${id} checked MSRV directly and must record msrvCoveredBy: null`);
      verifiedRepresentatives.add(id);
    }
  }

  for (const [id, target] of targetEntries) {
    if (target.msrvCheck) continue;
    const coverId = target.msrvCoveredBy;
    assert(typeof coverId === 'string' && coverId.length > 0,
      `Platform ${id} with msrvCheck=false must declare msrvCoveredBy`);
    assert.notEqual(coverId, id, `Platform ${id} cannot cover its own MSRV`);
    assert(Object.hasOwn(targetMap, coverId),
      `Platform ${id} references unknown msrvCoveredBy target ${coverId}`);
    assert.equal(targetMap[coverId].msrvCheck, true,
      `Platform ${id} msrvCoveredBy target ${coverId} must have msrvCheck: true`);
    assert.equal(targetMap[coverId].os, target.os,
      `Platform ${id} (${target.os}) cannot delegate MSRV coverage across OS families to ${coverId} (${targetMap[coverId].os})`);
    const build = getBuild(id);
    assert.equal(build.minimumRustChecked, null,
      `Platform ${id} skipped MSRV check and must record minimumRustChecked: null`);
    assert.equal(build.msrvCoveredBy, coverId,
      `Platform ${id} BUILD.json msrvCoveredBy must match declared ${coverId}`);
    assert(verifiedRepresentatives.has(coverId),
      `Platform ${id} relies on ${coverId} for MSRV coverage, but ${coverId} was not verified in this snapshot`);
  }

  assert(verifiedRepresentatives.size > 0, 'At least one platform must directly verify MSRV');
  return { msrv, verifiedRepresentatives: [...verifiedRepresentatives] };
}

export function selectPlatformAttempt(inputDir, platformId, target) {
  const directories = new Set(readdirSync(inputDir, { withFileTypes: true })
    .filter(entry => entry.isDirectory()).map(entry => entry.name));
  // Require a candidate at the highest observed attempt, even if only a
  // diagnostic upload survived a later failure. Never fall back or mix runs.
  let attempt = 0;
  for (const name of directories) {
    const match = /^(?:candidate|pypi|npm|docker|native)-(.+?)-attempt-(.*)$/s.exec(name);
    if (!match || match[1] !== platformId) continue;
    const suffix = match[2];
    assert(/^[1-9]\d*$/.test(suffix) && Number.isSafeInteger(Number(suffix)),
      `Invalid artifact attempt: ${name}`);
    attempt = Math.max(attempt, Number(suffix));
  }

  const suffix = attempt ? `-attempt-${attempt}` : '';
  const required = kind => {
    const name = `${kind}-${platformId}${suffix}`;
    assert(directories.has(name), `Missing ${name} artifact for ${platformId} attempt ${attempt}`);
    return join(inputDir, name);
  };
  return {
    attempt,
    candidateDir: required('candidate'),
    pypiDir: required('pypi'),
    npmDir: required('npm'),
    dockerDir: target.os === 'linux' ? required('docker') : undefined,
  };
}

export function collectRelease(inputDir = resolve(process.argv[2] ?? join(root,'artifacts/incoming'))) {
  verifyVersion();
  const msrvVersion = readMsrvVersion();
  const input = resolve(inputDir);
  const output = join(root,'artifacts/release');
  const commit = run('git',['rev-parse','HEAD']).trim();
  assert.equal(run('git',['status','--porcelain']).trim(),'','Release collection requires a clean source');
  rmSync(output,{recursive:true,force:true});mkdirSync(output,{recursive:true});
  const inventory=[], packages=new Map(), platforms=[], packedBuilds=new Map();
  const attempts = [];
  const safe = name => {assert(name && !/[\\/]/.test(name) && name!=='.' && name!=='..');return name;};
  function retain(path, name, kind) {
    safe(name);const digest=sha(path);assert(!inventory.some(f=>f.filename===name),'Duplicate release filename');
    cpSync(path,join(output,name));inventory.push({filename:name,sha256:digest,kind});return digest;
  }
  for(const [id,target]of Object.entries(targets)){
    const selected = selectPlatformAttempt(input, id, target);
    const { candidateDir: dir, pypiDir, dockerDir } = selected;
    if (selected.attempt) attempts.push(`${id}=${selected.attempt}`);
    const candidate=readJson(join(dir,'candidate.json')), evidence=readJson(join(dir,'candidate-evidence.json'));
    assert.equal(candidate.platform,id);assert.equal(candidate.version,version);assert.equal(candidate.commit,commit);
    assert.equal(evidence.commit,commit);assert.equal(evidence.platform,id);assert.equal(evidence.version,version);assert.equal(evidence.native,true);
    assert.equal(evidence.arch,target.arch);assert.equal(evidence.checks.length,3);assert.equal(evidence.archiveSha256,candidate.sha256);
    const archive=join(dir,safe(candidate.filename));assert.equal(sha(archive),candidate.sha256);
    assert.equal(readFileSync(archive+'.sha256','utf8').trim(),`${candidate.sha256}  ${candidate.filename}`);
    const zipEntries = candidate.filename.endsWith('.zip') ? run('unzip',['-Z1',archive]).trim().split('\n') : null;
    const nativeJson = name => JSON.parse(zipEntries
      ? run('unzip',['-p',archive,zipMemberPattern(zipEntries,name)]) : run('tar',['-xOzf',archive,`./${name}`]));
    const packedCandidate=nativeJson('CANDIDATE.json'), packedBuild=nativeJson('BUILD.json');
    assert.equal(packedCandidate.commit,commit);assert.equal(packedCandidate.version,version);assert.equal(packedCandidate.platform,id);
    assert.equal(packedBuild.commit,commit);assert.equal(packedBuild.version,version);assert.equal(packedBuild.platform,id);assert.equal(packedBuild.dirty,false);
    packedBuilds.set(id,packedBuild);
    verifyBundle(nativeJson('data/BUNDLE.json'));verifyBundle(packedCandidate.dataBundle);
    retain(archive,candidate.filename,'native-candidate');retain(archive+'.sha256',candidate.filename+'.sha256','checksum');
    retain(join(dir,'candidate.json'),`${id}-candidate.json`,'evidence');retain(join(dir,'candidate-evidence.json'),`${id}-candidate-evidence.json`,'evidence');
    platforms.push({platform:id,sha256:candidate.sha256,checks:evidence.checks});
    const nativePypi = readNativeArchivePypiInventory(archive, target.os, zipEntries);
    const wheel = verifyPypi(
      pypiDir,id,version,commit,
      nativePypi.nativeSha256,nativePypi.managementSha256,
      nativePypi.licenseFiles,nativePypi.thirdPartySha256
    );
    retain(join(pypiDir,'wheels',wheel.filename),wheel.filename,'pypi');
    retain(join(pypiDir,'package.json'),`${id}-pypi-package.json`,'evidence');
    retain(join(pypiDir,'pypi-evidence.json'),`${id}-pypi-evidence.json`,'evidence');
    // upload-artifact preserves npm/{id} and native/{id} beneath their common artifacts/ root.
    const npmDir=join(selected.npmDir,'npm',id), npm=readJson(join(npmDir,'packages.json')), npmEvidence=readJson(join(npmDir,'npm-evidence.json'));
    assert.equal(npm.version,version);assert.equal(npm.platform,id);assert.equal(npm.nativeBuild.commit,commit);assert.equal(npm.nativeBuild.dirty,false);
    assert.equal(npm.nativeBuild.version,version);verifyBundle(npm.dataBundle);
    verifyNpmEvidence(npm,npmEvidence,id);
    const expected=[`@3akhp/prts-mcp-${id}`,'@3akhp/prts-mcp-data','@3akhp/prts-mcp-runtime','prts-mcp','prts-mcp-ts'];
    assert.deepEqual(npm.packages.map(p=>p.name).sort(),expected.sort());
    for(const p of npm.packages){
      assert.equal(p.version,version);const tarball=join(npmDir,'tarballs',safe(p.filename));assert.equal(sha(tarball),p.sha256);
      assert.equal('sha512-'+createHash('sha512').update(readFileSync(tarball)).digest('base64'),p.integrity);
      if(packages.has(p.name)){assert.equal(packages.get(p.name).sha256,p.sha256,'Shared npm tarballs differ across native runners');continue;}
      const extract = file=>JSON.parse(run('tar',['-xOzf',tarball,`package/${file}`]));
      const meta=extract('package.json');assert.equal(meta.name,p.name);assert.equal(meta.version,version);
      assert.equal(meta.repository.url,'https://github.com/3aKHP/prts-mcp.git');
      if(p.name===`@3akhp/prts-mcp-${id}`){
        const build=extract('BUILD.json');assert.equal(build.commit,commit);assert.equal(build.dirty,false);assert.equal(build.version,version);assert.equal(build.platform,id);
        assert.equal(build.minimumRustChecked,packedBuild.minimumRustChecked);assert.equal(build.msrvCoveredBy,packedBuild.msrvCoveredBy);
        assert.deepEqual(meta.os,[target.os]);assert.deepEqual(meta.cpu,[target.arch]);
      }else if(p.name==='@3akhp/prts-mcp-data')verifyBundle(extract('data/BUNDLE.json'));
      else if(p.name==='@3akhp/prts-mcp-runtime'){
        assert.deepEqual(meta.dependencies,{'@3akhp/prts-mcp-data':version});
        assert.deepEqual(meta.optionalDependencies,Object.fromEntries(Object.keys(targets).map(t=>[`@3akhp/prts-mcp-${t}`,version])));
      }else assert.deepEqual(meta.dependencies,{'@3akhp/prts-mcp-runtime':version});
      retain(tarball,p.filename,'npm');packages.set(p.name,p);
    }
    retain(join(npmDir,'npm-evidence.json'),`${id}-npm-evidence.json`,'evidence');
    if(target.os==='linux'){
      const image=readJson(join(dockerDir,'image.json')), docker=readJson(join(dockerDir,'docker-evidence.json'));
      assert.equal(image.commit,commit);assert.equal(image.version,version);assert.equal(image.platform,id);assert.equal(image.nativeBuild.dirty,false);verifyBundle(image.dataBundle);
      assert.equal(image.nativeBuild.commit,commit);assert.equal(image.nativeBuild.version,version);assert.equal(image.nativeBuild.platform,id);
      const filename=`prts-mcp-${version}-${id}.docker.tar.gz`, file=join(dockerDir,filename);
      assert.equal(readFileSync(file+'.sha256','utf8').trim(),`${sha(file)}  ${filename}`);
      verifyDockerEvidence(image,docker,sha(file),id);
      retain(file,filename,'docker');retain(file+'.sha256',filename+'.sha256','checksum');
      retain(join(dockerDir,'image.json'),`${id}-image.json`,'evidence');retain(join(dockerDir,'docker-evidence.json'),`${id}-docker-evidence.json`,'evidence');
    }
  }
  verifyMsrvCoverage(packedBuilds,targets,msrvVersion);
  assert.deepEqual([...packages.keys()].sort(),[...packageNames].sort(),'All nine unique npm packages are required');
  const publishOrder=packageNames.map(name=>packages.get(name));
  const manifest={schema:'prts-mcp-release/v1',version,commit,platforms,packages:publishOrder,files:inventory,publicPublication:false};
  json(join(output,'RELEASE.json'),manifest);
  writeFileSync(join(output,'SHA256SUMS'),[...inventory.map(f=>`${f.sha256}  ${f.filename}`),`${sha(join(output,'RELEASE.json'))}  RELEASE.json`].join('\n')+'\n');
  prepareGithubAssets(output,manifest);
  if (attempts.length) console.log(`Platform attempts: ${attempts.join(', ')}`);
  console.log(`RELEASE_COLLECT_PASS: ${platforms.length} native candidates, ${packages.size} npm packages, 2 Docker images (${commit})`);
}

function canonicalEntryPath(filePath) {
  try {
    return realpathSync(filePath);
  } catch {
    return resolve(filePath);
  }
}

if (
  process.argv[1] &&
  pathToFileURL(canonicalEntryPath(process.argv[1])).href ===
    pathToFileURL(canonicalEntryPath(fileURLToPath(import.meta.url))).href
) {
  collectRelease();
}
