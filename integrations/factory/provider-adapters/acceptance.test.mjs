import assert from 'node:assert/strict';
import { execFile, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import fs from 'node:fs';
import { createServer } from 'node:http';
import path from 'node:path';
import { Readable } from 'node:stream';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { listen } from '../responses-broker/broker.mjs';

const model = 'fixture-model';
const self = fileURLToPath(import.meta.url);
const env = { PATH: '/usr/bin:/bin', HOME: '/nonexistent', GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: '/dev/null' };
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
function git(dir, ...args) {
  const { status, stdout, stderr } = spawnSync('/usr/bin/git', ['-C', dir, ...args], { env, encoding: 'utf8', timeout: 5000 });
  assert.equal(status, 0, stderr);
  return stdout.trim();
}

// Child uses actual worker commit/materialize/retry/manifest logic. Only the editor
// and checker launch points are injected. Neither stub is a production fallback.
if (process.argv[2] === '--worker-fixture') {
  const [, , , provider, dir, socket] = process.argv;
  const { Factory } = await import('../worker.mjs');
  const jobs = path.join(dir, 'jobs');
  const seed = path.join(dir, 'seed');
  const mirror = path.join(dir, 'mirror');
  fs.mkdirSync(jobs, { mode: 0o700 });
  git(dir, 'init', '-qb', 'main', seed);
  fs.writeFileSync(path.join(seed, 'message.txt'), 'hello\n');
  fs.writeFileSync(path.join(seed, 'control.txt'), 'unchanged\n');
  git(seed, 'add', 'message.txt', 'control.txt');
  git(seed, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'base');
  const revision = git(seed, 'rev-parse', 'HEAD');
  git(dir, 'init', '--bare', '-q', mirror);
  git(seed, 'push', mirror, 'HEAD:refs/heads/main');
  const p = { revision, mirror, repo: 'example/demo', base: 'main', editable: ['message.txt'],
    editor_image: 'a'.repeat(64), image: 'b'.repeat(64), broker_socket: socket,
    model, checks: ['/usr/local/bin/check-fixture'], edit_seconds: 10, test_seconds: 10,
    max_fixes: 1, retry_codes: [42] };
  const job_id = '11223344556677889900112233445566';
  const factory = new Factory(jobs, { greeting: p }, '/not-installed');
  factory.edit = (root, prompt) => {
    const result = spawnSync(process.execPath, [self, '--editor-fixture', provider, root, socket],
      { env, input: prompt, timeout: 5000 });
    assert.equal(result.status, 0, result.stderr?.toString());
  };
  factory.check = (job, policy) => {
    assert.deepEqual(policy.checks, p.checks);
    return spawnSync(process.execPath, [self, '--check-fixture', path.join(jobs, job, 'tree')], { env, timeout: 5000 });
  };
  const r = { version: 1, job_id, project: 'greeting', revision, task: 'Change only the greeting text.', stage: 'work', attempt: 1 };
  const first = factory.work(r);
  assert.equal(first, 'retryable_test_failure');
  const second = factory.work({ ...r, attempt: 2 });
  assert.equal(second, 'ready');
  const job = path.join(jobs, fs.readdirSync(jobs)[0]);
  const m = JSON.parse(fs.readFileSync(path.join(job, 'manifest.json')));
  const f = JSON.parse(fs.readFileSync(path.join(job, 'attempt-1/failure.json')));
  const objects = path.join(job, 'objects.git');
  assert.equal(git(objects, 'show', `${f.commit}:message.txt`), 'draft greeting');
  assert.equal(git(objects, 'show', `${m.commit}:message.txt`), 'good morning');
  assert.equal(git(objects, 'diff', '--name-only', `${revision}..${m.commit}`), 'message.txt');
  assert.equal(git(objects, 'rev-parse', `${m.commit}^{tree}`), m.tree);
  assert.equal(git(objects, 'rev-parse', 'refs/heads/attempt-2'), m.commit);
  assert.equal(fs.readFileSync(path.join(job, 'attempt-2/test-scratch/message.txt'), 'utf8'), 'tester scratch only\n');
  console.log(JSON.stringify({ first, second, failed: f.commit, ready: m.commit, tree: m.tree }));
} else if (process.argv[2] === '--editor-fixture') {
  const [, , , provider, root, socket] = process.argv;
  const { edit } = await import(`./${provider}.mjs`);
  const { unixTransport } = await import('./unix.mjs');
  const chunks = [];
  for await (const c of process.stdin) chunks.push(c);
  const { task, observation } = JSON.parse(Buffer.concat(chunks).toString().split('\n').at(-1));
  const target = path.join(root, 'message.txt');
  // Fixture for one immutable allowlist, not a replacement for the real pipe handler.
  await edit({ model, task, observation, signal: AbortSignal.timeout(4000), invoke: async (op, args) => {
    if (op === 'list') return { ok: true, result: { paths: ['message.txt'] } };
    if (args.path !== 'message.txt') return { ok: false, error: 'denied' };
    const st = fs.lstatSync(target);
    assert.ok(st.isFile() && st.nlink === 1 && !(st.mode & 0o111));
    const text = fs.readFileSync(target, 'utf8');
    if (op === 'read') return { ok: true, result: { text, sha256: sha(text) } };
    if (sha(text) !== args.expect_sha256) return { ok: false, error: 'stale' };
    const tmp = `${target}.tmp`;
    fs.writeFileSync(tmp, args.text, { flag: 'wx', mode: st.mode & 0o777 });
    fs.renameSync(tmp, target);
    return { ok: true, result: { sha256: sha(args.text) } };
  } }, unixTransport(provider, socket));
} else if (process.argv[2] === '--check-fixture') {
  const root = process.argv[3];
  const file = path.join(root, 'message.txt');
  assert.equal(fs.readFileSync(path.join(root, 'control.txt'), 'utf8'), 'unchanged\n');
  if (fs.readFileSync(file, 'utf8') === 'good morning\n') fs.writeFileSync(file, 'tester scratch only\n');
  else { console.log('expected good morning; saw draft greeting'); process.exitCode = 42; }
} else {
  for (const provider of ['claude', 'codex']) test(`${provider}: Unix tool exchange edits real Git trees, fails fixed check, fixes and attests exact SHA`, { timeout: 20000 }, async t => {
    const dir = fs.mkdtempSync(path.join(fs.realpathSync(process.env.FACTORY_FIXTURE_TMPDIR || '.'), 'p-'));
    t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
    const socket = path.join(dir, 's');
    let requestCount = 0;
    let brokerError;
    function fixture(body) {
      const attempt = Math.floor(requestCount / 4);
      const step = requestCount++ % 4;
      const history = provider === 'codex' ? body.input : body.messages;
      const start = JSON.parse(history[0].content);
      const output = provider === 'codex' ? history.at(-1).output : history.at(-1).content[0]?.content;
      assert.equal(body.model, model);
      if (attempt) assert.match(start.observation, /Fixed checks exited 42.*expected good morning/);
      else assert.equal(start.observation, '');
      let name, args;
      if (step === 0) { name = 'list'; args = {}; }
      if (step === 1) { name = 'read'; args = { path: JSON.parse(output).paths[0] }; }
      if (step === 2) {
        const prior = JSON.parse(output);
        assert.equal(prior.text, attempt ? 'draft greeting\n' : 'hello\n');
        name = 'replace'; args = { path: 'message.txt', expect_sha256: prior.sha256, text: attempt ? 'good morning\n' : 'draft greeting\n' };
      }
      if (step === 3) assert.equal(JSON.parse(output).sha256, sha(attempt ? 'good morning\n' : 'draft greeting\n'));
      if (provider === 'claude') return { model, type: 'message', role: 'assistant', stop_reason: name ? 'tool_use' : 'end_turn',
        content: name ? [{ type: 'tool_use', id: `toolu_${step}`, name, input: args }] : [{ type: 'text', text: 'Done' }] };
      const r = { type: 'response.completed', response: { model, status: 'completed', output: name
        ? [{ type: 'function_call', call_id: `call_${step}`, name, arguments: JSON.stringify(args), status: 'completed' }]
        : [{ type: 'message', role: 'assistant', status: 'completed', content: [{ type: 'output_text', text: 'Done', annotations: [] }] }] } };
      return `event: response.completed\ndata: ${JSON.stringify(r)}\n\n`;
    }
    let server;
    if (provider === 'claude') {
      server = createServer(async (req, res) => {
        try {
          assert.equal(req.method, 'POST'); assert.equal(req.url, '/v1/messages');
          assert.equal(req.headers.authorization, undefined); assert.equal(req.headers['x-api-key'], undefined);
          const data = [];
          for await (const c of req) data.push(c);
          res.setHeader('Content-Type', 'application/json');
          res.end(JSON.stringify(fixture(JSON.parse(Buffer.concat(data)))));
        } catch (e) { brokerError = e; res.writeHead(500).end(); }
      }).listen(socket);
      await once(server, 'listening');
    } else {
      server = await listen(socket, { model, accessToken: () => 'synthetic-only', upstream: async body => {
        try {
          const raw = fixture(JSON.parse(body));
          const stream = Readable.from([Buffer.from(raw.slice(0, 37)), Buffer.from(raw.slice(37))]);
          return Object.assign(stream, { statusCode: 200, headers: { 'content-type': 'text/event-stream' } });
        } catch (e) { brokerError = e; throw e; }
      } });

    }
    t.after(() => { server.closeAllConnections(); server.close(); });
    let out;
    try { out = await promisify(execFile)(process.execPath, [self, '--worker-fixture', provider, dir, socket], { env, timeout: 12000 }); }
    catch (e) { throw brokerError ?? e; }
    const receipt = JSON.parse(out.stdout);
    assert.equal(requestCount, 8);
    assert.notEqual(receipt.failed, receipt.ready);
    t.diagnostic(`${provider} fixture failed=${receipt.failed} ready=${receipt.ready} tree=${receipt.tree}`);
  });
}
