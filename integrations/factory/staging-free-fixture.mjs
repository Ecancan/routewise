#!/usr/bin/node
// Test only. Never install this in the worker or broker image.
import assert from 'node:assert/strict';
import { execFile, execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import { fileURLToPath } from 'node:url';
import { startFreeBroker } from './free-broker.mjs';
import { MODEL } from './free-wire.mjs';

const worker = '/usr/local/libexec/routewise/factory/run-worker';
const jobs = '/var/lib/routewise-worker/jobs';
const socket = '/run/routewise-factory-free/inference.sock';
const dir = '/etc/routewise/factory';
const project = 'factory-fixture';
const target = { id: 'pilot-free', adapter: 'openrouter-free-v1', model: MODEL, billing: 'free' };
const clean = { PATH: '/usr/bin:/bin', HOME: '/nonexistent', LANG: 'C.UTF-8',
  GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: '/dev/null', GIT_TERMINAL_PROMPT: '0' };
const run = (program,args,opts = {}) => execFileSync(program,args,{cwd:'/',env:clean,timeout:15000,encoding:'utf8',...opts}).trim();
const git = (repo,...args) => run('/usr/bin/git',['--git-dir',repo,...args]);
const read = p => JSON.parse(fs.readFileSync(p,'utf8'));

assert.equal(process.platform,'linux','disposable Linux worker is required');
assert.ok(Number(process.versions.node.split('.')[0]) >= 26,'Node 26+ is required');
assert.equal(run('/usr/bin/id',['-un']),'routewise-worker');
assert.ok(!fs.existsSync(`${dir}/credentials`),'fixture host must not have publisher credentials');
assert.ok(!fs.existsSync(socket),'never replace a broker socket');
const registry = read(`${dir}/projects.json`);
assert.deepEqual(Object.keys(registry),[project],'fixture-only registry required');
const p = registry[project], revision = p.revision;
assert.match(revision,/^[0-9a-f]{40}$/);
assert.equal(p.repo,'fixture/sample');
assert.equal(p.base,'main');
assert.equal(p.broker_socket,socket);
assert.equal(p.model,MODEL);
assert.equal(p.free_target,target.id);
assert.deepEqual(p.editable,['greeting.txt']);
assert.deepEqual(p.checks,['/usr/local/bin/factory-fixture-check']);
assert.deepEqual(p.retry_codes,[42]);
assert.equal(p.max_fixes,1);
assert.equal(git(p.mirror,'rev-parse','refs/heads/main'),revision);
assert.equal(git(p.mirror,'ls-tree','--name-only',revision),'greeting.txt');
assert.equal(git(p.mirror,'show',`${revision}:greeting.txt`),'base');
for (const [installed,source] of [
  [worker,'./run-worker'],
  ['/usr/local/libexec/routewise/factory/worker.mjs','./worker.mjs'],
  ['/usr/local/libexec/routewise/factory/free-wire.mjs','./free-wire.mjs'],
  ['/usr/local/libexec/routewise/factory-podman-test','../../scripts/factory-podman-test.sh'],
]) assert.ok(fs.readFileSync(installed).equals(fs.readFileSync(fileURLToPath(new URL(source,import.meta.url)))),`installed byte mismatch: ${installed}`);
const uid = process.getuid();
const pod = (...args) => run('/usr/bin/podman',['--remote=false',...args],{env:{...clean,
  HOME:'/var/lib/routewise-worker',XDG_RUNTIME_DIR:`/run/user/${uid}`,DBUS_SESSION_BUS_ADDRESS:`unix:path=/run/user/${uid}/bus`}});
assert.equal(pod('info','--format','{{.Host.Security.Rootless}} {{.Host.CgroupManager}}'),'true systemd');
for (const image of [p.editor_image,p.image]) {
  assert.match(image,/^[0-9a-f]{64}$/);
  assert.equal(pod('image','inspect','--format','{{.Id}}',image),image);
}
const job = randomUUID();
const path = `${jobs}/${job}`;
const objects = `${path}/objects.git`;
const containers = () => pod('ps','-aq','--filter',`label=io.routewise.factory.job=${job}`);
assert.equal(containers(),'');
process.stderr.write(`fixture job: ${job}\n`);
const task = 'Set the synthetic greeting to merhaba.';
const base = {version:2,stage:'work',project,revision,job_id:job.replaceAll('-',''),task,target,target_attempt:1};
const call = input => new Promise((resolve,reject) => {
  const child = execFile(worker,[],{cwd:'/',env:clean,timeout:180000,maxBuffer:4096},(err,out) => {
    if (err) return reject(Error('production worker did not finish normally'));
    try { resolve(JSON.parse(out)); } catch (e) { reject(e); }
  });
  child.stdin.on('error',reject);
  child.stdin.end(JSON.stringify(input)+'\n');
});

let posts = 0, correction = false;
const receipts = [];
const broker = await startFreeBroker({socket,token:'synthetic-fixture-only',audit: r => receipts.push(r),
  transport: async (url,opts) => {
    // No network transport, regardless of the requested endpoint.
    assert.equal(new URL(url).origin,'https://openrouter.ai');
    if (opts.method === 'GET') return Response.json({data:{id:MODEL,endpoints:[{model_id:MODEL,
      tag:'recursive/bf16',provider_name:'Recursive',status:0,pricing:{prompt:0,completion:0,request:0},
      supported_parameters:['tools','max_tokens'],supports_tool_choice:{auto:true},native_tools:{}}]}});
    const {messages,provider,model} = JSON.parse(opts.body);
    assert.equal(model,MODEL);
    assert.equal(provider.allow_fallbacks,false);
    assert.deepEqual(provider.only,['recursive/bf16']);
    assert.deepEqual(provider.max_price,{prompt:0,completion:0,image:0,request:0});
    const n = posts++ % 3;
    const text = correction ? 'merhaba\n' : 'wrong\n';
    const call = (name,args) => ({role:'assistant',tool_calls:[{id:`fixture_${name}`,type:'function',
      function:{name,arguments:JSON.stringify(args)}}]});
    let message;
    if (n === 0) {
      if (correction) assert.match(messages.at(-1).content,/Fixed checks exited 42/);
      message = call('read',{path:'greeting.txt'});
    } else {
      const result = JSON.parse(messages.at(-1).content);
      assert.equal(result.ok,true);
      if (n === 1) {
        assert.equal(result.result.text,correction ? 'wrong\n' : 'base\n');
        message = call('replace',{path:'greeting.txt',expect_sha256:result.result.sha256,text});
      } else message = {role:'assistant',content:'Done'};
    }
    return Response.json({id:`fixture-gen-${posts}`,model:MODEL,provider:'Recursive',usage:{cost:0},
      choices:[{index:0,finish_reason:message.tool_calls ? 'tool_calls' : 'stop',message}]});
  }});
try {
  const edit = {...base,role:'edit',attempt:1,checkpoint:revision};
  assert.deepEqual(await call({...edit,target:{...target,billing:'subscription'}}),{outcome:'not_started',reason:'capability'});
  assert.equal(posts,0);
  assert.ok(!fs.existsSync(path));
  const red = await call(edit);
  assert.equal(red.outcome,'retryable_test_failure');
  assert.equal(red.evidence.receipt,'fixture-gen-3');
  assert.match(read(`${path}/attempt-1/failure.json`).observation,/Fixed checks exited 42/);
  assert.equal(git(objects,'rev-parse','refs/heads/attempt-1'),red.checkpoint);
  assert.equal(git(objects,'rev-parse',`${red.checkpoint}^`),revision);
  assert.equal(containers(),'');
  const fix = {...base,role:'fix',attempt:2,checkpoint:red.checkpoint};
  assert.deepEqual(await call({...fix,checkpoint:revision}),{outcome:'failed'});
  assert.equal(posts,3);
  correction = true;
  const green = await call(fix);
  assert.equal(green.outcome,'ready');
  assert.deepEqual(green.evidence,{actual_model:MODEL,billing:'free',receipt:'fixture-gen-6'});
  assert.equal(git(objects,'rev-parse',`${green.checkpoint}^`),red.checkpoint);
  assert.equal(git(objects,'rev-parse','refs/heads/attempt-2'),green.checkpoint);
  assert.equal(git(objects,'show',`${green.checkpoint}:greeting.txt`),'merhaba');
  assert.equal(git(objects,'diff','--name-only',revision,green.checkpoint),'greeting.txt');
  const manifest = read(`${path}/manifest.json`);
  assert.equal(manifest.version,2);
  assert.equal(manifest.commit,green.checkpoint);
  assert.equal(manifest.tree,git(objects,'rev-parse',`${green.checkpoint}^{tree}`));
  assert.deepEqual(fs.readdirSync(`${path}/attempt-1`),['failure.json']);
  assert.deepEqual(fs.readdirSync(`${path}/attempt-2`),[]);
  assert.ok(!fs.existsSync(`${path}/tree`) && !fs.existsSync(`${path}/publish-intent.json`));
  assert.equal(containers(),'');
  assert.equal(posts,6);
  assert.equal(receipts.length,6);
  process.stdout.write(JSON.stringify({job,revision,red:{commit:red.checkpoint,exit:42},
    green:{commit:manifest.commit,tree:manifest.tree,exit:0},containers:0,fixture:true,published:false})+'\n');
} finally {
  await new Promise(resolve => broker.close(resolve));
  assert.ok(!fs.existsSync(socket),'fixture socket remains');
  assert.equal(containers(),'','do not replay; reconcile exact job label offline');
}
