// Trusted controller adapter. The worker never executes this module or receives its keys.
import { open } from 'node:fs/promises';
import { constants as fsFlags } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { mergeDecision } from './merge-policy.mjs';

const sha = s => typeof s === 'string' && /^[0-9a-f]{40}$/.test(s) && !/^0+$/.test(s);
const repoPattern = /^[a-zA-Z0-9][a-zA-Z0-9-]*\/[a-zA-Z0-9_][a-zA-Z0-9_.-]*$/;
const block = reason => ({outcome:'blocked',reason});
const wait = reason => ({outcome:'pending',reason});

export async function operate(r, api) {
  if (r.version !== 1 || !['inspect','ready','merge','reconcile'].includes(r.stage) || !repoPattern.test(r.repository) ||
      !/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,79}$/.test(r.base) || !/^[a-f0-9]{32}$/.test(r.job_id) ||
      !Number.isSafeInteger(r.number) || r.number < 1 || !sha(r.base_sha) || !sha(r.head_sha)) return block('invalid_target');
  const root = `/repos/${r.repository}`;
  const pullPath = `${root}/pulls/${r.number}`;
  const headRef = `factory/${r.job_id.replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, '$1-$2-$3-$4-$5')}`;
  const target = p => p?.number === r.number && p.base?.ref === r.base &&
    p.base.repo?.full_name === r.repository && p.head?.repo?.full_name === r.repository &&
    p.head.ref === headRef && p.head.sha === r.head_sha;
  const p = await api('GET',pullPath);
  if (!target(p)) return block('target_mismatch');
  if (r.stage === 'reconcile') {
    return p.merged === true && p.state === 'closed' && sha(p.merge_commit_sha)
      ? {outcome:'merged', merge_sha:p.merge_commit_sha} : wait('merge_not_confirmed');
  }
  if (p.state !== 'open' || p.merged !== false || typeof p.draft !== 'boolean') return block('pull_not_open');
  const branch = `${root}/branches/${encodeURIComponent(r.base)}`;
  const b = await api('GET',branch);
  if (p.base.sha !== r.base_sha || b?.commit?.sha !== r.base_sha) return block('base_changed');
  if (b.protected !== true) return block('unprotected_base');
  const protection = await api('GET',`${branch}/protection`);
  const checks = protection?.required_status_checks;
  const reviews = protection?.required_pull_request_reviews;
  const bypass = reviews?.bypass_pull_request_allowances;
  if (protection?.enforce_admins?.enabled !== true || protection.allow_force_pushes?.enabled !== false ||
      protection.allow_deletions?.enabled !== false || checks?.strict !== true ||
      !Array.isArray(checks?.checks) || checks.checks.length === 0 ||
      !Number.isSafeInteger(reviews?.required_approving_review_count) || reviews.required_approving_review_count < 1 ||
      (bypass != null && !['users','teams','apps'].every(k=>Array.isArray(bypass[k]) && bypass[k].length === 0))) return block('weak_base_protection');
  const names = r.required_checks;
  if (!Array.isArray(names) || !names.length || new Set(names).size !== names.length ||
      !names.every(name => typeof name === 'string' && name.trim() === name && name.length &&
        Object.hasOwn(r.check_apps ?? {},name) && Number.isSafeInteger(r.check_apps[name]) && r.check_apps[name] > 0 &&
        checks.checks.filter(c=>c.context === name).length === 1 &&
        checks.checks.some(c=>c.context === name && c.app_id === r.check_apps[name]))) return block('untrusted_check_policy');

  // Drafts deliberately cannot reach mergeDecision's merge branch. Ready is
  // a separately claimed mutation; it may trigger the required CI workflow.
  if (p.draft) {
    if (r.stage === 'inspect') return {outcome:'ready_required'};
    if (r.stage !== 'ready' || typeof p.node_id !== 'string' || !p.node_id) return block('draft');
    const ack = await api('POST','/graphql',{
      query:'mutation($id: ID!) { markPullRequestReadyForReview(input: {pullRequestId: $id}) { pullRequest { id } } }',
      variables:{id:p.node_id},
    });
    return ack?.data?.markPullRequestReadyForReview?.pullRequest?.id === p.node_id
      ? {outcome:'written'} : {outcome:'unknown'};
  }
  if (r.stage === 'ready') return {outcome:'written'}; // already ready; no write
  if (p.mergeable === null || p.mergeable_state === 'unknown') return wait('mergeability_pending');
  if (p.mergeable !== true) return block('not_mergeable');
  const observed = await api('GET',`${root}/commits/${r.head_sha}/check-runs?filter=all&per_page=100`);
  const runs = observed?.check_runs;
  if (!Array.isArray(runs) || runs.length > 100 || observed.total_count !== runs.length) return block('check_inventory_incomplete');
  for (const name of names) {
    const matches = runs.filter(x=>x.name === name);
    if (matches.length > 1 || matches.some(x=>x.head_sha !== r.head_sha || x.app?.id !== r.check_apps[name])) return block('untrusted_check_run');
    if (!matches.length || matches[0].status !== 'completed') return wait('checks_pending');
    if (matches[0].conclusion !== 'success') return block('check_failed');
  }
  const tested = {passed:true,number:r.number,repository:r.repository,base:r.base,head:headRef,headSha:r.head_sha,baseSha:r.base_sha};
  const decision = mergeDecision({policy:{admitted:'after_tests',current:'after_tests',requiredChecks:names}, tested,
    pull:{number:p.number,repository:p.base.repo.full_name,base:p.base.ref,head:p.head.ref,headSha:p.head.sha,baseSha:p.base.sha,state:p.state,draft:p.draft,mergeable:p.mergeable},
    checks:runs.map(c=>({name:c.name,sha:c.head_sha,state:c.status === 'completed' ? c.conclusion : 'pending'}))});
  if (decision.action !== 'merge') return block(decision.reason);
  // `clean` is an additional conservative signal. GitHub itself enforces
  // current reviews, strict required checks and its protected base at write.
  if (p.mergeable_state !== 'clean') return wait('provider_gate_pending');
  if (r.stage === 'inspect') return {outcome:'eligible'};
  const reply = await api('PUT',`${pullPath}/merge`,{sha:decision.sha,merge_method:'squash'});
  if (reply?.merged === false) return block('merge_rejected');
  return reply?.merged === true && sha(reply.sha) ? {outcome:'written',merge_sha:reply.sha} : {outcome:'unknown'};
}

async function credentials(path) {
  if (typeof path !== 'string' || !path.startsWith('/')) throw Error();
  const file = await open(path,fsFlags.O_RDONLY | fsFlags.O_NOFOLLOW | fsFlags.O_NONBLOCK);
  try {
    const s = await file.stat();
    if (!s.isFile() || (s.uid !== 0 && s.uid !== process.getuid()) || (s.mode & 0o077) || s.size > 4096) throw Error();
    const bytes = Buffer.alloc(4097);
    let n = 0;
    while (n < bytes.length) {
      const {bytesRead} = await file.read(bytes,n,bytes.length-n,null);
      if (!bytesRead) break;
      n += bytesRead;
    }
    if (n === bytes.length) throw Error();
    return JSON.parse(bytes.subarray(0,n));
  } finally { await file.close(); }
}

// Real transport never accepts a caller-selected origin, redirect, proxy flag,
// credential, GitHub command, method override, or retry. Split read and write.
async function github(method,path,body,keys) {
  const token = method === 'GET' ? keys.read_token : keys.write_token;
  const reply = await fetch(`https://api.github.com${path}`,{
    method, redirect:'error', signal:AbortSignal.timeout(3500),
    headers:{authorization:`Bearer ${token}`,accept:'application/vnd.github+json',
      'content-type':'application/json','x-github-api-version':'2022-11-28','user-agent':'routewise-factory'},
    body:body === undefined ? undefined : JSON.stringify(body),
  });
  if (!reply.ok) {
    await reply.body?.cancel();
    if ([401,403].includes(reply.status)) throw Error('provider_access_denied');
    if (method === 'PUT' && [404,405,409,422].includes(reply.status)) return {merged:false};
    if (reply.status === 404) throw Error('provider_target_unavailable');
    throw Error('provider_unavailable');
  }
  const chunks = []; let size = 0;
  for await (const chunk of reply.body) {
    size += chunk.length;
    if (size > 1024 * 1024) throw Error('provider_unavailable');
    chunks.push(chunk);
  }
  return JSON.parse(Buffer.concat(chunks));
}

async function main() {
  let raw = '';
  for await (const chunk of process.stdin) {
    raw += chunk;
    if (raw.length > 32768) throw Error();
  }
  const r = JSON.parse(raw);
  let keys;
  try { keys = await credentials(r.credential_file); } catch { return block('merge_credentials_missing'); }
  const isToken = v => typeof v === 'string' && /^[a-zA-Z0-9_]{20,1024}$/.test(v);
  if (!isToken(keys?.read_token) || (r.stage !== 'reconcile' && (!isToken(keys?.write_token) ||
      !keys.write_token.startsWith('ghs_') || keys.read_token === keys.write_token))) return block('merge_credentials_missing');
  try { return await operate(r,(m,p,b)=>github(m,p,b,keys)); }
  catch (e) {
    if (['provider_access_denied','provider_target_unavailable'].includes(e.message)) return block(e.message);
    if (r.stage === 'inspect' || r.stage === 'reconcile') return wait('provider_unavailable');
    return {outcome:'unknown'};
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { console.log(JSON.stringify(await main())); } catch { process.exitCode = 1; }
}
