// Run the real binary against isolated mock APIs or a fake CLI, without Hermes.
// Run: `cargo build --release && node --test tests/standalone_smoke.mjs`
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { mkdtempSync, mkdirSync, readdirSync, readFileSync, writeFileSync, rmSync, statSync } from 'node:fs'
import { createInterface } from 'node:readline'
import { Readable } from 'node:stream'
import http from 'node:http'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { dashboardEnv, dashboardSession } from './dashboard_fixture.mjs'

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const BIN = process.env.ROUTEWISE_BIN || join(ROOT, 'target/release/routewise')
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

function startMock({ failModel } = {}) {
  const seen = []
  const server = http.createServer((req, res) => {
    let raw = ''
    req.on('data', (c) => (raw += c))
    req.on('end', () => {
      const body = raw ? JSON.parse(raw) : null
      seen.push({ method: req.method, url: req.url, headers: req.headers, body })
      res.setHeader('content-type', 'application/json')
      if (failModel && body?.model === failModel) {
        res.statusCode = 429
        res.end(JSON.stringify({ error: { message: 'test quota exceeded' } }))
        return
      }
      if (req.url === '/v1/chat/completions') {
        const marker = body.tools?.find(t => t.function.name === 'mcp__client__marker')
        const choice = marker ? { index: 0, finish_reason: 'tool_calls', message: {
          role: 'assistant', content: null, tool_calls: [{ id: 'marker-1', type: 'function', function: { name: marker.function.name, arguments: '{}' } }],
        } } : { index: 0, message: { role: 'assistant', content: 'openai-mock-ok' }, finish_reason: 'stop' }
        res.end(JSON.stringify({
          id: 'chatcmpl-mock', object: 'chat.completion', created: 1, model: body.model,
          choices: [choice],
          usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 },
        }))
      } else if (req.url === '/v1/messages') {
        const wantsTool = Array.isArray(body.tools) && body.tools.length > 0
        res.end(JSON.stringify({
          id: 'msg_mock', type: 'message', role: 'assistant', model: body.model,
          stop_reason: wantsTool ? 'tool_use' : 'end_turn',
          content: wantsTool
            ? [{ type: 'tool_use', id: 'toolu_1', name: body.tools[0].name, input: { city: 'Rome' } }]
            : [{ type: 'text', text: 'anthropic-mock-ok' }],
          usage: { input_tokens: 7, output_tokens: 4 },
        }))
      } else {
        res.statusCode = 404
        res.end('{}')
      }
    })
  })
  return new Promise((ok) => server.listen(0, '127.0.0.1', () => ok({ server, seen, port: server.address().port })))
}

async function boot({ route, env, pool = false, worker = false }) {
  const dir = mkdtempSync(join(tmpdir(), 'rw-standalone-'))
  const home = join(dir, 'home')
  const xdg = join(dir, 'xdg')
  const vars = join(dir, 'var')
  for (const d of [home, xdg, vars]) mkdirSync(d, { recursive: true })
  const cfg = JSON.parse(readFileSync(join(ROOT, 'data/routes.example.json'), 'utf8'))
  cfg.routing_mode = pool ? 'subscription_pool' : 'legacy'
  const seats = worker && route.provider !== 'anthropic' ? [{ provider: 'anthropic', model: 'claude-test' }, route] : [route]
  cfg.routes.subscription = seats
  cfg.claude_worker = { ...cfg.claude_worker, enabled: false }
  const runs = join(dir, 'worker-runs')
  if (worker) {
    const binary = join(dir, 'fake-worker')
    writeFileSync(binary, `#!/bin/sh
printf 'run\\n' >> "$HOME/../worker-runs"
/bin/cat >/dev/null
printf '%s\\n' '{"type":"result","is_error":false,"result":"vm-report","session_id":"test"}'
`, { mode: 0o700 })
    cfg.claude_worker = { enabled: true, binary, workdir: join(dir, 'vm'), workloads: ['general', 'coding', 'agentic'], min_difficulty: 'simple', pool_with_tools: true }
    cfg.decision_backends = [cfg.decision_backends[0]]
    writeFileSync(runs, '')
  }
  if (pool) {
    cfg.pool = { ...cfg.pool, subscriptions: seats.map(({ provider }) => ({ provider, credential: provider })),
      target_share: Object.fromEntries(seats.map(({ provider }) => [provider, 1 / seats.length])) }
    writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: seats.map(seat => ({
      ...seat, quality: { general: seat.provider === 'anthropic' ? 1 : 0.9 }, quota_cost: 0.5,
    })) }))
  }
  writeFileSync(join(vars, 'routes.json'), JSON.stringify(cfg))
  // An empty PATH: no codex, no claude, no opencode, no hermes.
  const base = { HOME: home, XDG_CONFIG_HOME: xdg, ROUTEWISE_VAR_DIR: vars, ROUTEWISE_ROOT: ROOT, PATH: join(dir, 'empty-bin') }
  const full = { ...base, ...dashboardEnv, ...env }
  const tok = spawnSync(BIN, ['setup-token'], { env: full })
  assert.equal(tok.status, 0, String(tok.stderr))
  const token = readFileSync(join(xdg, 'routewise', 'routewise-token'), 'utf8').trim()
  const port = 20000 + Math.floor(Math.random() * 20000)
  const child = spawn(BIN, ['serve', '--port', String(port)], { env: full, stdio: 'ignore' })
  for (let i = 0; i < 100; i++) {
    try { await fetch(`http://127.0.0.1:${port}/api/stats`); break } catch { await sleep(100) }
  }
  const ask = (extra = {}, session = `s-${Math.random()}`) => fetch(`http://127.0.0.1:${port}/v1/chat/completions`, {
    method: 'POST',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json', 'x-routewise-session': session },
    body: JSON.stringify({ model: 'auto', messages: [{ role: 'user', content: 'Say hi' }], ...extra }),
  })
  const stop = () => { child.kill(); rmSync(dir, { recursive: true, force: true }) }
  let session
  const activity = async () => {
    const origin = `http://127.0.0.1:${port}`
    session ??= dashboardSession(origin)
    const response = await fetch(origin + '/api/activity', { headers: await session })
    assert.equal(response.status, 200)
    return response.json()
  }
  return { ask, stop, env: full, activity, workerRuns: () => readFileSync(runs, 'utf8') }
}

test('worker-only seat refuses client capabilities before execution, even for SSE', async () => {
  const rw = await boot({ route: { provider: 'anthropic', model: 'claude-test' }, worker: true })
  try {
    const name = 'mcp__client__marker'
    const tools = [{ type: 'function', function: { name, parameters: { type: 'object' } } }]
    for (const request of [
      { tools, tool_choice: { type: 'function', function: { name } } },
      { stream: true, messages: [{ role: 'user', content: 'Read /Users/example/private-marker' }] },
      { tools, tool_choice: 'required' },
      { tools, tool_choice: 'auto' },
      { tools, tool_choice: 'none' },
      { messages: [{ role: 'tool', tool_call_id: 'only', content: 'already read' }] },
      { tool_choice: 'required' },
      { tools, tool_choice: { type: 'function', function: { name: 'missing' } } },
    ]) {
      const res = await rw.ask(request)
      const text = await res.text()
      assert.equal(res.status, 400, text)
      assert.match(JSON.parse(text).error.message, /client tool/i)
      assert.doesNotMatch(text, /private-marker|mcp__client__marker/)
      assert.equal(rw.workerRuns(), '')
    }
    assert.equal((await rw.activity()).events.filter(e => e.kind === 'inference').length, 0)
    const control = await rw.ask()
    assert.equal((await control.json()).choices[0].message.content, 'vm-report')
    assert.equal(rw.workerRuns(), 'run\n')
  } finally { rw.stop() }
})

for (const pool of [false, true]) {
  test(`client-only tool reads a read-only marker once despite prior VM affinity (pool=${pool})`, async () => {
    const mock = await startMock()
    const rw = await boot({
      pool, worker: true, route: { provider: 'openai-codex', model: 'gpt-test' },
      env: { ROUTEWISE_OPENAI_API_KEY: 'test-client-key', ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${mock.port}/v1` },
    })
    try {
      const marker = join(rw.env.HOME, 'client-marker')
      writeFileSync(marker, 'client-ok', { mode: 0o444 })
      assert.equal(statSync(marker).mode & 0o222, 0)
      const session = 'same-text'
      const messages = [{ role: 'user', content: 'Read the marker' }]
      const control = await rw.ask({ messages }, session)
      assert.equal((await control.json()).choices[0].message.content, 'vm-report')
      assert.equal(rw.workerRuns(), 'run\n')
      const name = 'mcp__client__marker'
      const tools = [{ type: 'function', function: { name, parameters: { type: 'object' } } }]
      const tool_choice = { type: 'function', function: { name } }
      const missing = await rw.ask({ messages, tool_choice, stream: true }, session)
      assert.equal(missing.status, 400)
      assert.match((await missing.json()).error.message, /client tool/i)
      assert.equal(mock.seen.length, 0)
      const res = await rw.ask({ messages, tools, tool_choice }, session)
      assert.equal(res.status, 200, await res.clone().text())
      const answer = (await res.json()).choices[0]
      assert.equal(answer.finish_reason, 'tool_calls')
      assert.equal(answer.message.tool_calls.length, 1)
      const [call] = answer.message.tool_calls
      assert.equal(call.function.name, name)
      const client = { [name]: () => readFileSync(marker, 'utf8') }
      const content = client[call.function.name]()
      assert.equal(content, 'client-ok')
      messages.push(answer.message, { role: 'tool', tool_call_id: call.id, content })
      const final = await rw.ask({ messages }, session)
      assert.equal((await final.json()).choices[0].finish_reason, 'stop')
      const requests = mock.seen.filter(r => r.body?.model === 'gpt-test')
      assert.equal(requests.length, 2)
      assert.deepEqual(requests[0].body.tool_choice, tool_choice)
      assert.equal(requests[1].body.messages.at(-1).content, 'client-ok')
      assert.equal(rw.workerRuns(), 'run\n', 'no worker run beyond the control')
    } finally { rw.stop(); mock.server.close() }
  })
}

test('tool-free Codex streams only a fixed status before a single final answer', { timeout: 15000 }, async (t) => {
  const bin = mkdtempSync(join(tmpdir(), 'rw-codex-'))
  t.after(() => rmSync(bin, { recursive: true, force: true }))
  const release = join(bin, 'release')
  writeFileSync(join(bin, 'codex'), `#!${process.execPath}
    if (process.argv[2] === 'login') { console.log('Logged in'); process.exit(0) }
    const send = event => console.log(JSON.stringify(event))
    require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
      const { id, method } = JSON.parse(line)
      if (!id) return
      const results = {
        'account/read': { account: { type: 'chatgpt' } },
        'thread/start': { thread: { id: 'thread' }, model: 'gpt-test' },
        'turn/start': { turn: { id: 'turn' } },
      }
      send({ id, result: results[method] || {} })
      if (method !== 'turn/start') return
      const note = { type: 'agentMessage', phase: 'commentary', text: 'PRIVATE-NOTE' }
      send({ method: 'turn/started', params: { turn: { id: 'turn' } } })
      send({ method: 'item/reasoning/textDelta', params: { delta: 'PRIVATE-THOUGHT' } })
      send({ method: 'item/agentMessage/delta', params: { delta: 'PRIVATE-DRAFT' } })
      send({ method: 'item/completed', params: { item: note } })
      // Never finish until the client has actually received progress.
      const timer = setInterval(() => {
        if (!require('node:fs').existsSync(process.env.RELEASE)) return
        clearInterval(timer)
        const answer = { type: 'agentMessage', phase: 'final_answer', text: 'FINAL-OK' }
        send({ method: 'item/completed', params: { item: answer } })
        send({ method: 'turn/completed', params: { turn: { id: 'turn', status: 'completed', items: [note, answer] } } })
      }, 20)
      setTimeout(() => process.exit(1), 6000).unref()
    })
  `, { mode: 0o700 })
  const rw = await boot({ route: { provider: 'openai-codex', model: 'gpt-test' }, env: { PATH: bin, RELEASE: release } })
  t.after(rw.stop)
  const res = await rw.ask({ stream: true })
  assert.equal(res.status, 200)
  const visible = []
  for await (const line of createInterface({ input: Readable.fromWeb(res.body) })) {
    assert.doesNotMatch(line, /PRIVATE-/)
    if (!line.startsWith('data: ')) continue
    if (line === 'data: [DONE]') { visible.push('done'); continue }
    const chunk = JSON.parse(line.slice(6))
    assert.ok(chunk.choices, 'stream failed before the fake worker was released')
    const { delta, finish_reason } = chunk.choices[0]
    assert.equal(delta.tool_calls, undefined)
    if (delta.reasoning_content) {
      assert.deepEqual(delta, { reasoning_content: 'Codex · working\n' })
      visible.push('working')
      writeFileSync(release, '', { flag: 'wx' })
    }
    if (delta.content) visible.push(delta.content)
    if (finish_reason) visible.push(finish_reason)
  }
  assert.deepEqual(visible, ['working', 'FINAL-OK', 'stop', 'done'])
  const vars = rw.env.ROUTEWISE_VAR_DIR
  const journals = readdirSync(vars).filter(name => name.startsWith('live_v2.'))
  assert.equal(journals.length, 1)
  const journal = readFileSync(join(vars, journals[0]), 'utf8')
  assert.doesNotMatch(journal, /PRIVATE-|FINAL-OK/)
  const events = journal.trim().split('\n').map(line => JSON.parse(line))
  assert.deepEqual(events.map(e => [e.source, e.kind, e.detail]), [
    ['codex', 'turn_start', {}], ['codex', 'done', {}],
  ])
})

test('Codex seat is served by an OpenAI API key when no codex CLI exists', async () => {
  const mock = await startMock()
  const rw = await boot({
    route: { provider: 'openai-codex', model: 'gpt-test' },
    env: { ROUTEWISE_OPENAI_API_KEY: 'sk-test-openai-aaaaaaaaaaaaaaaa', ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${mock.port}/v1` },
  })
  try {
    const res = await rw.ask()
    assert.equal(res.status, 200)
    const out = await res.json()
    assert.equal(out.choices[0].message.content, 'openai-mock-ok')
    const call = mock.seen.find((r) => r.url === '/v1/chat/completions')
    assert.ok(call, 'mock OpenAI was called')
    assert.equal(call.headers.authorization, 'Bearer sk-test-openai-aaaaaaaaaaaaaaaa')
    assert.equal(call.body.model, 'gpt-test')
    assert.equal(call.body.stream, false)
    const event = (await rw.activity()).events.find((e) => e.kind === 'inference' && e.status === 'complete')
    assert.equal(event.provider, 'openai-api')
    assert.equal(event.cost_basis, 'api', 'metered API inference must not be labeled as subscription')
  } finally { rw.stop(); mock.server.close() }
})

test('Claude seat is served by an Anthropic API key, including tool calls and streaming', async () => {
  const mock = await startMock()
  const rw = await boot({
    route: { provider: 'anthropic', model: 'claude-test' },
    env: { ANTHROPIC_API_KEY: 'sk-ant-test-aaaaaaaaaaaaaaaa', ROUTEWISE_ANTHROPIC_BASE_URL: `http://127.0.0.1:${mock.port}` },
  })
  try {
    const plain = await (await rw.ask()).json()
    assert.equal(plain.choices[0].message.content, 'anthropic-mock-ok')
    // Without an OpenRouter key the routing decision itself goes through `decision_backends`
    // (here the Anthropic API), so pick the call that carries the routed model.
    const first = mock.seen.find((r) => r.url === '/v1/messages' && r.body.model === 'claude-test')
    assert.ok(first, 'routed completion reached the Anthropic API')
    assert.ok(mock.seen.some((r) => r.url === '/v1/messages' && r.body.model !== 'claude-test'), 'decision used the API-key backend')
    const decisions = (await rw.activity()).events.filter((e) => e.kind === 'decision')
    assert.ok(decisions.length > 0)
    assert.ok(decisions.every((e) => e.provider === 'anthropic-api'), 'decision ledger must identify the actual paid provider')
    assert.ok(decisions.every((e) => e.model === 'claude-sonnet-5-5'))
    assert.equal(first.headers['x-api-key'], 'sk-ant-test-aaaaaaaaaaaaaaaa')
    assert.equal(first.headers['anthropic-version'], '2023-06-01')
    assert.equal(first.body.model, 'claude-test')
    assert.equal(first.body.messages[0].role, 'user')

    const tools = [{ type: 'function', function: { name: 'get_weather', parameters: { type: 'object', properties: { city: { type: 'string' } } } } }]
    const tooled = await (await rw.ask({ tools })).json()
    const call = tooled.choices[0].message.tool_calls[0]
    assert.equal(call.function.name, 'get_weather')
    assert.deepEqual(JSON.parse(call.function.arguments), { city: 'Rome' })
    assert.equal(tooled.choices[0].finish_reason, 'tool_calls')

    const stream = await rw.ask({ stream: true })
    const text = await stream.text()
    assert.match(text, /anthropic-mock-ok/)
    assert.match(text, /\[DONE\]/)
  } finally { rw.stop(); mock.server.close() }
})

test('pool serves an Anthropic API-only seat without a worker', async () => {
  const mock = await startMock()
  const rw = await boot({
    pool: true,
    route: { provider: 'anthropic', model: 'claude-test' },
    env: { ROUTEWISE_ANTHROPIC_API_KEY: 'test-anthropic-key', ROUTEWISE_ANTHROPIC_BASE_URL: `http://127.0.0.1:${mock.port}` },
  })
  try {
    const res = await rw.ask()
    assert.equal(res.status, 200, await res.clone().text())
    assert.equal((await res.json()).choices[0].message.content, 'anthropic-mock-ok')
    const event = (await rw.activity()).events.find((e) => e.kind === 'inference' && e.status === 'complete')
    assert.equal(event.provider, 'anthropic-api')
    assert.equal(event.cost_basis, 'api')
  } finally { rw.stop(); mock.server.close() }
})

test('pool honors the API stand-in cooldown on the next request', async () => {
  const mock = await startMock({ failModel: 'claude-test' })
  const rw = await boot({
    pool: true,
    route: { provider: 'anthropic', model: 'claude-test' },
    env: { ROUTEWISE_ANTHROPIC_API_KEY: 'test-anthropic-key', ROUTEWISE_ANTHROPIC_BASE_URL: `http://127.0.0.1:${mock.port}` },
  })
  try {
    await (await rw.ask()).text()
    await (await rw.ask()).text()
    assert.equal(mock.seen.filter((r) => r.body?.model === 'claude-test').length, 1,
      'a cooling-down API key must not be retried under its subscription seat')
  } finally { rw.stop(); mock.server.close() }
})

test('doctor reports API-key stand-ins and never prints a key', () => {
  const secret = 'sk-test-doctor-aaaaaaaaaaaaaaaa'
  const out = spawnSync(BIN, ['doctor', '--json'], {
    env: { HOME: tmpdir(), PATH: '/nonexistent', OPENAI_API_KEY: secret },
  })
  assert.equal(out.status, 0)
  const text = String(out.stdout)
  assert.ok(!text.includes(secret))
  const rows = Object.fromEntries(JSON.parse(text).providers.map((p) => [p.provider, p]))
  assert.equal(rows['openai-codex'].ready, true)
  assert.equal(rows['openai-codex'].fallback, 'openai-api')
  assert.equal(rows['anthropic-api'].ready, false)
})
