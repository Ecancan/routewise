import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { fileURLToPath } from 'node:url'
import test from 'node:test'
import { dashboardEnv, dashboardSession, waitForRoutewise } from './dashboard_fixture.mjs'

const root = fileURLToPath(new URL('../', import.meta.url))
const bin = process.env.ROUTEWISE_BIN || join(root, 'target/debug/routewise')
const provider = 'custom-seat'
const models = ['family/first', 'family/second', 'unlisted']
const ids = models.map(model => `${provider}/${model}`)
const routes = models.slice(0, 2).map((model, i) => ({ provider, model, credential: `binding-${i}` }))
const metered = { budget: 'fixture/budget', premium: 'fixture/premium' }
const free = 'fixture/verified:free'
const catalogModel = (id, price) => ({ id, context_length: 131072,
  architecture: { input_modalities: ['text'], output_modalities: ['text'] },
  pricing: { prompt: price, completion: price, request: '0' } })

async function listen(server) {
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  return `http://127.0.0.1:${server.address().port}`
}

async function fixture(t, { failure, profile, caps = [], mode = 'legacy', matrix = true,
  judge, credits, premium = false, freeOnly = true, offerFree = true } = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'routewise-fixed-priority-'))
  const calls = []
  const outbound = []
  const upstream = createServer(async (req, res) => {
    let raw = ''
    for await (const chunk of req) raw += chunk
    const json = value => res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify(value))
    if (judge && req.url === '/judge/chat/completions') {
      const questions = JSON.parse(JSON.parse(raw).messages[1].content).questions
      assert.ok(questions.route.criteria[judge])
      const answers = Object.fromEntries(Object.entries(questions).map(([name, q]) => [name,
        { type: 'choice', choice: name === 'route' ? judge : Object.keys(q.criteria)[0], confidence: 0.99 }]))
      calls.push('classifier')
      return json({ model: 'gpt-fixture-judge', choices: [{ message: { content: JSON.stringify({ answers }) } }],
        usage: { prompt_tokens: 10, completion_tokens: 10 } })
    }
    if (req.url === '/or/credits') {
      calls.push('credits')
      if (credits === 'error') return res.writeHead(503).end('{}')
      return json({ data: { total_credits: credits, total_usage: 0 } })
    }
    if (req.url === '/or/models/user') return json({ data: [catalogModel(metered[judge], '0.0000001')] })
    if (req.url === '/or/models') return json({ data: [catalogModel(metered.budget, '0.0000001'),
      ...(offerFree ? [catalogModel(free, '0')] : [])] })
    if (req.url.startsWith('/or/benchmarks?')) return json({ data: [] })
    if (req.url !== '/v1/chat/completions' && req.url !== '/or/chat/completions') {
      calls.push(req.url)
      return res.writeHead(404).end('{}')
    }
    const payload = JSON.parse(raw)
    const { model, stream } = payload
    calls.push(model)
    outbound.push({ url: req.url, payload })
    if ((failure === 'all' && models.includes(model)) || models.indexOf(model) === failure) return res.writeHead(429).end('{}')
    const reply = { id: 'fixture', model, created: 1, choices: [{ index: 0, finish_reason: 'stop' }] }
    const message = { role: 'assistant', content: 'fixture answer' }
    if (stream) {
      reply.object = 'chat.completion.chunk'
      reply.choices[0].delta = message
      return res.writeHead(200, { 'content-type': 'text/event-stream' }).end(`data: ${JSON.stringify(reply)}\n\ndata: [DONE]\n\n`)
    }
    reply.choices[0].message = message
    res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify(reply))
  })
  const base = await listen(upstream)
  t.after(() => { upstream.closeAllConnections(); upstream.close() })
  const cfg = JSON.parse(readFileSync(join(root, 'data/routes.example.json')))
  Object.assign(cfg, { routing_mode: mode, matrix_refresh: { max_age_seconds: 0 }, fallback_free_only: freeOnly,
    premium_enabled: premium, decision_backends: judge ? [{ provider: 'openai-api', model: 'gpt-fixture-judge' }]
      : [{ provider: 'openrouter', model: 'fixture-decision' }],
    custom_providers: [{ id: provider, label: 'Fixture seat', base_url: `${base}/v1`, billing: 'subscription', models: models.map(id => ({ id })) }],
    orchestration: { catalog: { enabled: true }, profiles: profile || {} } })
  cfg.routes.subscription = routes
  if (judge) for (const [route, model] of Object.entries(metered)) cfg.routes[route] = { provider: 'openrouter', model }
  cfg.pool.subscriptions = [{ provider, credential: provider }]
  const config = join(dir, 'routes.json')
  writeFileSync(config, JSON.stringify(cfg))
  if (matrix) writeFileSync(join(dir, 'capability_matrix.json'), JSON.stringify({ models: models.map((model, i) => ({
    provider, model, available: true, context_length: 32768, tools: true, vision: false,
    quality: { general: [0.1, 0.8, 1][i] }, ...caps[i],
  })) }))
  const env = { HOME: dir, XDG_CONFIG_HOME: dir, HERMES_HOME: dir, TMPDIR: dir, PATH: '',
    ROUTEWISE_ROOT: root, ROUTEWISE_CONFIG: config, ROUTEWISE_VAR_DIR: dir,
    ROUTEWISE_OPENROUTER_BASE_URL: `${base}/or`, ROUTEWISE_OPENAI_BASE_URL: `${base}/judge`, ...dashboardEnv,
    ...(judge ? { ROUTEWISE_OPENAI_API_KEY: 'fixture-only' } : {}),
    ...(credits !== undefined ? { ROUTEWISE_OPENROUTER_API_KEY: 'fixture-only' } : {}) }
  const setup = spawnSync(bin, ['setup-token'], { env })
  assert.equal(setup.status, 0, String(setup.error || setup.stderr))
  const token = readFileSync(join(dir, 'routewise-token'), 'utf8').trim()
  const probe = createServer()
  const origin = await listen(probe)
  const port = probe.address().port
  await new Promise(resolve => probe.close(resolve))
  const child = spawn(bin, ['serve', '--port', String(port)], { env, stdio: ['ignore', 'ignore', 'pipe'] })
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null && child.pid) {
      const exited = once(child, 'exit'); child.kill(); await exited
    }
    rmSync(dir, { recursive: true, force: true })
  })
  await waitForRoutewise(child, origin)
  async function chat({ model = 'auto', stream = false, status = 200, ...extra } = {}) {
    const res = await fetch(origin + '/v1/chat/completions', { method: 'POST', signal: AbortSignal.timeout(10000),
      headers: { authorization: 'Bearer ' + token, 'content-type': 'application/json', 'x-routewise-session': 'same-session' },
      body: JSON.stringify({ model, stream, messages: [{ role: 'user', content: 'Fixture input' }], ...extra }),
    })
    const raw = await res.text()
    assert.equal(res.status, status, raw)
    if (status !== 200) return raw
    if (!stream) {
      const payload = JSON.parse(raw)
      assert.equal(payload.model, model)
      assert.equal(payload.choices[0].message.content, 'fixture answer')
    } else {
      const frames = raw.split('\n').filter(line => line.startsWith('data: ')).map(line => line.slice(6))
      assert.equal(frames.pop(), '[DONE]')
      const chunks = frames.map(JSON.parse)
      assert.ok(chunks.length > 0)
      assert.ok(chunks.every(chunk => chunk.model === model))
      assert.equal(chunks.map(chunk => chunk.choices[0]?.delta?.content || '').join(''), 'fixture answer')
    }
  }
  const panel = async () => {
    const session = await dashboardSession(origin)
    return async (path, method = 'GET', body) => {
      const res = await fetch(origin + path, { method, signal: AbortSignal.timeout(10000),
        headers: { ...session, origin, 'content-type': 'application/json' }, body: JSON.stringify(body) })
      const result = await res.json()
      assert.equal(res.status, 200, `${method} ${path}: ${JSON.stringify(result)}`)
      return result
    }
  }
  const events = () => {
    const db = new DatabaseSync(join(dir, 'routewise-usage.sqlite3'), { readOnly: true })
    try {
      return db.prepare('SELECT kind, route, provider, model, reason, model_reason FROM events ORDER BY id').all()
        .map(row => ({ ...row }))
    } finally { db.close() }
  }
  return { calls, chat, panel, outbound, events }
}

const pool = models => ({ enabled: true, strategy: 'auto-quality', active_pool: 'exact', pools: { exact: { name: 'Exact', models } } })

for (const [matrix, stream] of [[false, false], [true, false], [true, true]]) {
  test(`ordinary Auto classifies before fixed subscription (Matrix=${matrix}, SSE=${stream})`, async t => {
    const { calls, chat, events, outbound } = await fixture(t, { matrix, judge: 'subscription' })
    await chat({ stream })
    assert.deepEqual(calls, ['classifier', models[0]])
    if (matrix) assert.equal(outbound[0].payload.stream, stream)
    assert.deepEqual(events().map(e => [e.kind, e.route, e.provider, e.model, e.reason]), [
      ['decision', 'subscription', 'openai-api', 'gpt-fixture-judge', 'jev'],
      ['inference', 'subscription', provider, models[0], 'jev'],
    ])
    if (matrix) assert.equal(events()[1].model_reason, 'fixed_priority')
  })
}

for (const [name, options, stream, route, model, reason, check] of [
  ['paid budget', { judge: 'budget', credits: 10, freeOnly: false }, false, 'budget', metered.budget, 'jev', true],
  ['free-only budget', { judge: 'budget', credits: 10 }, true, 'budget', free, 'free_fallback', true],
  ['low credits', { judge: 'budget', credits: 0, freeOnly: false }, false, 'subscription', models[0], 'openrouter_credit_unavailable', true],
  ['credit check failure', { judge: 'budget', credits: 'error' }, true, 'subscription', models[0], 'openrouter_credit_check_failed', true],
  ['premium opt-in', { judge: 'premium', credits: 10, premium: true }, true, 'premium', metered.premium, 'jev', true],
  ['premium disabled', { judge: 'premium', credits: 10 }, false, 'subscription', models[0], 'premium_disabled', false],
  ['hard active pool', { judge: 'budget', credits: 10, profile: { auto: pool([ids[1]]) } }, true, 'subscription', models[1], 'active_pool', false],
]) {
  test(`ordinary fixed Auto preserves ${name}`, async t => {
    const { calls, chat, outbound, events } = await fixture(t, options)
    await chat({ stream, ...(model === free ? { models: [metered.budget], plugins: [{ id: 'web' }], provider: { allow_fallbacks: true } } : {}) })
    assert.deepEqual(calls, ['classifier', ...(check ? ['credits'] : []), model])
    assert.equal(outbound[0].url, route === 'subscription' ? '/v1/chat/completions' : '/or/chat/completions')
    if (model === free) {
      const { payload } = outbound[0]
      assert.equal(payload.models, undefined)
      assert.equal(payload.plugins, undefined)
      assert.deepEqual(payload.provider, { max_price: { prompt: 0, completion: 0, request: 0 } })
    }
    assert.deepEqual(events().map(e => [e.kind, e.route, e.reason]), [
      ['decision', route, reason], ['inference', route, reason],
    ])
    assert.equal(events()[1].model, model)
  })
}

test('low credits still block paid budget after all fixed seats reject', async t => {
  const { calls, chat } = await fixture(t, { judge: 'budget', credits: 0, freeOnly: false, failure: 'all' })
  await chat({ status: 502 })
  assert.deepEqual(calls, ['classifier', 'credits', ...models.slice(0, 2), 'credits'])
})

test('free-only budget fails closed when catalog offers only paid models', async t => {
  const { calls, chat } = await fixture(t, { judge: 'budget', credits: 10, offerFree: false })
  await chat({ status: 502 })
  assert.deepEqual(calls, ['classifier', 'credits'])
})

test('exact fixed order wins over quality; direct requests bypass fixed order', async t => {
  const { calls, chat } = await fixture(t)
  await chat()
  await chat({ model: ids[2] })
  assert.deepEqual(calls, [models[0], models[2]])
})

for (const stream of [false, true]) test(`fixed ${stream ? 'SSE' : 'JSON'} retries the next exact same-provider pair`, async t => {
  const { calls, chat } = await fixture(t, { failure: 0 })
  await chat({ stream })
  assert.deepEqual(calls, models.slice(0, 2))
})

test('Default and named profile pools constrain selection and cannot widen on retry', async t => {
  const { calls, chat } = await fixture(t, { failure: 1, profile: { auto: pool([ids[0]]), 'auto-team': pool(ids.slice(1)) } })
  await chat()
  await chat({ model: 'auto-team', status: 429 })
  assert.deepEqual(calls, models.slice(0, 2))
})

test('skips ineligible Matrix rows for tools, context and image payloads', async t => {
  const { calls, chat } = await fixture(t, { caps: [{ tools: false, context_length: 10 }, { vision: true }] })
  await chat({ tools: [{ type: 'function', function: { name: 'fixture' } }], max_tokens: 10,
    messages: [{ role: 'user', content: [{ type: 'text', text: 'Fixture' }, { type: 'image_url', image_url: { url: 'https://example.test/a.png' } }] }] })
  assert.deepEqual(calls, [models[1]])
})

test('protected options follow Default pool and API save changes the next same-session completion', async t => {
  const { calls, chat, panel } = await fixture(t)
  const api = await panel()
  await chat()
  await api('/api/orchestration/profiles', 'PUT', { auto: pool(ids.slice(1)) })
  const { subscription_candidates: choices } = await api('/api/orchestration/options')
  assert.deepEqual(choices, [routes[1], { provider, model: models[2], credential: provider }])
  const { routes: previous } = await api('/api/config')
  await api('/api/config', 'POST', { routes: { ...previous, subscription: [choices[1], ...routes] } })
  const saved = await api('/api/config')
  assert.deepEqual(saved.routes.subscription, [choices[1], ...routes])
  await chat()
  assert.deepEqual(calls, [models[0], models[2]])
})
