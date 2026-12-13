// End-to-end proof that Routewise serves requests with NO vendor CLI and NO Hermes:
// the real binary runs with an empty PATH and API keys only, against a mock OpenAI /
// Anthropic upstream. Run: `cargo build --release && node --test tests/standalone_smoke.mjs`
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs'
import http from 'node:http'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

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
        res.end(JSON.stringify({
          id: 'chatcmpl-mock', object: 'chat.completion', created: 1, model: body.model,
          choices: [{ index: 0, message: { role: 'assistant', content: 'openai-mock-ok' }, finish_reason: 'stop' }],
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

async function boot({ route, env, pool = false }) {
  const dir = mkdtempSync(join(tmpdir(), 'rw-standalone-'))
  const home = join(dir, 'home')
  const xdg = join(dir, 'xdg')
  const vars = join(dir, 'var')
  for (const d of [home, xdg, vars]) mkdirSync(d, { recursive: true })
  const cfg = JSON.parse(readFileSync(join(ROOT, 'data/routes.example.json'), 'utf8'))
  cfg.routing_mode = pool ? 'subscription_pool' : 'legacy'
  cfg.routes.subscription = [route]
  cfg.claude_worker = { ...cfg.claude_worker, enabled: false }
  if (pool) {
    cfg.pool = { ...cfg.pool, subscriptions: [{ provider: route.provider, credential: route.provider }], target_share: { [route.provider]: 1 } }
    writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: [
      { provider: route.provider, model: route.model, quality: { general: 0.9 }, quota_cost: 0.5 },
    ] }))
  }
  writeFileSync(join(vars, 'routes.json'), JSON.stringify(cfg))
  // An empty PATH: no codex, no claude, no opencode, no hermes.
  const base = { HOME: home, XDG_CONFIG_HOME: xdg, ROUTEWISE_VAR_DIR: vars, ROUTEWISE_ROOT: ROOT, PATH: join(dir, 'empty-bin') }
  const full = { ...base, ...env }
  const tok = spawnSync(BIN, ['setup-token'], { env: full })
  assert.equal(tok.status, 0, String(tok.stderr))
  const token = readFileSync(join(xdg, 'routewise', 'routewise-token'), 'utf8').trim()
  const port = 20000 + Math.floor(Math.random() * 20000)
  const child = spawn(BIN, ['serve', '--port', String(port)], { env: full, stdio: 'ignore' })
  for (let i = 0; i < 100; i++) {
    try { await fetch(`http://127.0.0.1:${port}/api/stats`); break } catch { await sleep(100) }
  }
  const ask = (extra = {}) => fetch(`http://127.0.0.1:${port}/v1/chat/completions`, {
    method: 'POST',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json', 'x-routewise-session': `s-${Math.random()}` },
    body: JSON.stringify({ model: 'auto', messages: [{ role: 'user', content: 'Say hi' }], ...extra }),
  })
  const stop = () => { child.kill(); rmSync(dir, { recursive: true, force: true }) }
  const activity = async () => (await fetch(`http://127.0.0.1:${port}/api/activity`)).json()
  return { ask, stop, env: full, activity }
}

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
