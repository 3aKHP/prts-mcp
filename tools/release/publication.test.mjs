import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mkdtempSync,mkdirSync,writeFileSync,readFileSync,cpSync,renameSync,rmSync,existsSync,readdirSync,utimesSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join,dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFileSync,spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { prepareGithubAssets, githubAssetNames, nativeArchives } from './github-assets.mjs';
import { readMsrvVersion, selectPlatformAttempt } from './collect.mjs';
import { json, pin, readJson, sha, targets, version } from './common.mjs';
import { verifyExactInventory } from '../docker/inventory.mjs';
import { readNativeArchivePypiInventory, verifyPypi, requiredChecks } from '../pypi/evidence.mjs';
const project=fileURLToPath(new URL('../../',import.meta.url));
const hash=bytes=>createHash('sha256').update(bytes).digest('hex');
const IMAGE_IDS={
  'linux-x64':'sha256:'+'1'.repeat(64),
  'linux-arm64':'sha256:'+'2'.repeat(64),
  wrong:'sha256:'+'9'.repeat(64),
};
const MANIFEST_DIGESTS={
  amd64:'sha256:'+'a'.repeat(64),
  arm64:'sha256:'+'b'.repeat(64),
  staleAmd64:'sha256:'+'c'.repeat(64),
  staleArm64:'sha256:'+'d'.repeat(64),
  mismatch:'sha256:'+'e'.repeat(64),
};
const DOCKER_MANIFEST_V2='application/vnd.docker.distribution.manifest.v2+json';
const OCI_INDEX_V1='application/vnd.oci.image.index.v1+json';
function initFixtureRepository(root) {
  execFileSync('git',['init','--quiet'],{cwd:root});execFileSync('git',['add','.'],{cwd:root});
  execFileSync('git',['-c','user.name=Test','-c','user.email=test@example.invalid','commit','--quiet','-m','fixture'],{cwd:root});
  return execFileSync('git',['rev-parse','HEAD'],{cwd:root,encoding:'utf8'}).trim();
}

function fixture(mode='fresh',version='3.0.0-alpha.1',dockerOptions={}) {
  const root=mkdtempSync(join(tmpdir(),'prts-publish-test-'));
  const put=(path,body)=>{mkdirSync(dirname(join(root,path)),{recursive:true});writeFileSync(join(root,path),body);};
  for(const file of ['tools/npm/common.mjs','tools/docker/inventory.mjs','tools/release/common.mjs','tools/release/verify-snapshot.mjs','tools/release/docker-publication.mjs','tools/release/npm-publication.mjs','tools/release/publish-npm.mjs','tools/release/verify-npm-tags.mjs','tools/release/publish-docker.mjs','tools/release/publish-github.mjs','tools/release/release-notes.mjs','tools/release/github-assets.mjs','packaging/native/targets.json','packaging/npm/data-release.json']){
    mkdirSync(dirname(join(root,file)),{recursive:true});cpSync(join(project,file),join(root,file));
  }
  put('Cargo.toml',`[package]\nname = "prts-mcp"\nversion = "${version}"\n`);
  put('CHANGELOG.md',`# Changelog\n\n## [${version}] - 2026-10-15\n\n### Added\n\n- Reviewed English release text.\n\n## [2.8.1] - 2026-10-11\n\n- Historical English text.\n`);
  put('CHANGELOG.zh-CN.md',`# 更新日志\n\n## [${version}] - 2026-10-15\n\n### 新增\n\n- 已审定的中文发行说明。\n\n## [2.8.1] - 2026-10-11\n\n- 中文历史记录。\n`);
  const commit = initFixtureRepository(root);
  const targets=JSON.parse(readFileSync(join(root,'packaging/native/targets.json')));
  const names=[...Object.keys(targets).map(id=>`@3akhp/prts-mcp-${id}`),'@3akhp/prts-mcp-data','@3akhp/prts-mcp-runtime','prts-mcp','prts-mcp-ts'];
  const files=[],add=(filename,bytes,kind='evidence')=>{put('artifacts/release/'+filename,bytes);files.push({filename,sha256:hash(bytes),kind});};
  const packages=names.map((name,i)=>{const filename=`pkg-${i}.tgz`,body=`fixture-${name}`;add(filename,body,'npm');return{name,version,filename,sha256:hash(body),integrity:'sha512-fixture'};});
  for(const {platform,sourceFilename} of nativeArchives(version)){
    add(sourceFilename,`verified native ${platform}`,'native-candidate');
    add(sourceFilename+'.sha256',hash(`verified native ${platform}`)+'  '+sourceFilename+'\n','checksum');
    for(const suffix of ['candidate','candidate-evidence','npm-evidence'])add(`${platform}-${suffix}.json`,JSON.stringify({version,commit,platform}));
  }
  for(const id of ['linux-x64','linux-arm64']){
    add(`${id}-image.json`,JSON.stringify({commit,image:`local:${id}`,imageId:IMAGE_IDS[id]}));
    const archive=`prts-mcp-${version}-${id}.docker.tar.gz`;
    add(archive,'mock verified image','docker');
    add(archive+'.sha256',hash('mock verified image')+'  '+archive+'\n','checksum');
    add(`${id}-docker-evidence.json`,JSON.stringify({version,commit,platform:id}));
  }
  const manifest={schema:'prts-mcp-release/v1',version,commit,platforms:Object.keys(targets).map(platform=>({platform})),packages,files};
  put('artifacts/release/RELEASE.json',JSON.stringify(manifest));
  put('artifacts/release/SHA256SUMS',[...files.map(f=>`${f.sha256}  ${f.filename}`),`${hash(JSON.stringify(manifest))}  RELEASE.json`].join('\n')+'\n');
  prepareGithubAssets(join(root,'artifacts/release'),manifest);
  const mock=join(root,'mock'),log=join(root,'commands.jsonl');mkdirSync(mock);
  const ghNpmProgram=`#!${process.execPath}
const fs=require('node:fs');
const args=process.argv.slice(2),name=require('node:path').basename(process.argv[1]);
fs.appendFileSync(process.env.TEST_COMMAND_LOG,JSON.stringify({name,args})+'\\n');
const mode=process.env.TEST_MODE;
if(name==='npm'&&args[0]==='dist-tag'&&mode==='disttag-forbidden'){console.error('HTTP 403: dist-tag permission denied');process.exit(1);}
if(name==='npm'&&args[0]==='dist-tag'&&args[1]==='rm'&&args[3]==='latest'){console.error('HTTP 400: latest is required');process.exit(1);}
if(name==='gh'){
  if(args[0]==='api'){
    if(mode==='partial'||mode.startsWith('github-')){
      const path=require('node:path'),dir=path.join(process.cwd(),'artifacts/release/github');
      const assets=mode==='partial'?[]:fs.readdirSync(dir).map(name=>({name,browser_download_url:'data:application/octet-stream;base64,'+(mode==='github-conflict'?Buffer.from('conflict'):fs.readFileSync(path.join(dir,name))).toString('base64')}));
      console.log(JSON.stringify({tag_name:process.env.GITHUB_REF.slice(10),prerelease:process.env.GITHUB_REF.includes('-'),assets}));
    }else{console.error('HTTP 404');process.exit(1);}
  }
}
`;
  const dockerProgram=`#!${process.execPath}
const fs=require('node:fs');
const args=process.argv.slice(2);
fs.appendFileSync(process.env.TEST_COMMAND_LOG,JSON.stringify({name:'docker',args})+'\\n');
const mode=process.env.TEST_MODE;
const cfg=JSON.parse(process.env.TEST_DOCKER_CONFIG||'{}');
const statePath=process.env.TEST_STATE;
const state=fs.existsSync(statePath)?JSON.parse(fs.readFileSync(statePath,'utf8')):{counts:{},pushed:{},created:{}};
const save=()=>fs.writeFileSync(statePath,JSON.stringify(state));
const bump=(op,ref)=>{const key=op+'|'+ref;state.counts[key]=(state.counts[key]||0)+1;save();return state.counts[key];};
const IMAGE_IDS=${JSON.stringify(IMAGE_IDS)};
const DIGESTS=${JSON.stringify(MANIFEST_DIGESTS)};
const DOCKER_MANIFEST_V2=${JSON.stringify(DOCKER_MANIFEST_V2)};
const fail=(msg)=>{console.error(msg);process.exit(1);};

const handleScripted=(op,ref,n)=>{
  const list=cfg.responses?.[op+'|'+ref];
  if(!Array.isArray(list)||list.length===0)return false;
  const spec=list[Math.min(n-1,list.length-1)];
  if(!spec)return false;
  if(spec.stderr!==undefined){fail(spec.stderr);}
  if(spec.stdout!==undefined){console.log(spec.stdout);process.exit(0);}
  if(spec.exit===0){process.exit(0);}
  return false;
};

if(args[0]==='load'||args[0]==='tag'){process.exit(0);}
if(args[0]==='push'){
  const ref=args[1];
  bump('push',ref);
  state.pushed[ref]=true;
  save();
  process.exit(0);
}
if(args[0]==='pull'){
  const ref=args[args.length-1];
  const n=bump('pull',ref);
  handleScripted('pull',ref,n);
  if(ref.includes('@sha256:')){
    if(ref.endsWith(DIGESTS.amd64)||ref.endsWith(DIGESTS.arm64)||ref.endsWith(DIGESTS.mismatch))process.exit(0);
    fail('manifest unknown');
  }
  if(mode==='conflict'||mode==='wrong-index'||(cfg.existingArch&&cfg.existingArch.includes(ref))||state.pushed[ref])process.exit(0);
  fail('manifest unknown');
}
if(args[0]==='image'&&args[1]==='inspect'){
  const ref=args[2];
  const n=bump('image-inspect',ref);
  handleScripted('image-inspect',ref,n);
  if(ref.includes('@sha256:')){
    if(ref.endsWith(DIGESTS.mismatch)){
      const mismatchArch=cfg.mismatchArch||'amd64';
      const mismatchId=cfg.mismatchId||IMAGE_IDS.wrong;
      console.log(JSON.stringify([{Id:mismatchId,Architecture:mismatchArch,Os:'linux',RepoDigests:[ref]}]));
      process.exit(0);
    }
    const isArm=ref.endsWith(DIGESTS.arm64);
    console.log(JSON.stringify([{Id:isArm?IMAGE_IDS['linux-arm64']:IMAGE_IDS['linux-x64'],Architecture:isArm?'arm64':'amd64',Os:'linux',RepoDigests:[ref]}]));
    process.exit(0);
  }
  const id=ref.includes('arm64')?'linux-arm64':'linux-x64';
  const conflictRef=mode==='conflict'||(cfg.conflictRefs&&cfg.conflictRefs.includes(ref));
  console.log(JSON.stringify([{Id:ref.startsWith('ghcr.io')&&conflictRef?IMAGE_IDS.wrong:IMAGE_IDS[id],Architecture:id==='linux-arm64'?'arm64':'amd64',Os:'linux'}]));
  process.exit(0);
}
if(args[0]==='buildx'&&args[2]==='create'){
  const tagIndex=args.indexOf('--tag');
  const ref=args[tagIndex+1];
  bump('create',ref);
  state.created[ref]=(state.created[ref]||0)+1;
  save();
  process.exit(0);
}
if(args[0]==='buildx'&&args[2]==='inspect'){
  const ref=args[3];
  if(args.includes('--format')){
    const n=bump('inspect-digest',ref);
    handleScripted('inspect-digest',ref,n);
    const isArm=ref.includes('arm64');
    console.log(DOCKER_MANIFEST_V2+' '+(isArm?DIGESTS.arm64:DIGESTS.amd64));
    process.exit(0);
  }
  const n=bump('inspect-raw',ref);
  handleScripted('inspect-raw',ref,n);
  if(mode==='wrong-index'){
    console.log(JSON.stringify({manifests:[{digest:DIGESTS.amd64,platform:{os:'linux',architecture:'arm64'}},{digest:DIGESTS.arm64,platform:{os:'linux',architecture:'amd64'}}]}));
    process.exit(0);
  }
  if(!state.created[ref]){
    fail('ERROR: '+ref+': not found');
  }
  console.log(JSON.stringify({manifests:[{digest:DIGESTS.amd64,platform:{os:'linux',architecture:'amd64'}},{digest:DIGESTS.arm64,platform:{os:'linux',architecture:'arm64'}}]}));
  process.exit(0);
}
fail('Unexpected mock docker command: '+args.join(' '));
`;
  for(const name of ['gh','npm']){put('mock/'+name,ghNpmProgram);execFileSync('chmod',['+x',join(mock,name)]);}
  put('mock/docker',dockerProgram);execFileSync('chmod',['+x',join(mock,'docker')]);
  put('mock/fetch.mjs',`import {readFileSync,existsSync} from 'node:fs';
import {basename} from 'node:path';
const packages=JSON.parse(readFileSync(new URL('../artifacts/release/RELEASE.json',import.meta.url))).packages;
const mode=process.env.TEST_NPM_MODE;let reads=0,tagReads=0;const probeReads=new Map();
if(mode==='invisible'||mode==='tags-invisible'||mode==='probe-add-invisible'||mode==='probe-rm-invisible'){let clock=0;Date.now=()=>clock+=1800001;}
let lateClock=0;if(mode==='probe-late-response')Date.now=()=>lateClock;
if(mode==='probe-delayed')globalThis.setTimeout=callback=>{queueMicrotask(callback);return 0;};
const commands=()=>existsSync(process.env.TEST_COMMAND_LOG)?readFileSync(process.env.TEST_COMMAND_LOG,'utf8').trim().split('\\n').filter(Boolean).map(JSON.parse):[];
globalThis.fetch=async url=>{
 const path=decodeURIComponent(new URL(url).pathname).slice(1),tagsRequest=path.startsWith('-/package/');
 const pkg=packages.find(p=>path===p.name||path===p.name+'/'+p.version||path==='-/package/'+p.name+'/dist-tags');
 if(!pkg)throw new Error('Unexpected mock registry request: '+url);
 const calls=commands().filter(c=>c.name==='npm'),published=calls.some(c=>c.args[0]==='publish'&&basename(c.args[1])===pkg.filename);
 if(path===pkg.name+'/'+pkg.version){
  if(mode==='invisible'||(mode==='delayed'&&pkg===packages[0]&&reads++===0))return new Response('{}',{status:404});
  return new Response(JSON.stringify({dist:{integrity:pkg.integrity}}));
 }
 const fresh=mode==='fresh'||mode==='delayed'||mode==='invisible';
 if(fresh&&!published&&!tagsRequest&&pkg.name!=='prts-mcp-ts')return new Response('{}',{status:404});
 const tags={latest:'2.8.1',beta:'1.0.0-beta.1'};
 if(!fresh)tags.next=mode==='repair'?'2.8.1':pkg.version;
 if((mode==='bootstrap'||mode==='bootstrap-upload'||mode==='tags-delayed'||mode==='tags-invisible'||mode==='latest-change')&&pkg.name!=='prts-mcp-ts')tags.latest=pkg===packages[0]||pkg===packages[1]?'3.0.0-alpha.1':'0.0.0-stage';
 if(['bootstrap-upload','tags-delayed','tags-invisible'].includes(mode))tags.next=published?pkg.version:'3.0.0-alpha.1';\n if(fresh&&published){tags.next=pkg.version;if(pkg.name!=='prts-mcp-ts')tags.latest=pkg.version;}
 if(tagsRequest&&((mode==='stable-change'&&pkg.name==='prts-mcp-ts')||(mode==='latest-change'&&pkg.name!=='prts-mcp-ts')))tags.latest=pkg.version;
 for(const call of calls){
  const a=call.args;
  if(a[0]==='dist-tag'&&a[1]==='rm'&&a[2]===pkg.name)delete tags[a[3]];
  if(a[0]==='dist-tag'&&a[1]==='add'&&a[2]===pkg.name+'@'+pkg.version)tags[a[3]]=pkg.version;
 }
 if(tagsRequest&&pkg===packages[0]&&(mode==='tags-invisible'||(mode==='tags-delayed'&&tagReads++===0)))tags.next='3.0.0-alpha.1';
 if(tagsRequest&&mode.startsWith('probe-')){
  const probe='prts-release-check-12345',writes=calls.filter(c=>c.args[0]==='dist-tag'&&c.args.includes(probe)&&c.args.some(a=>a===pkg.name||a===pkg.name+'@'+pkg.version));
  if(writes.length){
   const phase=writes.at(-1).args[1];if(mode==='probe-late-response'&&phase==='add')lateClock=300001;const key=pkg.name+':'+phase,count=probeReads.get(key)||0;probeReads.set(key,count+1);
   if(phase==='add'&&(mode==='probe-add-invisible'||(mode==='probe-delayed'&&count===0)))delete tags[probe];
   if(phase==='rm'&&(mode==='probe-rm-invisible'||(mode==='probe-delayed'&&count===0)))tags[probe]=pkg.version;
   if(mode==='probe-channel-change')tags.latest='unexpected';
  }
 }
 if(tagsRequest)return new Response(JSON.stringify(tags));
 const versions=(fresh||['bootstrap-upload','tags-delayed','tags-invisible'].includes(mode))&&!published?{}:{[pkg.version]:{dist:{integrity:mode==='conflict'?'sha512-conflict':pkg.integrity}}};
 return new Response(JSON.stringify({versions,'dist-tags':tags}));
};`);
  const env={...process.env,PATH:mock+':'+process.env.PATH,GITHUB_REF:'refs/tags/v'+version,GITHUB_RUN_ID:'12345',GITHUB_REPOSITORY:'3aKHP/prts-mcp',RUST_STABLE_RELEASE_ENABLED:'false',RUST_NPM_PUBLISH_ENABLED:'false',TEST_COMMAND_LOG:log,TEST_MODE:mode,TEST_STATE:join(root,'state.json'),TEST_DOCKER_CONFIG:JSON.stringify(dockerOptions)};
  return {root,env,manifest,run:name=>spawnSync(process.execPath,[join(root,'tools/release',name+'.mjs')],{cwd:root,env,encoding:'utf8'}),commands:()=>existsSync(log)?readFileSync(log,'utf8').trim().split('\n').filter(Boolean).map(JSON.parse):[],cleanup:()=>rmSync(root,{recursive:true,force:true})};
}
test('npm stays disabled without account setup and executes no publishing command',()=>{
  const f=fixture();try{const r=f.run('publish-npm');assert.notEqual(r.status,0);assert.match(r.stderr,/maintainer identity setup/);
    const tags=f.run('verify-npm-tags');assert.notEqual(tags.status,0);assert.match(tags.stderr,/publication enablement/);assert.deepEqual(f.commands(),[]);
  }finally{f.cleanup();}
});
test('corrupt downloaded candidate cannot reach public write commands',()=>{
  const f=fixture();try{writeFileSync(join(f.root,'artifacts/release/pkg-0.tgz'),'corruption');const r=f.run('publish-docker');assert.notEqual(r.status,0);assert.match(r.stderr,/checksum/);}finally{f.cleanup();}
});
test('Docker pushes both verified native images and candidate channels only',()=>{
  const f=fixture();try{const r=f.run('publish-docker');assert.equal(r.status,0,r.stderr);const c=f.commands();assert.equal(c.filter(x=>x.args[0]==='push').length,2);const tags=c.filter(x=>x.args[0]==='buildx'&&x.args[2]==='create').map(x=>x.args[4]);assert.deepEqual(tags,['ghcr.io/3akhp/prts-mcp:3.0.0-alpha.1','ghcr.io/3akhp/prts-mcp:next']);assert(c.filter(x=>x.args[0]==='buildx'&&x.args[2]==='create').every(x=>JSON.stringify(x.args.slice(-2))===JSON.stringify([`ghcr.io/3akhp/prts-mcp@${MANIFEST_DIGESTS.amd64}`,`ghcr.io/3akhp/prts-mcp@${MANIFEST_DIGESTS.arm64}`])));}finally{f.cleanup();}
});
test('conflicting immutable Docker version is rejected before any push',()=>{
  const f=fixture('conflict');try{const r=f.run('publish-docker');assert.notEqual(r.status,0);assert.match(r.stderr,/Immutable version image differs/);assert(!f.commands().some(x=>x.args[0]==='push'));}finally{f.cleanup();}
});
test('GitHub candidate publication sets prerelease and keeps Latest unchanged',()=>{
  const f=fixture();try{const r=f.run('publish-github');assert.equal(r.status,0,r.stderr);const create=f.commands().find(x=>x.args[0]==='release'&&x.args[1]==='create');assert(create.args.includes('--latest=false'));assert(create.args.includes('--prerelease'));assert(create.args.includes('--verify-tag'));}finally{f.cleanup();}
});
test('partial GitHub release retries upload missing assets without overwriting',()=>{
  const f=fixture('partial');try{const r=f.run('publish-github');assert.equal(r.status,0,r.stderr);const c=f.commands();assert.equal(c.filter(x=>x.args[0]==='release'&&x.args[1]==='upload').length,7);assert(!c.some(x=>x.args.includes('--clobber')));assert(!c.some(x=>x.args[1]==='create'));}finally{f.cleanup();}
});

test('public layout preserves native bytes and bundles evidence with the original source inventory',()=>{
  const f=fixture();try{
    const directory=join(f.root,'artifacts/release'),publicDirectory=join(directory,'github');
    assert.equal(f.manifest.files.length,42);
    assert.equal(verifyExactInventory(directory).length,50);
    assert.equal(verifyExactInventory(publicDirectory).length,6);
    assert.deepEqual(readdirSync(publicDirectory).sort(),githubAssetNames(f.manifest.version).sort());
    const zip=join(publicDirectory,`prts-mcp-${f.manifest.version}-release-metadata.zip`);
    const members=execFileSync('unzip',['-Z1',zip],{encoding:'utf8'}).trim().split('\n');
    assert.equal(members.length,22);
    assert(members.every(name=>name.endsWith('.json')||name==='SHA256SUMS'));
    const member=name=>execFileSync('unzip',['-p',zip,name]);
    assert.deepEqual(member('RELEASE.json'),readFileSync(join(directory,'RELEASE.json')));
    const sourceChecksums=member('SHA256SUMS').toString();
    assert.equal(sourceChecksums.trim().split('\n').length,43);
    assert(!sourceChecksums.includes('github/'));
    assert(readFileSync(join(directory,'SHA256SUMS'),'utf8').startsWith(sourceChecksums));
    const aliases=JSON.parse(member('PUBLIC-ASSETS.json'));
    assert.equal(aliases.commit,f.manifest.commit);
    assert.equal(aliases.version,f.manifest.version);
    for(const row of aliases.assets){
      assert.deepEqual(readFileSync(join(publicDirectory,row.filename)),readFileSync(join(directory,row.sourceFilename)));
      assert.equal(hash(readFileSync(join(publicDirectory,row.filename))),row.sha256);
    }
    // Rebuilding the same collected evidence ignores source file timestamps.
    const original=readFileSync(zip);
    rmSync(publicDirectory,{recursive:true});
    writeFileSync(join(directory,'SHA256SUMS'),sourceChecksums);
    for(const row of f.manifest.files)utimesSync(join(directory,row.filename),new Date(),new Date());
    prepareGithubAssets(directory,f.manifest);
    assert.deepEqual(readFileSync(zip),original);
  }finally{f.cleanup();}
});
for(const mode of ['github-existing','github-conflict'])test(`${mode} verifies published bytes without replacement`,()=>{
  const f=fixture(mode);try{
    const result=f.run('publish-github');
    if(mode==='github-existing')assert.equal(result.status,0,result.stderr);
    else {assert.notEqual(result.status,0);assert.match(result.stderr,/cannot be overwritten/);}
    assert(!f.commands().some(call=>call.args[0]==='release'));
  }finally{f.cleanup();}
});

test('npm publishes nine dependencies in snapshot order under next',()=>{
  const f=fixture();try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE='fresh';f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('publish-npm');assert.equal(r.status,0,r.stderr);const calls=f.commands().filter(c=>c.name==='npm');
    const publishes=calls.filter(c=>c.args[0]==='publish');
    assert.equal(publishes.length,9);assert.deepEqual(publishes.map(c=>c.args[1]),f.manifest.packages.map(p=>join(f.root,'artifacts/release',p.filename)));
    assert(publishes.every(c=>c.args[c.args.indexOf('--tag')+1]==='next'&&c.args.includes('--ignore-scripts')));
    assert(!calls.some(c=>c.args[0]==='dist-tag'));
    assert.equal(r.stdout.match(/NPM_PACKAGE_VISIBLE:/g)?.length,9);
    const receipt=JSON.parse(readFileSync(join(f.root,'artifacts/npm-publication.json'),'utf8'));
    assert.equal(receipt.schema,'prts-mcp-npm-publication/v1');
    assert.equal(receipt.status,'passed');
    assert.equal(receipt.waves.length,2);
    assert.deepEqual(receipt.waves.map(w=>[w.name,w.packageCount]),[['dependencies',7],['entries',2]]);
    assert.equal(receipt.packages.length,9);
  }finally{f.cleanup();}
});
test('npm rejects existing version with different integrity before any publish',()=>{
  const f=fixture();try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE='conflict';f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('publish-npm');assert.notEqual(r.status,0);assert.match(r.stderr,/cannot be overwritten/);
  }finally{f.cleanup();}
});

test('matching existing npm versions repair next without republishing or touching stable tags',()=>{
  const f=fixture();try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE='repair';f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('publish-npm');assert.equal(r.status,0,r.stderr);const calls=f.commands().filter(c=>c.name==='npm');
    assert.deepEqual(calls.map(c=>c.args),f.manifest.packages.map(p=>['dist-tag','add',p.name+'@'+p.version,'next']));
  }finally{f.cleanup();}
});

test('existing Docker manifest with swapped CPU descriptors cannot advance next',()=>{
  const f=fixture('wrong-index');try{
    const r=f.run('publish-docker');assert.notEqual(r.status,0);assert.match(r.stderr,/actual native architecture/);
    assert(!f.commands().some(c=>c.args[0]==='push'||c.args[2]==='create'));
  }finally{f.cleanup();}
});


test('required bootstrap latest aliases stay frozen without a rejected DELETE or legacy stable change',()=>{
  const f=fixture();try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE='bootstrap';f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('publish-npm');assert.equal(r.status,0,r.stderr);
    assert.deepEqual(f.commands(),[]);
  }finally{f.cleanup();}
});
for(const mode of ['latest-change','stable-change'])test(`${mode} cannot silently advance an existing latest tag`,()=>{
  const f=fixture();try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE=mode;f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('publish-npm');assert.notEqual(r.status,0);assert.match(r.stderr,/existing latest tag changed/);
    assert(!f.commands().some(c=>c.args[1]==='rm'));
  }finally{f.cleanup();}
});
test('accepted upload waits for a public version before publishing its dependencies',()=>{
  const f=fixture();try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE='delayed';f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('publish-npm');assert.equal(r.status,0,r.stderr);assert.equal(f.commands().filter(c=>c.args[0]==='publish').length,9);
  }finally{f.cleanup();}
});
test('an upload that never becomes public stops before advancing to dependent waves',()=>{
  const f=fixture();try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE='invisible';f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('publish-npm');assert.notEqual(r.status,0);assert.match(r.stderr,/within thirty minutes/);
    const published=f.commands().filter(c=>c.args[0]==='publish').map(c=>c.args[1]);
    assert.equal(published.length,7);
    assert.deepEqual(published,f.manifest.packages.slice(0,7).map(p=>join(f.root,'artifacts/release',p.filename)));
    assert(!f.commands().some(c=>c.args[0]==='dist-tag'));
    const receipt=JSON.parse(readFileSync(join(f.root,'artifacts/npm-publication.json'),'utf8'));
    assert.equal(receipt.status,'failed');
    assert.match(receipt.error,/within thirty minutes/);
    assert.equal(receipt.waves.length,1);
    assert.equal(receipt.waves[0].name,'dependencies');
  }finally{f.cleanup();}
});


test('a fresh later candidate preserves registered bootstrap latest while advancing all nine next tags',()=>{
  const f=fixture('fresh','3.0.0-alpha.3');try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE='bootstrap-upload';f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('publish-npm');assert.equal(r.status,0,r.stderr);
    assert.equal(f.commands().filter(c=>c.args[0]==='publish').length,9);
    assert(!f.commands().some(c=>c.args[0]==='dist-tag'));
  }finally{f.cleanup();}
});
test('real tag permission probes use an owned transient tag and preserve every existing channel',()=>{
  const f=fixture();try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE='bootstrap';f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('verify-npm-tags');assert.equal(r.status,0,r.stderr);
    assert.deepEqual(f.commands().map(c=>c.args),f.manifest.packages.flatMap(p=>[
      ['dist-tag','add',p.name+'@'+p.version,'prts-release-check-12345'],
      ['dist-tag','rm',p.name,'prts-release-check-12345']]));
  }finally{f.cleanup();}
});
test('public tag reads and successful publish metadata cannot hide missing tag write permission',()=>{
  const f=fixture('disttag-forbidden');try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE='bootstrap';f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('verify-npm-tags');assert.notEqual(r.status,0);assert.match(r.stderr,/dist-tag permission denied/);
    assert.equal(f.commands().length,1);
  }finally{f.cleanup();}
});

for(const mode of ['tags-delayed','tags-invisible'])test(`public version with ${mode} candidate tag must not advance dependencies prematurely`,()=>{
  const f=fixture('fresh','3.0.0-alpha.3');try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE=mode;f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('publish-npm');
    if(mode==='tags-delayed'){
      assert.equal(r.status,0,r.stderr);assert.equal(f.commands().filter(c=>c.args[0]==='publish').length,9);
    }else{
      assert.notEqual(r.status,0);assert.match(r.stderr,/within thirty minutes/);
      const published=f.commands().filter(c=>c.args[0]==='publish').map(c=>c.args[1]);
      assert.equal(published.length,7);
      assert.deepEqual(published,f.manifest.packages.slice(0,7).map(p=>join(f.root,'artifacts/release',p.filename)));
      const receipt=JSON.parse(readFileSync(join(f.root,'artifacts/npm-publication.json'),'utf8'));
      assert.equal(receipt.status,'failed');
      assert.match(receipt.error,/within thirty minutes/);
      assert.equal(receipt.waves.length,1);
      assert.equal(receipt.waves[0].name,'dependencies');
    }
    assert(!f.commands().some(c=>c.args[0]==='dist-tag'),'Tag visibility waits must not write or repair labels');
  }finally{f.cleanup();}
});

for(const mode of ['probe-delayed','probe-add-invisible','probe-rm-invisible','probe-channel-change','probe-late-response'])test(`actual tag permission probes handle ${mode} without extra writes or channel changes`,()=>{
  const f=fixture();try{
    f.env.RUST_NPM_PUBLISH_ENABLED='true';f.env.TEST_NPM_MODE=mode;f.env.NODE_OPTIONS='--import='+join(f.root,'mock/fetch.mjs');
    const r=f.run('verify-npm-tags'),calls=f.commands();
    if(mode==='probe-delayed'){
      assert.equal(r.status,0,r.stderr);assert.equal(calls.length,18);
    }else{
      assert.notEqual(r.status,0);assert.match(r.stderr,mode==='probe-channel-change'?/Existing publication tags changed/:/not confirmed within five minutes/);
      assert.equal(calls.length,2,'The owned tag is removed even if observing its addition fails');
    }
    assert(calls.every(c=>c.args[0]==='dist-tag'&&c.args.includes('prts-release-check-12345')));
  }finally{f.cleanup();}
});

for (const version of ['3.0.0-rc.1', '3.0.0']) test(`GitHub ${version} notes preserve both reviewed languages and use the matching channel`, () => {
  const f = fixture('fresh', version);
  try {
    f.env.RUST_NPM_PUBLISH_ENABLED = 'true';
    f.env.RUST_STABLE_RELEASE_ENABLED = version === '3.0.0' ? 'true' : 'false';
    const result = f.run('publish-github');
    assert.equal(result.status, 0, result.stderr);
    const notes = readFileSync(join(f.root, 'artifacts/release-notes.md'), 'utf8');
    assert(notes.includes('### Added\n\n- Reviewed English release text.'));
    assert(notes.includes('### 新增\n\n- 已审定的中文发行说明。'));
    assert(notes.includes(`npm install -g prts-mcp@${version}`));
    assert(notes.includes(version === '3.0.0' ? '@latest' : '@next'));
    assert(notes.includes(`pip install prts-mcp==${version === '3.0.0' ? '3.0.0' : '3.0.0rc1'}`));
    assert(notes.includes(`cargo install prts-mcp --locked --version ${version} --bin prts-mcp`));
    assert(notes.includes(`ghcr.io/3akhp/prts-mcp:${version}`));
    assert(!notes.includes('Historical English text') && !notes.includes('中文历史记录'));
    assert(!notes.includes('remain M4') && !notes.includes('gates remain open'));
    assert(notes.includes(`/blob/${f.manifest.commit}/docs/migration-2.x-to-3.0.md`));
    const create = f.commands().find(c => c.args[0] === 'release' && c.args[1] === 'create');
    assert.equal(create.args.includes('--prerelease'), version !== '3.0.0');
    assert(create.args.includes(version === '3.0.0' ? '--latest=true' : '--latest=false'));
    const uploaded=create.args.filter(arg=>arg.startsWith(join(f.root,'artifacts/release/github')+'/'));
    assert.deepEqual(uploaded.map(arg=>arg.split('/').at(-1)).sort(),githubAssetNames(version).sort());
    for(const name of githubAssetNames(version))assert(notes.includes(`/releases/download/v${version}/${name})`));
    assert(!uploaded.some(name=>name.includes('candidate')||name.includes('darwin')||name.includes('.docker.')));
  } finally { f.cleanup(); }
});
test('missing matching Chinese release notes cannot publish another version or Unreleased text', () => {
  const f = fixture('fresh', '3.0.0-rc.1');
  try {
    writeFileSync(join(f.root, 'CHANGELOG.zh-CN.md'), '## [Unreleased]\n\n开发内容\n\n## [3.0.0-rc.10]\n\n另一个版本\n');
    const result = f.run('publish-github');
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /CHANGELOG requires one section for 3\.0\.0-rc\.1/);
    assert.deepEqual(f.commands(), []);
  } finally { f.cleanup(); }
});
test('workflows isolate rerun uploads and keep both publication candidates immutable', () => {
  const workflow = name => readFileSync(join(project, '.github/workflows', name + '.yml'), 'utf8');
  function uploads(name) {
    const steps = workflow(name).split(/^      - /m).filter(step => /uses: actions\/upload-artifact@/.test(step));
    return steps.map(step => {
      const overwrite = step.match(/^ +overwrite:\s*(.+)$/m);
      if (overwrite) assert.equal(overwrite[1].trim(), 'false');
      return step.match(/^          name: (.+)$/m)[1].trim();
    });
  }
  const suffix = '-attempt-${{ github.run_attempt }}';
  assert.deepEqual(uploads('native-platforms').sort(), [
    ...['candidate', 'docker', 'native', 'npm', 'pypi'].map(kind => kind + '-${{ matrix.platform }}' + suffix),
    'rust-release-candidate',
  ].sort());
  assert.deepEqual(uploads('cargo-source'), ['cargo-source-candidate']);
  assert(uploads('ci').includes('rust-validation-evidence' + suffix));
  assert(uploads('release-rust').includes('pypi-publication' + suffix));
  assert(uploads('npm-install-diagnostics').includes('npm-diagnostics-${{ matrix.runner }}' + suffix));
  assert(workflow('npm-install-diagnostics').includes('name: npm-windows-x64-attempt-${{ inputs.attempt }}'));
});

function scratch(t) {
  const dir = mkdtempSync(join(tmpdir(), 'prts-collect-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test('platform selection orders attempts numerically and requires matching Linux Docker evidence', t => {
  const dir = scratch(t);
  const id = 'linux-x64';
  const select = () => selectPlatformAttempt(dir, id, targets[id]);
  const add = (kind, suffix) => mkdirSync(join(dir, kind + '-' + id + suffix));
  mkdirSync(join(dir, 'candidate-linux-arm64-attempt-12'));
  writeFileSync(join(dir, 'candidate-linux-x64-attempt-13'), '');
  assert.throws(select, /Missing candidate-linux-x64/);
  for (const attempt of [0, 9, 10]) {
    const suffix = attempt ? '-attempt-' + attempt : '';
    for (const kind of ['candidate', 'pypi', 'npm']) add(kind, suffix);
    assert.throws(select, new RegExp('Missing docker-linux-x64' + suffix));
    add('docker', suffix);
    const selected = select();
    assert.equal(selected.attempt, attempt);
    for (const kind of ['candidate', 'pypi', 'npm', 'docker']) {
      assert.equal(selected[kind + 'Dir'], join(dir, kind + '-' + id + suffix));
    }
  }
});

test('platform selection rejects malformed attempts, missing peers and newer partial uploads', t => {
  const dir = scratch(t);
  const id = 'darwin-x64';
  const select = () => selectPlatformAttempt(dir, id, targets[id]);
  const path = (kind, attempt) => join(dir, kind + '-' + id + '-attempt-' + attempt);
  for (const kind of ['candidate', 'npm', 'pypi']) mkdirSync(path(kind, 1));
  mkdirSync(path('candidate', 3));
  assert.throws(select, /Missing pypi-darwin-x64-attempt-3/);
  mkdirSync(path('pypi', 3));
  assert.throws(select, /Missing npm-darwin-x64-attempt-3/);
  mkdirSync(path('npm', 3));
  assert.equal(select().attempt, 3);
  for (const suffix of ['01', '0', 'foo', '', '3.5', '9007199254740993']) {
    const invalid = path('candidate', suffix);
    mkdirSync(invalid);
    assert.throws(select, /Invalid artifact attempt/);
    rmSync(invalid, { recursive: true });
  }
  for (const kind of ['pypi', 'npm', 'native']) {
    const newer = path(kind, 4);
    mkdirSync(newer);
    assert.throws(select, /Missing candidate-darwin-x64-attempt-4/);
    rmSync(newer, { recursive: true });
  }
});

function collectionFixture(t) {
  const root = scratch(t);
  for (const file of [
    'Cargo.toml', 'Cargo.lock', 'LICENSE', 'NOTICE', 'packaging/native/targets.json', 'packaging/npm/data-release.json',
    'tools/release/collect.mjs', 'tools/release/common.mjs', 'tools/release/github-assets.mjs',
    'tools/npm/common.mjs', 'tools/docker/inventory.mjs', 'tools/pypi/evidence.mjs',
    'tools/pypi/check_wheel.py', 'tools/pypi/common.py',
  ]) cpSync(join(project, file), join(root, file));
  writeFileSync(join(root, '.gitignore'), 'artifacts/\n__pycache__/\n');
  const commit = initFixtureRepository(root);
  const input = join(root, 'artifacts/incoming');
  const output = join(root, 'artifacts/release');
  const dataBundle = {
    schema: 'prts-mcp-bundle/v2', layout: 'archives', productVersion: version,
    repo: pin.repo, releaseTag: pin.release_tag, sourceVersion: pin.source_version, assets: pin.assets,
  };
  const tarballs = new Map();
  function packNpm(name, fields, files = {}) {
    const stage = mkdtempSync(join(root, 'artifacts/pack-'));
    const filename = name.replace('@3akhp/', '') + '.tgz';
    const tarball = join(stage, filename);
    json(join(stage, 'package/package.json'), {
      name, version, repository: { url: 'https://github.com/3aKHP/prts-mcp.git' }, ...fields,
    });
    for (const [file, value] of Object.entries(files)) json(join(stage, 'package', file), value);
    execFileSync('tar', ['-czf', tarball, '-C', stage, 'package']);
    tarballs.set(name, tarball);
    return {
      name, version, filename, sha256: sha(tarball),
      integrity: 'sha512-' + createHash('sha512').update(readFileSync(tarball)).digest('base64'),
    };
  }
  mkdirSync(input, { recursive: true });
  const shared = [
    packNpm('@3akhp/prts-mcp-data', {}, { 'data/BUNDLE.json': dataBundle }),
    packNpm('@3akhp/prts-mcp-runtime', {
      dependencies: { '@3akhp/prts-mcp-data': version },
      optionalDependencies: Object.fromEntries(Object.keys(targets).map(id => ['@3akhp/prts-mcp-' + id, version])),
    }),
    ...['prts-mcp', 'prts-mcp-ts'].map(name => packNpm(name, { dependencies: { '@3akhp/prts-mcp-runtime': version } })),
  ];
  for (const { platform, sourceFilename } of nativeArchives(version)) {
    const { os, arch, msrvCheck, msrvCoveredBy } = targets[platform];
    const identity = { version, commit, platform };
    const nativeBuild = {
      ...identity, dirty: false, minimumRustChecked: msrvCheck ? readMsrvVersion() : null,
      msrvCoveredBy: msrvCoveredBy ?? null,
    };
    const { nativeSums } = makeWheelFixture(join(input, 'pypi-' + platform), platform, commit);
    const dir = join(input, 'candidate-' + platform);
    mkdirSync(dir);
    const archive = join(dir, sourceFilename);
    makeCandidateArchive(archive, nativeSums, {
      'CANDIDATE.json': { ...identity, dataBundle }, 'BUILD.json': nativeBuild, 'data/BUNDLE.json': dataBundle,
    });
    const archiveSha256 = sha(archive);
    writeFileSync(archive + '.sha256', archiveSha256 + '  ' + sourceFilename);
    json(join(dir, 'candidate.json'), { ...identity, filename: sourceFilename, sha256: archiveSha256 });
    json(join(dir, 'candidate-evidence.json'), { ...identity, arch, native: true, archiveSha256, checks: [{}, {}, {}] });

    const npmDir = join(input, 'npm-' + platform, 'npm', platform);
    const packages = [
      packNpm('@3akhp/prts-mcp-' + platform, { os: [os], cpu: [arch] }, { 'BUILD.json': nativeBuild }), ...shared,
    ];
    for (const pkg of packages) cpSync(tarballs.get(pkg.name), join(npmDir, 'tarballs', pkg.filename));
    const checks = [...Array(14).fill({}), { case: 'management-cli', npx: true, project: true, globalShim: true }];
    if (os === 'win32') checks.push({ case: 'management-cli-console-cancel', exit: 130, cancelled: true });
    json(join(npmDir, 'packages.json'), { ...identity, nativeBuild, dataBundle, packages });
    json(join(npmDir, 'npm-evidence.json'), { ...identity, arch, native: true, packages, checks });
    mkdirSync(join(input, 'native-' + platform));

    if (os === 'linux') {
      const docker = join(input, 'docker-' + platform);
      const image = { ...identity, arch: arch === 'x64' ? 'amd64' : arch, imageId: IMAGE_IDS[platform] };
      json(join(docker, 'image.json'), { ...image, nativeBuild, dataBundle });
      const filename = 'prts-mcp-' + version + '-' + platform + '.docker.tar.gz';
      const file = join(docker, filename);
      writeFileSync(file, 'image for ' + platform);
      writeFileSync(file + '.sha256', sha(file) + '  ' + filename);
      json(join(docker, 'docker-evidence.json'), {
        ...image, native: true, archiveSha256: sha(file), checks: [...Array(11).fill({}), { case: 'management-cli: test' }],
      });
    }
  }
  const collect = () => spawnSync(process.execPath, ['tools/release/collect.mjs', input], { cwd: root, encoding: 'utf8' });
  return { input, output, collect };
}

test('collectRelease reproduces the legacy snapshot after a single platform rerun and rejects mixed or corrupt inputs', t => {
  const { input, output, collect } = collectionFixture(t);
  function snapshot() {
    const result = collect();
    assert.equal(result.status, 0, result.stderr);
    verifyExactInventory(output);
    const manifest = readJson(join(output, 'RELEASE.json'));
    assert.equal(manifest.schema, 'prts-mcp-release/v1');
    assert.equal(manifest.platforms.length, 5);
    assert.equal(manifest.packages.length, 9);
    assert.equal(manifest.files.filter(file => file.kind === 'pypi').length, 5);
    return { manifest, log: result.stdout };
  }
  const legacy = snapshot();
  for (const name of readdirSync(input)) {
    const attempt = name.endsWith('-darwin-x64') ? 3 : 1;
    renameSync(join(input, name), join(input, name + '-attempt-' + attempt));
  }
  const old = join(input, 'pypi-darwin-x64-attempt-1');
  const fresh = join(input, 'pypi-darwin-x64-attempt-3');
  cpSync(fresh, old, { recursive: true });
  const receipt = readJson(join(old, 'package.json'));
  const staleWheel = join(old, 'wheels', receipt.filename);
  writeFileSync(staleWheel, 'tampered');
  mkdirSync(join(input, 'native-darwin-x64-attempt-1'));
  const rerun = snapshot();
  assert.deepEqual(rerun.manifest, legacy.manifest);
  assert.equal(readFileSync(staleWheel, 'utf8'), 'tampered');
  for (const id of Object.keys(targets)) assert(rerun.log.includes(id + '=' + (id === 'darwin-x64' ? 3 : 1)));

  function reject(pattern) {
    const result = collect();
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, pattern);
    assert(!existsSync(join(output, 'RELEASE.json')));
  }
  const parked = join(input, 'parked');
  renameSync(fresh, parked);
  reject(/Missing pypi-darwin-x64-attempt-3/);
  renameSync(parked, fresh);
  const candidate = join(input, 'candidate-darwin-x64-attempt-3/candidate.json');
  const original = readJson(candidate);
  json(candidate, { ...original, commit: 'f'.repeat(40) });
  reject(/f{40}/);
  json(candidate, original);
  writeFileSync(join(fresh, 'wheels', receipt.filename), 'tampered');
  reject(/Wheel identity\/checksum differs/);
});

function makeWheelFixture(platDir, platform, commit) {
  const tags = {
    'linux-x64': 'manylinux_2_28_x86_64', 'linux-arm64': 'manylinux_2_28_aarch64',
    'darwin-x64': 'macosx_14_0_x86_64', 'darwin-arm64': 'macosx_14_0_arm64',
    'windows-x64': 'win_amd64',
  };
  const { os, target, arch } = targets[platform];
  const ext = os === 'win32' ? '.exe' : '';
  const tag = tags[platform];
  const productVersion = version;
  const pyVersion = productVersion.replace(/-dev\.(\d+)$/, '.dev$1').replace(/-alpha\.(\d+)$/, 'a$1').replace(/-beta\.(\d+)$/, 'b$1').replace(/-rc\.(\d+)$/, 'rc$1');
  const nativeBytes = Buffer.from('synthetic native server');
  const managementBytes = Buffer.from('synthetic management cli');
  const licenseBytes = readFileSync(join(project, 'LICENSE'));
  const noticeBytes = readFileSync(join(project, 'NOTICE'));
  const quickjsBytes = Buffer.from('QuickJS notice\n');
  const crateBytes = Buffer.from('MIT crate notice\n');
  const stdlibCopyrightBytes = Buffer.from('<html>Rust stdlib</html>\n');
  const stdlibMitBytes = Buffer.from('Rust MIT notice\n');
  const thirdPartyBytes = Buffer.from(JSON.stringify({
    scope: 'locked normal/build dependency closure',
    rustStandardLibrary: 'licenses/rust-standard-library/COPYRIGHT-library.html',
    nativeRegexp: 'licenses/native-regexp-NOTICES.txt',
    packages: [{ name: 'test', version: '1.0.0', license: 'MIT', notices: ['LICENSE'] }],
  }, null, 2) + '\n');
  const nativeSha256 = hash(nativeBytes);
  const managementSha256 = hash(managementBytes);
  const thirdPartySha256 = hash(thirdPartyBytes);
  const licenseFiles = {
    LICENSE: hash(licenseBytes),
    NOTICE: hash(noticeBytes),
    'licenses/native-regexp-NOTICES.txt': hash(quickjsBytes),
    'licenses/rust-standard-library/COPYRIGHT-library.html': hash(stdlibCopyrightBytes),
    'licenses/rust-standard-library/licenses/MIT.txt': hash(stdlibMitBytes),
    'licenses/test-1.0.0/LICENSE': hash(crateBytes),
  };
  const py = process.platform === 'win32' ? 'python' : 'python3';

  const wheelsDir = join(platDir, 'wheels');
  mkdirSync(wheelsDir, { recursive: true });
  const filename = `prts_mcp-${pyVersion}-py3-none-${tag}.whl`;
  const wheelPath = join(wheelsDir, filename);
  const nativeSums = [
    `${nativeSha256}  bin/prts-mcp-ghcr${ext}`,
    `${managementSha256}  bin/prtsctl${ext}`,
    `${thirdPartySha256}  THIRD-PARTY.json`,
    ...Object.entries(licenseFiles).map(([rel, digest]) => `${digest}  ${rel}`),
  ].join('\n') + '\n';
  const dist = `prts_mcp-${pyVersion}.dist-info`;
  const metadata = [
    'Metadata-Version: 2.5',
    'Name: prts-mcp',
    `Version: ${pyVersion}`,
    'Requires-Python: >=3.11',
    'License-Expression: LicenseRef-MITNC-1.0',
    ...Object.keys(licenseFiles).sort().map(rel => `License-File: ${rel}`),
    '',
    'Synthetic test wheel.\n',
  ].join('\n');
  const wheelMeta = `Wheel-Version: 1.0\nGenerator: test\nRoot-Is-Purelib: false\nTag: py3-none-${tag}\n`;
  const entryPoints = '[console_scripts]\nprts-mcp = prts_mcp.server:main\nprtsctl = prts_mcp.server:management_main\n';
  const nativeReceipt = { schema: 'prts-mcp-pypi/v1', productVersion, version: pyVersion, platform, commit, nativeSha256, managementSha256 };
  const buildJson = { version: productVersion, platform, commit, dirty: false };
  const wheelMembers = [
    ['prts_mcp/__init__.py', '', false],
    ['prts_mcp/server.py', '', false],
    ['prts_mcp/BUILD.json', JSON.stringify(buildJson), false],
    ['prts_mcp/ABI.json', JSON.stringify({ platform: target }), false],
    ['prts_mcp/THIRD-PARTY.json', thirdPartyBytes.toString('base64'), true],
    ['prts_mcp/NATIVE.json', JSON.stringify(nativeReceipt), false],
    [`prts_mcp/_native/prts-mcp-ghcr${ext}`, nativeBytes.toString('base64'), os === 'win32' ? true : 'exec'],
    [`prts_mcp/_native/prtsctl${ext}`, managementBytes.toString('base64'), os === 'win32' ? true : 'exec'],
    [`${dist}/METADATA`, metadata, false],
    [`${dist}/WHEEL`, wheelMeta, false],
    [`${dist}/entry_points.txt`, entryPoints, false],
    [`${dist}/licenses/LICENSE`, licenseBytes.toString('base64'), true],
    [`${dist}/licenses/NOTICE`, noticeBytes.toString('base64'), true],
    [`${dist}/licenses/licenses/native-regexp-NOTICES.txt`, quickjsBytes.toString('base64'), true],
    [`${dist}/licenses/licenses/rust-standard-library/COPYRIGHT-library.html`, stdlibCopyrightBytes.toString('base64'), true],
    [`${dist}/licenses/licenses/rust-standard-library/licenses/MIT.txt`, stdlibMitBytes.toString('base64'), true],
    [`${dist}/licenses/licenses/test-1.0.0/LICENSE`, crateBytes.toString('base64'), true],
  ];
  execFileSync(py, ['-c', `
import base64, csv, hashlib, io, json, sys, zipfile
wheel_path, dist, members = sys.argv[1], sys.argv[2], json.loads(sys.argv[3])
rows = []
with zipfile.ZipFile(wheel_path, 'w') as zf:
    for name, payload, mode in members:
        data = base64.b64decode(payload) if mode in (True, 'exec') else payload.encode('utf-8')
        info = zipfile.ZipInfo(name)
        if mode == 'exec':
            info.external_attr = 0o100755 << 16
        zf.writestr(info, data)
        digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b'=').decode()
        rows.append((name, 'sha256=' + digest, str(len(data))))
    record = dist + '/RECORD'
    rows.append((record, '', ''))
    buf = io.StringIO()
    csv.writer(buf, lineterminator='\\n').writerows(rows)
    zf.writestr(record, buf.getvalue().encode('utf-8'))
`, wheelPath, dist, JSON.stringify(wheelMembers)], { cwd: project, stdio: 'inherit' });

  const receipt = {
    ...nativeReceipt,
    filename,
    sha256: hash(readFileSync(wheelPath)),
    thirdPartySha256,
    licenseFiles,
  };
  const checks = [...requiredChecks];
  if (platform !== 'windows-x64') checks.splice(checks.indexOf('missing-native'), 0, 'readonly-install');
  const evidence = { ...receipt, native: true, arch, checks };
  writeFileSync(join(platDir, 'package.json'), JSON.stringify(receipt));
  writeFileSync(join(platDir, 'pypi-evidence.json'), JSON.stringify(evidence));

  return { nativeSums, receipt, evidence };
}

function makeCandidateArchive(archivePath, sumsText, metadata = {}) {
  const stage = mkdtempSync(join(dirname(archivePath), 'stage-'));
  try {
    writeFileSync(join(stage, 'SHA256SUMS'), sumsText);
    for (const [name, value] of Object.entries(metadata)) json(join(stage, name), value);
    rmSync(archivePath, { force: true });
    if (archivePath.endsWith('.zip')) {
      execFileSync('zip', ['-qr', archivePath, '.'], { cwd: stage });
    } else {
      execFileSync('tar', ['-czf', archivePath, '-C', stage, '.']);
    }
  } finally { rmSync(stage, { recursive: true, force: true }); }
}

test('collection handoff extracts TAR and Windows ZIP SHA256SUMS, accepts matching wheels, and rejects digest mismatches', () => {
  const dir = mkdtempSync(join(tmpdir(), 'prts-pypi-evidence-test-'));
  try {
    const commit = 'abc123def456';
    for (const platform of ['linux-x64', 'windows-x64']) {
      const { os } = targets[platform];
      const platDir = join(dir, platform);
      const { nativeSums, receipt, evidence } = makeWheelFixture(platDir, platform, commit);
      const { licenseFiles, thirdPartySha256, productVersion } = receipt;
      const archivePath = join(dir, `candidate-${platform}.${os === 'win32' ? 'zip' : 'tar.gz'}`);
      makeCandidateArchive(archivePath, nativeSums);
      const extracted = readNativeArchivePypiInventory(archivePath, os);
      const verified = verifyPypi(platDir, platform, productVersion, commit, extracted.nativeSha256, extracted.managementSha256, extracted.licenseFiles, extracted.thirdPartySha256);
      assert.deepEqual(verified, receipt);

      // Same-path notice digest mismatch inside the native archive is rejected
      makeCandidateArchive(archivePath, nativeSums.replace(licenseFiles['licenses/native-regexp-NOTICES.txt'], '0'.repeat(64)));
      const badNotice = readNativeArchivePypiInventory(archivePath, os);
      assert.throws(
        () => verifyPypi(platDir, platform, productVersion, commit, badNotice.nativeSha256, badNotice.managementSha256, badNotice.licenseFiles, badNotice.thirdPartySha256),
        assert.AssertionError
      );
      // Same-path THIRD-PARTY.json digest mismatch inside the native archive is rejected
      makeCandidateArchive(archivePath, nativeSums.replace(thirdPartySha256, 'f'.repeat(64)));
      const badTp = readNativeArchivePypiInventory(archivePath, os);
      assert.throws(
        () => verifyPypi(platDir, platform, productVersion, commit, badTp.nativeSha256, badTp.managementSha256, badTp.licenseFiles, badTp.thirdPartySha256),
        assert.AssertionError
      );
      // Missing expected inventory or mismatched evidence is rejected
      assert.throws(
        () => verifyPypi(platDir, platform, productVersion, commit, extracted.nativeSha256, extracted.managementSha256, undefined, extracted.thirdPartySha256),
        /Expected native license inventory is required/
      );
      writeFileSync(join(platDir, 'pypi-evidence.json'), JSON.stringify({ ...evidence, licenseFiles: { ...licenseFiles, 'licenses/native-regexp-NOTICES.txt': '0'.repeat(64) } }));
      assert.throws(
        () => verifyPypi(platDir, platform, productVersion, commit, extracted.nativeSha256, extracted.managementSha256, extracted.licenseFiles, extracted.thirdPartySha256),
        assert.AssertionError
      );
    }
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

test('Docker pre-write fails closed with zero writes on mixed auth errors containing not found', () => {
  const version = '3.0.0-alpha.1';
  const amdRef = `ghcr.io/3akhp/prts-mcp:${version}-linux-x64`;
  const f1 = fixture('fresh', version, {
    responses: { [`pull|${amdRef}`]: [{ stderr: 'unauthorized: denied: manifest not found' }] },
  });
  try {
    const r = f1.run('publish-docker');
    assert.notEqual(r.status, 0);
    assert.match(r.stderr, /\[auth\]/);
    assert(!f1.commands().some(c => c.args[0] === 'push' || (c.args[0] === 'buildx' && c.args[2] === 'create')));
  } finally { f1.cleanup(); }

  const verRef = `ghcr.io/3akhp/prts-mcp:${version}`;
  const f2 = fixture('fresh', version, {
    existingArch: [amdRef, `ghcr.io/3akhp/prts-mcp:${version}-linux-arm64`],
    responses: { [`inspect-raw|${verRef}`]: [{ stderr: 'unauthorized: denied: manifest not found' }] },
  });
  try {
    const r = f2.run('publish-docker');
    assert.notEqual(r.status, 0);
    assert.match(r.stderr, /\[auth\]/);
    assert(!f2.commands().some(c => c.args[0] === 'push' || (c.args[0] === 'buildx' && c.args[2] === 'create')));
  } finally { f2.cleanup(); }
});

test('Docker pre-write fails closed with zero writes on null or invalid JSON responses', () => {
  const version = '3.0.0-alpha.1';
  const amdRef = `ghcr.io/3akhp/prts-mcp:${version}-linux-x64`;
  const armRef = `ghcr.io/3akhp/prts-mcp:${version}-linux-arm64`;
  const verRef = `ghcr.io/3akhp/prts-mcp:${version}`;

  for (const payload of ['null', '{not-json']) {
    const fImg = fixture('fresh', version, {
      existingArch: [amdRef],
      responses: { [`image-inspect|${amdRef}`]: [{ stdout: payload }] },
    });
    try {
      const r = fImg.run('publish-docker');
      assert.notEqual(r.status, 0);
      assert(!fImg.commands().some(c => c.args[0] === 'push' || (c.args[0] === 'buildx' && c.args[2] === 'create')));
    } finally { fImg.cleanup(); }

    const fIdx = fixture('fresh', version, {
      existingArch: [amdRef, armRef],
      responses: { [`inspect-raw|${verRef}`]: [{ stdout: payload }] },
    });
    try {
      const r = fIdx.run('publish-docker');
      assert.notEqual(r.status, 0);
      assert(!fIdx.commands().some(c => c.args[0] === 'push' || (c.args[0] === 'buildx' && c.args[2] === 'create')));
    } finally { fIdx.cleanup(); }
  }
});

test('second-architecture immutable Docker conflict fails before pushing the first architecture', () => {
  const version = '3.0.0-alpha.1';
  const armRef = `ghcr.io/3akhp/prts-mcp:${version}-linux-arm64`;
  const f = fixture('fresh', version, {
    existingArch: [armRef],
    conflictRefs: [armRef],
  });
  try {
    const r = f.run('publish-docker');
    assert.notEqual(r.status, 0);
    assert.match(r.stderr, /Immutable version image differs/);
    assert.equal(f.commands().filter(c => c.args[0] === 'push').length, 0);
    assert.equal(f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create').length, 0);
  } finally { f.cleanup(); }
});

test('valid sha256 remote digest whose identity mismatches audited local image is rejected without retry', () => {
  const version = '3.0.0-alpha.1';
  const amdRef = `ghcr.io/3akhp/prts-mcp:${version}-linux-x64`;
  for (const [label, extra] of [
    ['wrong-id', { mismatchId: IMAGE_IDS.wrong, mismatchArch: 'amd64' }],
    ['wrong-arch', { mismatchId: IMAGE_IDS['linux-x64'], mismatchArch: 'arm64' }],
  ]) {
    const f = fixture('fresh', version, {
      ...extra,
      responses: { [`inspect-digest|${amdRef}`]: [{ stdout: `${DOCKER_MANIFEST_V2} ${MANIFEST_DIGESTS.mismatch}` }] },
    });
    try {
      const r = f.run('publish-docker');
      assert.notEqual(r.status, 0, label);
      assert.match(r.stderr, /\[identity_conflict\]/);
      assert.equal(f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'inspect' && c.args.includes('--format')).length, 1);
      assert.equal(f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create').length, 0);
    } finally { f.cleanup(); }
  }
});

test('fresh Docker push retries transient readback failures without replaying push', () => {
  const version = '3.0.0-alpha.1';
  const amdRef = `ghcr.io/3akhp/prts-mcp:${version}-linux-x64`;
  const armDigestRef = `ghcr.io/3akhp/prts-mcp@${MANIFEST_DIGESTS.arm64}`;
  const f = fixture('fresh', version, {
    responses: {
      [`inspect-digest|${amdRef}`]: [
        { stderr: 'manifest unknown' },
        { stdout: `${DOCKER_MANIFEST_V2} ${MANIFEST_DIGESTS.amd64}` },
      ],
      [`pull|${armDigestRef}`]: [
        { stderr: 'unexpected status from HEAD request: 503 Service Unavailable' },
        { exit: 0 },
      ],
    },
  });
  try {
    const r = f.run('publish-docker');
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stderr, /DOCKER_READBACK_RETRY:.*category=absent/);
    assert.match(r.stderr, /DOCKER_READBACK_RETRY:.*category=transient/);
    assert.equal(f.commands().filter(c => c.args[0] === 'push').length, 2);
  } finally { f.cleanup(); }
});

test('immutable version tag retries transient readback failure but rejects content conflict immediately', () => {
  const version = '3.0.0-alpha.1';
  const verRef = `ghcr.io/3akhp/prts-mcp:${version}`;
  const matchJson = JSON.stringify({
    manifests: [
      { digest: MANIFEST_DIGESTS.amd64, platform: { os: 'linux', architecture: 'amd64' } },
      { digest: MANIFEST_DIGESTS.arm64, platform: { os: 'linux', architecture: 'arm64' } },
    ],
  });
  const staleJson = JSON.stringify({
    manifests: [
      { digest: MANIFEST_DIGESTS.staleAmd64, platform: { os: 'linux', architecture: 'amd64' } },
      { digest: MANIFEST_DIGESTS.staleArm64, platform: { os: 'linux', architecture: 'arm64' } },
    ],
  });

  // 1st inspect-raw is pre-write (absent), 2nd is post-create attempt 1 (transient absent), 3rd succeeds.
  const fTransient = fixture('fresh', version, {
    responses: {
      [`inspect-raw|${verRef}`]: [
        { stderr: `ERROR: ${verRef}: not found` },
        { stderr: `ERROR: ${verRef}: not found` },
        { stdout: matchJson },
      ],
    },
  });
  try {
    const r = fTransient.run('publish-docker');
    assert.equal(r.status, 0, r.stderr);
    assert.equal(fTransient.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create' && c.args[4] === verRef).length, 1);
    assert.match(r.stderr, /DOCKER_READBACK_RETRY: op=immutable tag index readback/);
  } finally { fTransient.cleanup(); }

  // 1st inspect-raw is pre-write (absent), 2nd is post-create returning different digests -> immediate fail, no retry.
  const fConflict = fixture('fresh', version, {
    responses: {
      [`inspect-raw|${verRef}`]: [
        { stderr: `ERROR: ${verRef}: not found` },
        { stdout: staleJson },
      ],
    },
  });
  try {
    const r = fConflict.run('publish-docker');
    assert.notEqual(r.status, 0);
    assert.match(r.stderr, /\[conflict\]/);
    assert.equal(fConflict.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'inspect' && c.args[3] === verRef).length, 2);
    assert.equal(fConflict.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create').length, 1);
  } finally { fConflict.cleanup(); }
});

test('floating tags retry stale digests and immediately reject swapped platforms for both prerelease and stable releases', () => {
  const matchJson = JSON.stringify({
    manifests: [
      { digest: MANIFEST_DIGESTS.amd64, platform: { os: 'linux', architecture: 'amd64' } },
      { digest: MANIFEST_DIGESTS.arm64, platform: { os: 'linux', architecture: 'arm64' } },
    ],
  });
  const staleJson = JSON.stringify({
    manifests: [
      { digest: MANIFEST_DIGESTS.staleAmd64, platform: { os: 'linux', architecture: 'amd64' } },
      { digest: MANIFEST_DIGESTS.staleArm64, platform: { os: 'linux', architecture: 'arm64' } },
    ],
  });
  const swappedJson = JSON.stringify({
    manifests: [
      { digest: MANIFEST_DIGESTS.arm64, platform: { os: 'linux', architecture: 'amd64' } },
      { digest: MANIFEST_DIGESTS.amd64, platform: { os: 'linux', architecture: 'arm64' } },
    ],
  });

  // Prerelease: next retries stale digest and succeeds with one create per tag.
  {
    const nextRef = 'ghcr.io/3akhp/prts-mcp:next';
    const f = fixture('fresh', '3.0.0-alpha.1', {
      responses: { [`inspect-raw|${nextRef}`]: [{ stdout: staleJson }, { stdout: matchJson }] },
    });
    try {
      const r = f.run('publish-docker');
      assert.equal(r.status, 0, r.stderr);
      assert.match(r.stderr, /DOCKER_READBACK_RETRY: op=floating tag index readback target=ghcr\.io\/3akhp\/prts-mcp:next.*category=stale_digest/);
      assert.deepEqual(
        f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create').map(c => c.args[4]),
        ['ghcr.io/3akhp/prts-mcp:3.0.0-alpha.1', nextRef],
      );
    } finally { f.cleanup(); }
  }

  // Stable (RUST_STABLE_RELEASE_ENABLED=true): 3 and latest both retry stale digests and succeed.
  {
    const majorRef = 'ghcr.io/3akhp/prts-mcp:3';
    const latestRef = 'ghcr.io/3akhp/prts-mcp:latest';
    const f = fixture('fresh', '3.0.0', {
      responses: {
        [`inspect-raw|${majorRef}`]: [{ stdout: staleJson }, { stdout: matchJson }],
        [`inspect-raw|${latestRef}`]: [{ stdout: staleJson }, { stdout: matchJson }],
      },
    });
    try {
      f.env.RUST_STABLE_RELEASE_ENABLED = 'true';
      const r = f.run('publish-docker');
      assert.equal(r.status, 0, r.stderr);
      assert.deepEqual(
        f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create').map(c => c.args[4]),
        ['ghcr.io/3akhp/prts-mcp:3.0.0', majorRef, latestRef],
      );
    } finally { f.cleanup(); }
  }

  // Floating tag platform swap fails immediately without retry (both prerelease next and stable 3).
  for (const [version, stable, targetRef] of [
    ['3.0.0-alpha.1', false, 'ghcr.io/3akhp/prts-mcp:next'],
    ['3.0.0', true, 'ghcr.io/3akhp/prts-mcp:3'],
  ]) {
    const f = fixture('fresh', version, {
      responses: { [`inspect-raw|${targetRef}`]: [{ stdout: swappedJson }] },
    });
    try {
      if (stable) f.env.RUST_STABLE_RELEASE_ENABLED = 'true';
      const r = f.run('publish-docker');
      assert.notEqual(r.status, 0);
      assert.match(r.stderr, /\[structural\]/);
      assert.equal(f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'inspect' && c.args[3] === targetRef).length, 1);
      assert(!f.commands().some(c => c.args[0] === 'buildx' && c.args[2] === 'create' && c.args[4] === 'ghcr.io/3akhp/prts-mcp:latest'));
    } finally { f.cleanup(); }
  }
});

test('single-arch tag resolving to an index manifest or missing RepoDigests is rejected without creating indexes', () => {
  const version = '3.0.0-alpha.1';
  const amdRef = `ghcr.io/3akhp/prts-mcp:${version}-linux-x64`;
  const amdDigestRef = `ghcr.io/3akhp/prts-mcp@${MANIFEST_DIGESTS.amd64}`;

  // Single-arch tag pointing to an OCI image index is rejected immediately (non-retryable structural error).
  {
    const f = fixture('fresh', version, {
      responses: { [`inspect-digest|${amdRef}`]: [{ stdout: `${OCI_INDEX_V1} ${MANIFEST_DIGESTS.amd64}` }] },
    });
    try {
      const r = f.run('publish-docker');
      assert.notEqual(r.status, 0);
      assert.match(r.stderr, /\[structural\].*single-architecture image manifest/);
      assert.equal(f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'inspect' && c.args.includes('--format')).length, 1);
      assert.equal(f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create').length, 0);
    } finally { f.cleanup(); }
  }

  // Omitted or mismatched RepoDigests on by-digest inspect fails closed immediately.
  for (const [label, payload] of [
    ['omitted', JSON.stringify([{ Id: IMAGE_IDS['linux-x64'], Architecture: 'amd64', Os: 'linux' }])],
    ['mismatched', JSON.stringify([{ Id: IMAGE_IDS['linux-x64'], Architecture: 'amd64', Os: 'linux', RepoDigests: [`ghcr.io/3akhp/prts-mcp@${MANIFEST_DIGESTS.mismatch}`] }])],
  ]) {
    const f = fixture('fresh', version, {
      responses: { [`image-inspect|${amdDigestRef}`]: [{ stdout: payload }] },
    });
    try {
      const r = f.run('publish-docker');
      assert.notEqual(r.status, 0, label);
      assert.match(r.stderr, /\[identity_conflict\].*RepoDigests/);
      assert.equal(f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create').length, 0);
    } finally { f.cleanup(); }
  }
});

test('idempotent Docker recovery reuses matching remote images and immutable index without redundant writes', () => {
  const version = '3.0.0';
  const amdRef = `ghcr.io/3akhp/prts-mcp:${version}-linux-x64`;
  const armRef = `ghcr.io/3akhp/prts-mcp:${version}-linux-arm64`;
  const verRef = `ghcr.io/3akhp/prts-mcp:${version}`;
  const matchJson = JSON.stringify({
    manifests: [
      { digest: MANIFEST_DIGESTS.amd64, platform: { os: 'linux', architecture: 'amd64' } },
      { digest: MANIFEST_DIGESTS.arm64, platform: { os: 'linux', architecture: 'arm64' } },
    ],
  });

  // Full reuse: both arch images and immutable version index already exist -> 0 pushes, only floating tags created.
  {
    const f = fixture('fresh', version, {
      existingArch: [amdRef, armRef],
      responses: { [`inspect-raw|${verRef}`]: [{ stdout: matchJson }] },
    });
    try {
      f.env.RUST_STABLE_RELEASE_ENABLED = 'true';
      const r = f.run('publish-docker');
      assert.equal(r.status, 0, r.stderr);
      assert.match(r.stdout, /DOCKER_EXISTING_VERIFIED:.*linux-x64/);
      assert.match(r.stdout, /DOCKER_EXISTING_VERIFIED:.*linux-arm64/);
      assert.match(r.stdout, /DOCKER_INDEX_EXISTING_VERIFIED: ghcr\.io\/3akhp\/prts-mcp:3\.0\.0/);
      assert.equal(f.commands().filter(c => c.args[0] === 'push').length, 0);
      assert.deepEqual(
        f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create').map(c => c.args[4]),
        ['ghcr.io/3akhp/prts-mcp:3', 'ghcr.io/3akhp/prts-mcp:latest'],
      );
    } finally { f.cleanup(); }
  }

  // Partial reuse: linux-x64 already exists, linux-arm64 is absent -> only linux-arm64 pushed, all indexes created.
  {
    const f = fixture('fresh', version, {
      existingArch: [amdRef],
    });
    try {
      f.env.RUST_STABLE_RELEASE_ENABLED = 'true';
      const r = f.run('publish-docker');
      assert.equal(r.status, 0, r.stderr);
      assert.match(r.stdout, /DOCKER_EXISTING_VERIFIED:.*linux-x64/);
      assert.match(r.stdout, /DOCKER_PREFLIGHT_ABSENT:.*linux-arm64/);
      assert.deepEqual(
        f.commands().filter(c => c.args[0] === 'push').map(c => c.args[1]),
        [armRef],
      );
      assert.deepEqual(
        f.commands().filter(c => c.args[0] === 'buildx' && c.args[2] === 'create').map(c => c.args[4]),
        [verRef, 'ghcr.io/3akhp/prts-mcp:3', 'ghcr.io/3akhp/prts-mcp:latest'],
      );
    } finally { f.cleanup(); }
  }
});

test('release workflows pin external actions, hash C/FFI native cache inputs, and validate installers and npm libc', () => {
  const workflow = name => readFileSync(join(project, '.github/workflows', name + '.yml'), 'utf8');
  for (const name of ['release-rust', 'native-platforms', 'native-cache-warm', 'cargo-source', 'pages']) {
    const usesMatches = [...workflow(name).matchAll(/^\s*-?\s*uses:\s*([^\s#]+)/gm)].map(m => m[1]);
    assert(usesMatches.length > 0, `expected uses entries in ${name}.yml`);
    for (const ref of usesMatches) {
      if (ref.startsWith('./')) continue;
      assert.match(ref, /@[0-9a-f]{40}$/, `${name}.yml must pin external action ${ref} to a 40-char commit SHA`);
    }
  }
  for (const name of ['native-platforms', 'native-cache-warm']) {
    const text = workflow(name);
    const cacheKeys = [...text.matchAll(/^\s*key:\s*(native-v\d+-.+)$/gm)].map(m => m[1]);
    assert.equal(cacheKeys.length, 2, `${name}.yml must define restore and save native cache keys`);
    for (const key of cacheKeys) {
      for (const required of ["'build.rs'", "'native/**'", "'vendor/**'"]) {
        assert(key.includes(required), `${name}.yml cache key missing ${required}: ${key}`);
      }
    }
  }
  const warm = workflow('native-cache-warm');
  for (const pathEntry of ['- build.rs', '- native/**', '- vendor/**']) {
    assert(warm.includes(pathEntry), `native-cache-warm.yml push paths missing ${pathEntry}`);
  }
  const linuxBuild = readFileSync(join(project, 'tools/native/linux-build.sh'), 'utf8');
  const dockerSource = readFileSync(join(project, 'packaging/docker/Dockerfile.source'), 'utf8');
  assert(!linuxBuild.includes('sh.rustup.rs'), 'linux-build.sh must not execute unverified sh.rustup.rs');
  assert(!dockerSource.includes('sh.rustup.rs'), 'Dockerfile.source must not execute unverified sh.rustup.rs');
  assert(linuxBuild.includes('sha256sum -c -'), 'linux-build.sh must verify rustup-init checksum');
  assert(dockerSource.includes('sha256sum -c -'), 'Dockerfile.source must verify rustup-init checksum');
  const releaseRust = workflow('release-rust');
  assert(releaseRust.includes('npm install --global --ignore-scripts'), 'release-rust.yml must install npm CLI with --ignore-scripts');
  assert(releaseRust.includes('sha512-Zov8KhamNneiLdELtj5YALtNmJW4L4fCLTzjfpzXG2w6MSHcf0UxgdlK5uloCuksWT+7mGUU7wi79cO6RqivPg=='), 'release-rust.yml must verify npm tarball integrity');
  const packMjs = readFileSync(join(project, 'tools/npm/pack.mjs'), 'utf8');
  const registryMjs = readFileSync(join(project, 'tools/npm/registry.mjs'), 'utf8');
  assert(packMjs.includes("libc: ['glibc']"), 'tools/npm/pack.mjs must declare libc as an array');
  assert(registryMjs.includes("libc:['glibc']"), 'tools/npm/registry.mjs must declare libc as an array');
});
