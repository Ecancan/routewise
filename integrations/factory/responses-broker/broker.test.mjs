import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtemp, realpath, rm, stat, writeFile } from 'node:fs/promises';
import { request } from 'node:http';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { once } from 'node:events';
import { createConnection } from 'node:net';
import { PassThrough } from 'node:stream';
import { test } from 'node:test';

const model = 'fixture-model';
const path = '/v1/responses';
const input = { model, input: [{ role: 'user', content: 'synthetic text' }] };
const delta = 'event: response.output_text.delta\ndata: {"type":"response.output_text.delta","delta":"fixture"}\n\n';
const done = 'event: response.completed\ndata: {"type":"response.completed"}\n\n';
const output = (text = delta + done, statusCode = 200, type = 'text/event-stream') => {
  const stream = new PassThrough();
  Object.assign(stream, { statusCode, headers: { 'content-type': type, 'set-cookie': 'not-forwarded' } });
  if (text !== null) stream.end(text);
  return stream;
};
const auth = () => 'fixture-not-a-real-token';
const api = () => import('./broker.mjs');

async function fixture(t, opts = {}) {
  const { listen } = await api();
  const dir = await mkdtemp(join(await realpath(tmpdir()), 'rwb-'));
  const socket = join(dir, 's');
  t.after(() => rm(dir, { recursive: true, force: true }));
  let calls = 0;
  let sent;
  const server = await listen(socket, {
    model, accessToken: auth, ...opts,
    upstream: (...args) => { calls++; sent = args; return (opts.upstream ?? output)(); },
  });
  t.after(async () => {
    await new Promise(resolve => server.close(resolve));
    await rm(dir, { recursive: true, force: true });
  });
  function send({ method = 'POST', url = path, body = input, headers = {}, onData = () => {} } = {}) {
    const wire = typeof body === 'string' ? body : JSON.stringify(body);
    return new Promise((resolve, reject) => {
      const req = request({ socketPath: socket, method, path: url, headers: {
        'content-type': 'application/json', ...(!headers['transfer-encoding'] && { 'content-length': Buffer.byteLength(wire) }), ...headers,
      }}, res => {
        let data = '';
        res.setEncoding('utf8');
        res.on('data', chunk => { data += chunk; onData(data); });
        const finish = partial => resolve({ status: res.statusCode, headers: res.headers, data, partial });
        res.on('end', () => finish(false));
        res.on('aborted', () => finish(true));
        res.on('error', reject);
      });
      req.on('error', reject);
      req.end(wire);
    });
  }
  return { server, socket, send, calls: () => calls, sent: () => sent };
}

test('Unix permissions and streaming before upstream completion; sanitize request and headers', async t => {
  const stream = output(null);
  const f = await fixture(t, { upstream: () => stream });
  assert.equal(f.server.address(), f.socket);
  assert.equal((await stat(f.socket)).mode & 0o777, 0o660);
  const result = f.send({ headers: { authorization: 'client-bearer', 'openai-project': 'no', cookie: 'no' },
    onData(data) { if (data === delta) stream.end(done); } });
  stream.write(delta.slice(0, 17));
  stream.write(delta.slice(17));
  const got = await result;
  assert.equal(got.status, 200);
  assert.equal(got.data, delta + done);
  assert.equal(got.headers['set-cookie'], undefined);
  assert.equal(f.calls(), 1);
  assert.deepEqual(JSON.parse(f.sent()[0]), { ...input, store: false, stream: true });
  assert.equal(f.sent()[1], auth());
});

test('denies wrong route, method, preview fields, models, modalities and hosted tools before upstream', async t => {
  const f = await fixture(t);
  const inputs = [
    [{ url: '/v1/responses?x=1' }, 404], [{ url: 'http://example.org/v1/responses' }, 404],
    [{ url: '/v1/models' }, 404], [{ method: 'GET' }, 405],
    [{ body: { ...input, model: 'auto' } }, 400], [{ body: { ...input, store: true } }, 400],
    [{ body: { ...input, stream: false } }, 400], [{ body: { ...input, max_output_tokens: 5 } }, 400],
    [{ body: { ...input, previous_response_id: 'x' } }, 400], [{ body: { ...input, service_tier: 'priority' } }, 400],
    [{ body: { ...input, input: [{ role: 'system', content: 'x' }] } }, 400],
    [{ body: { ...input, input: [{ role: 'user', content: [{ type: 'input_image', image_url: 'https://x' }] }] } }, 400],
    [{ body: { ...input, tools: [{ type: 'namespace', name: 'safe', tools: [{ type: 'mcp' }] }] } }, 400],
    [{ body: { ...input, tools: [{ type: 'web_search' }] } }, 400],
    [{ body: '{' }, 400], [{ headers: { 'content-type': 'text/plain' } }, 415],
    [{ headers: { 'content-encoding': 'gzip' } }, 415],
  ];
  for (const [opts, status] of inputs) assert.equal((await f.send(opts)).status, status);
  assert.equal(f.calls(), 0);
});

test('accepts text-only local tool handshake and denies hidden tool options', async t => {
  const f = await fixture(t);
  const tool = { type: 'namespace', name: 'factory', description: 'fixture', tools: [
    { type: 'function', name: 'local', parameters: { type: 'object', properties: { cmd: { type: 'string' } } } },
  ] };
  const body = { ...input, tools: [tool], tool_choice: 'auto', include: ['reasoning.encrypted_content'],
    input: [...input.input, { type: 'function_call_output', call_id: 'call_1', output: 'fixture result' }] };
  assert.equal((await f.send({ body })).status, 200);
  assert.deepEqual(JSON.parse(f.sent()[0]).tools, [tool]);
  tool.tools[0].defer_loading = true;
  assert.equal((await f.send({ body })).status, 400);
  assert.equal(f.calls(), 1);
});

test('enforces ingress, admission and egress budgets; failures do not retry', async t => {
  let phase = 0;
  const f = await fixture(t, { limits: { inputBytes: 140, outputBytes: 180, requests: 2 },
    upstream: () => ++phase === 1 ? output('x'.repeat(181)) : output(done) });
  assert.equal((await f.send({ body: { ...input, instructions: 'x'.repeat(200) } })).status, 413);
  const capped = await f.send();
  assert.doesNotMatch(capped.data, /response\.completed|x{10}/);
  assert.equal((await f.send()).data, done);
  assert.equal((await f.send()).status, 429);
  assert.equal(f.calls(), 2);
});

test('expires in flight, denies overlapping calls and cancels upstream', async t => {
  const stream = output(null);
  const f = await fixture(t, { limits: { deadlineMs: 300 }, upstream: () => stream });
  let release;
  const seen = new Promise(resolve => { release = resolve; });
  const first = f.send({ onData: release });
  stream.write(delta);
  await seen;
  assert.equal((await f.send()).status, 429);
  const result = await first;
  assert.doesNotMatch(result.data, /response\.completed/);
  assert.match(result.data, /broker_timeout/);
  assert.ok(f.sent()[2].aborted);
  assert.equal(f.calls(), 1);
});

test('chunked ingress is capped and an unfinished body releases the slot', async t => {
  const f = await fixture(t, { limits: { ingressMs: 150, inputBytes: 140 } });
  const socket = createConnection(f.socket);
  await once(socket, 'connect');
  const close = once(socket, 'close');
  socket.resume();
  socket.write('POST /v1/responses HTTP/1.1\r\nHost: local\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{');
  await close;
  const over = await f.send({ body: 'x'.repeat(141), headers: { 'transfer-encoding': 'chunked' } });
  assert.equal(over.status, 413);
  assert.equal((await f.send()).status, 200);
  assert.equal(f.calls(), 1);
});

test('redacts upstream failures, refuses redirects and treats incomplete SSE as failure', async t => {
  const responses = [output('private fixture', 302), output('private fixture', 200, 'text/html'),
    output(delta), output(delta + 'data: {"type":"response.failed","response":{"error":{"message":"private fixture","code":"subscription_sharing_usage_limit_exceeded"}}}\n\n')];
  const f = await fixture(t, { upstream: () => responses.shift() });
  assert.equal((await f.send()).status, 502);
  assert.equal((await f.send()).status, 502);
  assert.match((await f.send()).data, /broker_incomplete/);
  const failure = await f.send();
  assert.match(failure.data, /subscription_sharing_usage_limit_exceeded/);
  assert.doesNotMatch(failure.data, /private fixture/);
  assert.equal((await f.send()).status, 429);
  assert.equal(f.calls(), 4);
});

test('missing authorization fails locally, with no transport call', async t => {
  const f = await fixture(t, { accessToken: () => { throw new Error('secret detail'); } });
  const reply = await f.send();
  assert.equal(reply.status, 503);
  assert.doesNotMatch(reply.data, /secret detail/);
  assert.equal(f.calls(), 0);
});

test('TLS transport fixes host/method/path/auth and disables connection reuse', async () => {
  const { openAIResponse } = await api();
  let observed;
  const response = output();
  const signal = new AbortController().signal;
  const got = await openAIResponse('{}', auth(), signal, (url, options, receive) => {
    const req = new PassThrough();
    observed = { url: String(url), options, req };
    req.once('finish', () => receive(response));
    return req;
  });
  assert.equal(got, response);
  assert.equal(observed.url, 'https://api.openai.com/v1/responses');
  assert.equal(observed.options.method, 'POST');
  assert.equal(observed.options.agent, false);
  assert.equal(observed.options.rejectUnauthorized, true);
  assert.deepEqual(observed.options.headers, {
    Authorization: `Bearer ${auth()}`, 'Content-Type': 'application/json', Accept: 'text/event-stream', 'Content-Length': 2,
  });
});

test('startup refuses missing enrollment and does not create socket or produce secret logs', async t => {
  const dir = await mkdtemp(join(tmpdir(), 'rwb-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const socket = join(dir, 's');
  const config = join(dir, 'policy');
  await writeFile(config, JSON.stringify({ staging: true, model, socket, secret: 'do-not-log' }), { mode: 0o600 });
  const proc = spawnSync(process.execPath, [new URL('./broker.mjs', import.meta.url).pathname, config], { encoding: 'utf8', timeout: 2000 });
  assert.equal(proc.status, 1);
  assert.equal(proc.stdout, '');
  assert.equal(proc.stderr, 'Factory Responses broker refused startup.\n');
  await assert.rejects(stat(socket), { code: 'ENOENT' });
});
