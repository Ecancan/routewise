import { test } from 'node:test';
import assert from 'node:assert/strict';
import * as fs from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { join, relative } from 'node:path';
import { spawn, spawnSync } from 'node:child_process';
import { createConnection } from 'node:net';
import { once } from 'node:events';
import { createHash } from 'node:crypto';

const MODEL = 'recursive/flint-v1.1:free';
const dir = fileURLToPath(new URL('.', import.meta.url));
const hash = (s) => createHash('sha256').update(s).digest('hex');
const target = 'greeting.txt';
const call = (name, args) => ({role:'assistant',tool_calls:[{id:`call_${name}`,type:'function',function:{name,arguments:typeof args === 'string' ? args : JSON.stringify(args)}}]});
const response = (message, extra = {}) => Response.json({ id:'fixture',model:MODEL,provider:'Recursive',usage:{cost:0},choices:[{index:0,finish_reason:message.tool_calls ? 'tool_calls' : 'stop',message}],...extra });
const catalog = (pricing = {prompt:'0',completion:'0',discount:0}) => Response.json({data:{id:MODEL,endpoints:[{model_id:MODEL,provider_name:'Recursive',tag:'recursive/bf16',status:0,pricing,supported_parameters:['tools','max_tokens'],supports_tool_choice:{auto:true},native_tools:{}}]}});
const done = () => response({role:'assistant',content:'done'});

async function fixture(t, replies, endpoint = catalog) {
  const { startFreeBroker } = await import('./free-broker.mjs');
  const root = await fs.mkdtemp(join(dir,'free-fixture-'));
  t.after(() => fs.rm(root,{recursive:true,force:true}));
  const work = join(root,'work'); await fs.mkdir(work);
  await fs.writeFile(join(work,target),'old\n');
  const socket = relative(process.cwd(),join(root,'b'));
  const requests = [];
  const server = await startFreeBroker({socket, token:'fixture-not-a-credential', transport:async (url, opts) => {
    if (opts.method === 'GET') { assert.match(url,/\/endpoints$/); return endpoint(); }
    assert.equal(url,'https://openrouter.ai/api/v1/chat/completions');
    const body = JSON.parse(opts.body); requests.push(body);
    const reply = replies.shift(); assert.ok(reply,'unexpected POST'); return reply(body);
  }});
  t.after(() => server.close());
  return {root,work,socket,requests,run:async (paths=[target],prompt='Edit the synthetic greeting only.') => {
    const script = `import {runEditor} from ${JSON.stringify(join(dir,'free-editor.mjs'))};
      let buf=''; for await (const chunk of process.stdin) buf+=chunk;
      try { process.stdout.write(JSON.stringify({receipt:await runEditor(JSON.parse(buf),...process.argv.slice(1))})); }
      catch (e) { process.stderr.write(e.message+'\\n'); process.exitCode=1; }`;
    const p = spawn(process.execPath,['--input-type=module','-e',script,work,socket],{env:{},stdio:['pipe','pipe','pipe']});
    let err='', out=''; p.stderr.on('data',b => {err+=b;}); p.stdout.on('data',b => {out+=b;});
    p.stdin.end(JSON.stringify({v:1,model:MODEL,prompt,paths,seconds:10})+'\n');
    const [code] = await once(p,'close'); return {code,err,...(out ? JSON.parse(out) : {})};
  }};
}

test('Unix route consumes a read result and applies a fresh hash replacement',async t => {
  const f = await fixture(t,[
    () => response(call('read',{path:target})),
    body => {
      const result=JSON.parse(body.messages.at(-1).content);
      assert.deepEqual(result,{ok:true,result:{text:'old\n',sha256:hash('old\n')}});
      return response(call('replace',{path:target,expect_sha256:result.result.sha256,text:'hello\n'}));
    }, () => done(),
  ]);
  assert.deepEqual(await f.run(),{code:0,err:'',receipt:'fixture'});
  assert.equal(await fs.readFile(join(f.work,target),'utf8'),'hello\n');
  assert.equal(f.requests.length,3);
  for (const b of f.requests) {
    assert.equal(b.model,MODEL);
    assert.deepEqual(b.provider,{only:['recursive/bf16'],order:['recursive/bf16'],allow_fallbacks:false,require_parameters:true,data_collection:'deny',max_price:{prompt:0,completion:0,request:0,image:0}});
    for (const field of ['models','plugins','web_search_options','route','transforms','parallel_tool_calls']) assert.equal(Object.hasOwn(b,field),false);
  }
});

test('sequential tool request is accepted; multiple returned calls are denied',async t => {
  const f=await fixture(t,[()=>response({role:'assistant',tool_calls:[
    {id:'call_a',type:'function',function:{name:'list',arguments:'{}'}},
    {id:'call_b',type:'function',function:{name:'list',arguments:'{}'}},
  ]})]);
  const out=await f.run();
  assert.equal(out.code,1);
  assert.match(out.err,/invalid_completion/);
  assert.equal(f.requests.length,1);
  assert.equal(await fs.readFile(join(f.work,target),'utf8'),'old\n');
});

for (const [name,reply,reason] of [
  ['upstream 403',()=>new Response('private',{status:403}),'upstream_denied'],
  ['upstream 429',()=>new Response('private',{status:429}),'rate_limited'],
  ['wrong model',()=>response(call('list',{}),{model:'something/paid'}),'wrong_identity'],
  ['wrong provider',()=>response(call('list',{}),{provider:'Other'}),'wrong_identity'],
  ['positive cost',()=>response(call('list',{}),{usage:{cost:0.001}}),'nonzero_or_unknown_cost'],
  ['missing cost',()=>response(call('list',{}),{usage:{}}),'nonzero_or_unknown_cost'],
  ['missing receipt',()=>response(call('list',{}),{id:null}),'invalid_completion'],
  ['duplicate tool key',()=>response(call('read','{"path":"x","\\u0070ath":"greeting.txt"}')),'invalid_completion'],
  ['unknown tool',()=>response(call('generate_report',{})),'invalid_completion'],
  ['malformed arguments',()=>response(call('read','{"path":')),'invalid_completion'],
]) test(name+' stops without fallback or edit',async t => {
  const f=await fixture(t,[reply]); const out=await f.run();
  assert.equal(out.code,1); assert.match(out.err,new RegExp(reason)); assert.doesNotMatch(out.err,/private/);
  assert.equal(f.requests.length,1); assert.equal(await fs.readFile(join(f.work,target),'utf8'),'old\n');
});

test('positive catalog request price blocks POST',async t => {
  const f=await fixture(t,[],()=>catalog({prompt:'0',completion:'0',request:'0.0001'}));
  assert.match((await f.run()).err,/ineligible_endpoint/); assert.equal(f.requests.length,0);
});

test('Unix broker denies an unregistered route or caller model before catalog or POST',async t => {
  const f=await fixture(t,[],()=>assert.fail('unexpected catalog lookup'));
  for (const input of [{v:1,id:1,route:'auto',prompt:'synthetic'},
    {v:1,id:1,route:'factory-free-pilot-v1',prompt:'synthetic',model:MODEL}]) {
    const s=createConnection({path:f.socket});
    await once(s,'connect'); s.write(JSON.stringify(input)+'\n');
    let body=''; for await (const b of s) body+=b;
    assert.deepEqual(JSON.parse(body),{v:1,id:1,error:'invalid_request'});
  }
  assert.equal(f.requests.length,0);
});

test('catalog drift after a tool result blocks the next inference',async t => {
  let attempts=0;
  const f=await fixture(t,[()=>response(call('read',{path:target}))],()=>
    ++attempts === 1 ? catalog() : catalog({prompt:'0',completion:'0',request:'1'}));
  assert.match((await f.run()).err,/ineligible_endpoint/);
  assert.equal(attempts,2); assert.equal(f.requests.length,1);
});

test('each attempt has a hard eight-inference ceiling',async t => {
  const f=await fixture(t,Array.from({length:8},(_,i)=>()=>{
    const m=call('read',{path:target}); m.tool_calls[0].id=`call_${i}`; return response(m);
  }));
  assert.match((await f.run()).err,/budget/);
  assert.equal(f.requests.length,8); assert.equal(await fs.readFile(join(f.work,target),'utf8'),'old\n');
});

test('synthetic edit fails a trusted check and a separate fix passes at its exact commit',async t => {
  const file=b=>JSON.parse(b.messages.at(-1).content).result;
  const f=await fixture(t,[
    ()=>response(call('read',{path:target})),
    b=>response(call('replace',{path:target,expect_sha256:file(b).sha256,text:'Good Morning\n'})),
    ()=>done(),
    b=>{
      assert.match(b.messages.at(-1).content,/expected lowercase good morning/);
      return response(call('read',{path:target}));
    },
    b=>{
      assert.equal(file(b).text,'Good Morning\n');
      return response(call('replace',{path:target,expect_sha256:file(b).sha256,text:'good morning\n'}));
    },
    ()=>done(),
  ]);
  const gitDir=join(f.root,'objects.git');
  const env={PATH:process.env.PATH,HOME:f.root,GIT_CONFIG_NOSYSTEM:'1',GIT_CONFIG_GLOBAL:'/dev/null',
    GIT_AUTHOR_NAME:'Fixture',GIT_COMMITTER_NAME:'Fixture',GIT_AUTHOR_EMAIL:'fixture@example.invalid',
    GIT_COMMITTER_EMAIL:'fixture@example.invalid',GIT_AUTHOR_DATE:'2026-01-01T00:00:00Z',GIT_COMMITTER_DATE:'2026-01-01T00:00:00Z'};
  const git=(args,input)=>{
    const r=spawnSync('git',['--git-dir',gitDir,...args],{env,input,encoding:'utf8'});
    assert.equal(r.status,0,r.stderr); return r.stdout;
  };
  git(['init','--bare','--object-format=sha1','--template=']);
  const snapshot=async parent=>{
    const blob=git(['hash-object','-w','--stdin'],await fs.readFile(join(f.work,target))).trim();
    const tree=git(['mktree'],`100644 blob ${blob}\t${target}\n`).trim();
    return git(['commit-tree',tree,...(parent ? ['-p',parent] : [])],'fixture\n').trim();
  };
  const check=async sha=>{
    const path=await fs.mkdtemp(join(f.root,'check-'));
    await fs.writeFile(join(path,target),git(['show',`${sha}:${target}`]));
    const program=`if (require('node:fs').readFileSync('${target}','utf8') !== 'good morning\\n') {
      process.stderr.write('expected lowercase good morning'); process.exit(42);
    }`;
    return spawnSync(process.execPath,['-e',program],{cwd:path,env:{},encoding:'utf8'});
  };
  const base=await snapshot();
  assert.equal((await f.run()).code,0);
  const failed=await snapshot(base);
  const red=await check(failed); assert.equal(red.status,42);
  assert.equal((await f.run([target],`Fix the trusted check: ${red.stderr}`)).code,0);
  const passed=await snapshot(failed);
  assert.equal(git(['rev-parse',`${passed}^`]).trim(),failed);
  assert.equal(git(['diff','--name-status',base,passed]).trim(),`M\t${target}`);
  assert.equal(git(['diff','--summary',base,passed]).trim(),'');
  assert.equal(git(['show',`${passed}:${target}`]),'good morning\n');
  assert.equal((await check(passed)).status,0);
  t.diagnostic(`fixture-only sha: base=${base} failed=${failed} exit=42 passed=${passed} exit=0`);
});

test('handler denies traversal, symlinks, hardlinks, executable and stale replacement',async t => {
  const { openEditor }=await import('./free-files.mjs');
  const root=await fs.mkdtemp(join(dir,'free-files-')); t.after(()=>fs.rm(root,{recursive:true,force:true}));
  const work=join(root,'work'); await fs.mkdir(work);
  const outside=join(root,'outside.txt'); await fs.writeFile(outside,'outside');
  await fs.symlink('..',join(work,'linked_dir')); await fs.symlink(outside,join(work,'symbol.txt'));
  await fs.link(outside,join(work,'hard.txt'));
  await fs.writeFile(join(work,'run.txt'),'exec',{mode:0o700});
  await fs.writeFile(join(work,target),'old\n',{mode:0o640});
  const editor=await openEditor(work,[target,'hard.txt','linked_dir/outside.txt','symbol.txt','run.txt']);
  for (const path of ['../outside.txt','linked_dir/outside.txt','symbol.txt','hard.txt','run.txt','.git/config','unregistered.txt']) {
    assert.deepEqual(await editor({op:'read',path}),{ok:false,error:'denied'});
  }
  assert.deepEqual(await editor({op:'list'}),{ok:true,result:{paths:[target]}});
  assert.deepEqual(await editor({op:'replace',path:target,expect_sha256:hash('wrong'),text:'new\n'}),{ok:false,error:'stale'});
  assert.deepEqual(await editor({op:'preflight'}),{ok:false,error:'disabled'});
  await editor({op:'replace',path:target,expect_sha256:hash('old\n'),text:'new\n'});
  assert.equal((await fs.stat(join(work,target))).mode & 0o777,0o640);
  assert.equal(await fs.readFile(outside,'utf8'),'outside');
});
