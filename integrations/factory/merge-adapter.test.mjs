import test from 'node:test';
import assert from 'node:assert/strict';
import { operate } from './merge-adapter.mjs';
import { jobUUID } from './worker.mjs';

const head = '1'.repeat(40), base = '2'.repeat(40), merged = '3'.repeat(40);
const id = 'a'.repeat(32), repo = 'fixture/sample', ref = `factory/${jobUUID(id)}`;
const request = {version:1,stage:'inspect', job_id:id, repository:repo, number:12, base:'main', base_sha:base, head_sha:head, required_checks:['ci'], check_apps:{ci:77}};
function fixture() {
  let draft = true, finish = false;
  const writes = [];
  const pull = {node_id:'PR_fixture',number:12, state:'open', mergeable:true, mergeable_state:'clean',
    head:{ref,sha:head,repo:{full_name:repo}},base:{ref:'main',sha:base,repo:{full_name:repo}}};
  const protection = { enforce_admins:{enabled:true}, allow_force_pushes:{enabled:false}, allow_deletions:{enabled:false}, required_status_checks:{strict:true, checks:[{context:'ci',app_id:77}]}, required_pull_request_reviews:{required_approving_review_count:1, bypass_pull_request_allowances:{users:[],teams:[],apps:[]}} };
  const runs = [{name:'ci', head_sha:head, app:{id:77}, status:'completed',conclusion:'success'}];
  const api = async (method,path,body) => {
    if (method !== 'GET') writes.push({method,path,body});
    if (path === '/graphql') { draft = false; return {data:{markPullRequestReadyForReview:{pullRequest:{id:pull.node_id}}}}; }
    if (path.endsWith('/merge')) { finish = true; throw Error('lost reply'); }
    if (path.includes('/check-runs?')) return {total_count:runs.length,check_runs:runs};
    if (path.endsWith('/protection')) return protection;
    if (path.endsWith('/branches/main')) return {protected:true,commit:{sha:base}};
    return {...pull, draft, merged:finish, merge_commit_sha:finish ? merged : null, state:finish ? 'closed' : 'open'};
  };
  return {api,pull,protection,runs,writes};
}

test('draft bridge cannot merge until separate ready write and fresh inspection', async () => {
  const f = fixture();
  assert.equal((await operate(request,f.api)).outcome,'ready_required');
  assert.equal((await operate({...request,stage:'merge'},f.api)).outcome,'blocked');
  assert.equal(f.writes.length,0);
  await operate({...request,stage:'ready'},f.api);
  assert.equal((await operate(request,f.api)).outcome,'eligible');
  assert.equal(f.writes.length,1);
  await assert.rejects(operate({...request,stage:'merge'},f.api));
  assert.deepEqual(f.writes[1].body,{sha:head,merge_method:'squash'});
  assert.deepEqual(await operate({...request,stage:'reconcile'},f.api),{outcome:'merged',merge_sha:merged});
  assert.equal(f.writes.length,2);
});

test('wrong check app, duplicate checks, weak protection, or foreign branch never write', async () => {
  for (const change of [
    f=>{f.runs[0].app.id=88;}, f=>f.runs.push({...f.runs[0]}),
    f=>{f.protection.required_status_checks.strict=false;}, f=>{f.pull.head.ref='unrelated';},
    f=>{f.protection.required_pull_request_reviews.bypass_pull_request_allowances.apps.push({id:99});},
  ]) {
    const f=fixture(); await operate({...request,stage:'ready'},f.api); f.writes.length=0; change(f);
    assert.notEqual((await operate({...request,stage:'merge'},f.api)).outcome,'written');
    assert.deepEqual(f.writes,[]);
  }
});
