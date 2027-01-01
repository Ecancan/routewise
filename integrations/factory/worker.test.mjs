import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import { Factory, request } from './worker.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));
function git(repo, ...args) {
  const r = spawnSync('/usr/bin/git', ['-C', repo, ...args], { encoding: 'utf8',
    env: { PATH: '/usr/bin:/bin', HOME: '/nonexistent', GIT_CONFIG_NOSYSTEM: '1' } });
  assert.equal(r.status, 0, r.stderr);
  return r.stdout.trim();
}

function fixture(t) {
  const tmp = fs.mkdtempSync(path.join(root, '.factory-fixture-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const origin = path.join(tmp, 'remote.git');
  const seed = path.join(tmp, 'seed');
  const jobs = path.join(tmp, 'jobs');
  fs.mkdirSync(jobs, { mode: 0o700 });
  git(tmp, 'init', '-qb', 'main', seed);
  fs.writeFileSync(path.join(seed, 'message.txt'), 'base\n');
  fs.writeFileSync(path.join(seed, 'test-plan.txt'), 'trusted fixture\n');
  git(seed, 'add', '.');
  git(seed, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'base');
  const revision = git(seed, 'rev-parse', 'HEAD');
  git(tmp, 'init', '--bare', '-q', origin);
  git(seed, 'push', origin, 'HEAD:refs/heads/main');
  const req = { version: 1, project: 'demo', revision, job_id: 'e25c8c44a50f4d4391da838530593508',
    task: 'Edit the benign fixture.', stage: 'work', attempt: 1 };
  const uuid = 'e25c8c44-a50f-4d43-91da-838530593508';
  const dir = path.join(jobs, uuid);
  const policy = { repo: 'example/demo', base: 'main', revision, mirror: origin, editable: ['message.txt'],
    editor_image: 'a'.repeat(64), image: 'b'.repeat(64), model: 'fixture-model',
    broker_socket: `${tmp}/broker.sock`, checks: ['/usr/local/bin/check', '--fixture'],
    edit_seconds: 20, test_seconds: 10, retry_codes: [42], max_fixes: 1 };
  const f = { dir, origin, req, policy, text: 'red\n', prompts: [], extra: false, checks: 0,
    creates: 0, pushes: 0, remoteCommit: null, pr: null, loseResponse: false };
  const factory = new Factory(jobs, { demo: policy }, '/not-a-real-runner');
  factory.edit = (edit, prompt) => {
    f.prompts.push(prompt);
    fs.writeFileSync(path.join(edit, 'message.txt'), f.text);
    if (f.extra) fs.symlinkSync('/etc/passwd', path.join(edit, 'unexpected'));
  };
  factory.check = (job, cfg) => {
    assert.equal(job, uuid);
    assert.deepEqual(cfg.checks, ['/usr/local/bin/check', '--fixture']);
    const tree = path.join(jobs, job, 'tree');
    assert.deepEqual(fs.readdirSync(tree).sort(), ['message.txt', 'test-plan.txt']);
    f.checks++;
    const input = path.join(tree, 'message.txt');
    const ok = fs.readFileSync(input, 'utf8') === 'green\n';
    fs.writeFileSync(input, 'not the committed bytes\n');
    return { status: ok ? 0 : 42, stdout: Buffer.from(ok ? '' : 'expected green; saw red'), stderr: Buffer.alloc(0) };
  };
  factory.channel = () => ({
    base: () => git(origin, 'rev-parse', 'refs/heads/main'),
    head: () => f.remoteCommit,
    lookup: () => f.pr,
    push: (repo, m) => { f.pushes++; repo.push(origin, m); f.remoteCommit = git(origin, 'rev-parse', m.ref); },
    create: m => { f.creates++; f.pr = { commit: m.commit, pr_url: 'https://github.com/example/demo/pull/1' };
      if (f.loseResponse) throw Error('lost response'); },
  });
  return Object.assign(f, { factory, manifest: () => JSON.parse(fs.readFileSync(path.join(dir, 'manifest.json'))) });
}

test('failed committed tree, observed bounded fix, exact push and ambiguous PR readback', t => {
  const f = fixture(t);
  const call = (stage, attempt) => ({ ...f.req, stage, attempt });
  assert.equal(f.factory.work(f.req), 'retryable_test_failure');
  assert.equal(f.factory.publish(call('publish', 1)), 'not_published');
  assert.throws(() => f.factory.work(f.req));
  f.text = 'green\n';
  assert.equal(f.factory.work(call('work', 2)), 'ready');
  assert.match(f.prompts[1], /expected green; saw red/);
  assert.equal(f.factory.publish(call('publish', 1)), 'not_published');
  f.loseResponse = true;
  const receipt = { outcome: 'published', commit_sha: f.manifest().commit, pr_url: 'https://github.com/example/demo/pull/1' };
  assert.deepEqual(f.factory.publish(call('publish', 2)), receipt);
  assert.deepEqual(f.factory.publish(call('publish', 2)), receipt);
  assert.equal(f.pushes, 1);
  assert.equal(f.creates, 1);
  const m = f.manifest();
  assert.equal(git(f.origin, 'rev-parse', m.ref), m.commit);
  assert.equal(git(f.origin, 'rev-parse', `${m.commit}^{tree}`), m.tree);
  assert.equal(git(f.origin, 'show', `${m.commit}:message.txt`), 'green');
  assert.equal(git(f.origin, 'rev-parse', 'refs/heads/main'), f.req.revision);
});

test('rejects overrides, unknown project, out-of-order attempt and nonregular editor output', t => {
  const f = fixture(t);
  for (const changes of [{ checks: ['/bin/false'] }, { job_id: '../remote' }, { attempt: 0 }]) {
    assert.throws(() => request(Buffer.from(JSON.stringify({ ...f.req, ...changes }))));
  }
  assert.throws(() => f.factory.work({ ...f.req, project: 'other' }));
  assert.throws(() => f.factory.work({ ...f.req, attempt: 2 }));
  f.extra = true;
  assert.throws(() => f.factory.work(f.req));
  assert.equal(f.checks, 0);
});

test('publisher rejects mismatched manifest and conflicting remote branch', t => {
  const f = fixture(t);
  f.text = 'green\n';
  assert.equal(f.factory.work(f.req), 'ready');
  const m = f.manifest();
  const p = path.join(f.dir, 'manifest.json');
  const r = { ...f.req, stage: 'publish' };
  fs.writeFileSync(p, JSON.stringify({ ...m, repo: 'other/remote' }));
  assert.equal(f.factory.publish(r), 'not_published');
  fs.writeFileSync(p, JSON.stringify(m));
  f.remoteCommit = f.req.revision;
  assert.equal(f.factory.publish(r), 'publication_unknown');
  assert.equal(f.pushes, 0);
  assert.equal(f.creates, 0);
});

test('pre-push refuses fast-forward if another writer creates the job branch between reads', t => {
  const f = fixture(t);
  f.text = 'green\n';
  assert.equal(f.factory.work(f.req), 'ready');
  const m = f.manifest();
  const channel = f.factory.channel();
  f.factory.channel = () => ({ ...channel, push(repo, manifest) {
    git(f.origin, 'update-ref', m.ref, f.req.revision);
    f.remoteCommit = f.req.revision;
    channel.push(repo, manifest);
  } });
  assert.equal(f.factory.publish({ ...f.req, stage: 'publish' }), 'publication_unknown');
  assert.equal(git(f.origin, 'rev-parse', m.ref), f.req.revision);
  assert.equal(f.creates, 0);
});

test('unknown creation never submits another PR; matching readback can reconcile it', t => {
  const f = fixture(t);
  f.text = 'green\n';
  assert.equal(f.factory.work(f.req), 'ready');
  const channel = f.factory.channel();
  f.factory.channel = () => ({ ...channel, create() { f.creates++; throw Error('unconfirmed'); } });
  const publish = { ...f.req, stage: 'publish' };
  assert.equal(f.factory.publish(publish), 'publication_unknown');
  assert.equal(f.factory.publish(publish), 'publication_unknown');
  assert.equal(f.creates, 1);
  assert.equal(f.pushes, 1);
  f.pr = { commit: f.manifest().commit, pr_url: 'https://github.com/example/demo/pull/9' };
  assert.deepEqual(f.factory.publish(publish), { outcome: 'published', commit_sha: f.pr.commit, pr_url: f.pr.pr_url });
});

test('missing publisher auth cannot record a publication intent', t => {
  const f = fixture(t);
  f.text = 'green\n';
  assert.equal(f.factory.work(f.req), 'ready');
  f.factory.channel = () => { throw Error('credential unavailable'); };
  assert.equal(f.factory.publish({ ...f.req, stage: 'publish' }), 'not_published');
  assert.equal(fs.existsSync(path.join(f.dir, 'publish-intent.json')), false);
});
