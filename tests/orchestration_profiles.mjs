// With an isolated HOME and absolute ROUTEWISE_BIN: node --test tests/orchestration_profiles.mjs
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { isAbsolute, join } from 'node:path'
import { tmpdir } from 'node:os'
import { setTimeout as sleep } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import test from 'node:test'
import { managedKey, dashboardEnv, dashboardSession, waitForRoutewise } from './dashboard_fixture.mjs'

const root = fileURLToPath(new URL('..', import.meta.url))
const bin = process.env.ROUTEWISE_BIN || join(root, 'target/debug/routewise')
const model = 'auto-team-1'
const builtIn = { enabled: true, active_pool: 'outside', pools: { outside: { name: 'Outside', models: ['openai-api/c'] } } }
const profile = { enabled: true, strategy: 'auto-fast', active_pool: 'team', pools: { team: { name: 'Team', models: ['openai-api/a', 'openai-api/b'] } } }
const agent = { role: 'worker', model, rule: 'Fixture rule' }
const start = { orchestration: 'job', input: 'Fixture input', parallelism: 1 }

async function fixture(t) {
  assert.ok(isAbsolute(bin), 'ROUTEWISE_BIN must be absolute')
  const dir = mkdtempSync(join(tmpdir(), 'rw-custom-profile-'))

  const calls = []
  const upstream = createServer(async (req, res) => {
    let text = ''
    for await (const chunk of req) text += chunk
    const body = JSON.parse(text)
    calls.push({ body, res })

    if (fail) return res.writeHead(429).end('{}')
    finish(calls.at(-1))
  })
  let fail = false
  function finish({ body, res }) {
    if (body.stream) {
      res.writeHead(200, { 'content-type': 'text/event-stream' })
      const ch = { id: 'fixture', model: body.model, object: 'chat.completion.chunk', created: 1,
        choices: [{ index: 0, delta: { content: 'fixture answer' }, finish_reason: 'stop' }] }
      return res.end(`data: ${JSON.stringify(ch)}\n\ndata: [DONE]\n\n`)
    }
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ model: body.model, choices: [{ message: { role: 'assistant', content: 'fixture answer' }, finish_reason: 'stop' }] }))
  }
  upstream.listen(0, '127.0.0.1'); await once(upstream, 'listening')
  t.after(() => { upstream.closeAllConnections(); upstream.close() })
  const cfg = JSON.parse(readFileSync(join(root, 'data/routes.example.json')))
  cfg.matrix_refresh = { max_age_seconds: 0 }
  cfg.fallback_free_only = false
  cfg.routing_mode = 'legacy'
  cfg.routes.subscription = [{ provider: 'openai-api', model: 'c' }]
  cfg.decision_backends = [{ provider: 'openrouter', model: 'unused' }]
  const allow = ['a', 'b', 'c'].map(id => `openai-api/${id}`)
  cfg.swarm = { catalog: { allow } }
  const configPath = join(dir, 'routes.json')
  writeFileSync(configPath, JSON.stringify(cfg))
  writeFileSync(join(dir, 'capability_matrix.json'), JSON.stringify({ models: ['a', 'b', 'c'].map((id, i) => ({
    provider: 'openai-api', model: id, max_usd_per_m: 1, quota_cost: 1,
    latency_ms: [800, 150, 20][i], quality: { general: [0.8, 0.2, 0.99][i] },
  })) }))
  const env = { HOME: dir, XDG_CONFIG_HOME: dir, HERMES_HOME: dir, ROUTEWISE_ROOT: root,
    ROUTEWISE_VAR_DIR: dir, ROUTEWISE_CONFIG: configPath, PATH: '', ...dashboardEnv,
    ROUTEWISE_OPENAI_API_KEY: 'fixture', ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${upstream.address().port}/v1` }
  const setup = spawnSync(bin, ['setup-token'], { env })
  assert.equal(setup.status, 0, String(setup.error || setup.stderr))
  const probe = createServer()
  probe.listen(0, '127.0.0.1'); await once(probe, 'listening')
  const port = probe.address().port
  await new Promise(resolve => probe.close(resolve))
  const origin = `http://127.0.0.1:${port}`
  let child
  async function boot() {
    child = spawn(bin, ['serve', '--port', String(port)], { env, stdio: ['ignore', 'ignore', 'pipe'] })
    await waitForRoutewise(child, origin)
  }
  async function stop() {
    if (child?.pid && child.exitCode === null && child.signalCode === null) {
      const exited = once(child, 'exit'); child.kill(); await exited
    }
  }
  t.after(async () => { await stop(); rmSync(dir, { recursive: true, force: true }) })
  await boot()
  let session = await dashboardSession(origin)
  const bearer = { authorization: 'Bearer ' + await managedKey(origin, session) }
  async function request(path, status, { method = 'GET', body, headers = session, stream = false } = {}) {
    const res = await fetch(origin + path, { method, headers: { ...headers, origin, 'content-type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(7500) })
    const data = stream ? await res.text() : await res.json()
    assert.equal(res.status, status, `${method} ${path}: ${JSON.stringify(data)}`)
    return data
  }
  const put = (path, body, status = 200) => request('/api/swarm/' + path, status, { body, method: 'PUT' })
  const get = path => request('/api/swarm/' + path, 200)
  const ids = async (query = '') => (await request('/v1/models' + query, 200, { headers: bearer })).data.map(m => m.id)
  const chat = (status = 200, stream = false, requested = model, extra = {}) => request('/v1/chat/completions', status, {
    method: 'POST', headers: bearer, body: { model: requested, stream, messages: [{ role: 'user', content: 'Example' }], ...extra }, stream: stream && status === 200,
  })
  const reboot = async () => {
    await stop(); await boot()
    const response = await fetch(origin + '/api/session', { method: 'POST', signal: AbortSignal.timeout(7500),
      headers: { origin, 'content-type': 'application/json' }, body: JSON.stringify({
        email: dashboardEnv.ROUTEWISE_DASHBOARD_EMAIL, password: 'smoke-ready-fixture-password',
      }) })
    assert.equal(response.status, 200)
    session = { cookie: response.headers.get('set-cookie').split(';')[0] }
  }
  return { allow, calls, chat, get, ids, put, reboot, request, setFail: () => { fail = true } }
}

async function until(read, condition) {
  const end = performance.now() + 7500
  do {
    const value = await read()
    if (condition(value)) return value
    await sleep(25)
  } while (performance.now() < end)
  assert.fail('Fixture transition timed out')
}

const install = async f => {
  await f.put('profiles', { [model]: profile, 'auto-fast': builtIn })
  await f.put('agents/team', agent, 201)
  await f.put('orchestrations/job', { nodes: { only: 'team' }, edges: [] }, 201)
}

test('custom profile validation, persistence and assigned-agent deletion protection', async t => {
  const f = await fixture(t)
  await f.request('/api/swarm/profiles', 401, { headers: {} })
  await f.put('profiles', { auto: { ...profile, enabled: false } }, 400)
  for (const alias of ['team', 'auto-', 'auto-Team', 'auto--team', 'auto-team-', 'auto-é', 'auto-' + 'a'.repeat(60)]) {
    await f.put('profiles', { [alias]: profile }, 400)
  }
  for (const invalid of [{ strategy: model }, { strategy: undefined }, { active_pool: undefined },
    { active_pool: 'missing' }, { active_pool: null }, { pools: undefined },
    { pools: { team: { name: 'Team', models: [] } } }]) {
    await f.put('profiles', { [model]: { ...profile, ...invalid } }, 400)
  }
  await f.put('agents/team', agent, 400)
  await install(f)
  for (const method of ['PUT', 'DELETE']) {
    await f.request('/api/swarm/profiles', 400, { method, body: method === 'PUT' ? {} : undefined })
  }
  await f.reboot()
  assert.deepEqual(await f.get('profiles'), { [model]: profile, 'auto-fast': builtIn })
  assert.equal((await f.get('agents/team')).model, model)
  await f.put('agents/team', { ...agent, model: 'auto-fast' })
  await f.put('profiles', { 'auto-fast': builtIn })
  assert.ok(!(await f.ids()).includes(model))
})

test('a fast speed selector on auto is routed through the auto-fast profile', async t => {
  const f = await fixture(t)
  await install(f)
  assert.equal((await f.chat(200, false, 'auto-fast')).model, 'auto-fast')
  const routed = f.calls.at(-1).body.model
  assert.equal(routed, 'c')
  const priority = await f.chat(200, false, 'auto', { service_tier: 'priority' })
  assert.equal(priority.model, 'auto-fast')
  assert.equal(f.calls.at(-1).body.model, routed)
  assert.ok(!('service_tier' in f.calls.at(-1).body))
  const speed = await f.chat(200, false, 'auto', { speed: 'fast' })
  assert.equal(speed.model, 'auto-fast')
  assert.equal(f.calls.at(-1).body.model, routed)
  assert.ok(!('speed' in f.calls.at(-1).body))
  // Without a fast selector the request keeps ordinary auto routing and its fields untouched.
  await f.chat(200, false, 'auto', { service_tier: 'default' })
  assert.equal(f.calls.at(-1).body.model, 'c')
  assert.equal(f.calls.at(-1).body.service_tier, 'default')
})

test('custom rank strategy selects only within its own pool for JSON, SSE and DAG', async t => {
  const f = await fixture(t)
  await install(f)
  assert.ok((await f.ids()).includes(model))
  assert.ok((await f.ids('?provider=routewise')).includes(model))
  assert.ok(!(await f.ids('?provider=openai-api')).includes(model))
  assert.equal((await f.chat()).model, model)
  const stream = await f.chat(200, true)
  const frames = stream.split('\n').filter(line => line.startsWith('data: ') && line !== 'data: [DONE]')
  assert.ok(frames.length > 0)
  for (const frame of frames) assert.equal(JSON.parse(frame.slice(6)).model, model)
  assert.match(stream, /data: \[DONE\]/)
  await f.put('runs/demo', start, 201)
  const run = await until(() => f.get('runs/demo'), r => r.status === 'complete')
  assert.equal(run.nodes.only.requested_model, model)
  assert.equal(run.nodes.only.actual_model, 'b')
  assert.ok(Number.isInteger(run.nodes.only.event_id))
  assert.deepEqual(f.calls.map(c => c.body.model), ['b', 'b', 'b'])
  await f.put('profiles', { [model]: { ...profile, strategy: 'auto-quality' }, 'auto-fast': builtIn })
  await f.chat()
  assert.equal(f.calls.at(-1).body.model, 'a')
})

test('DAG stays in the custom pool on failure and when no member is eligible', async t => {
  const f = await fixture(t)
  await install(f)
  f.setFail()
  await f.put('runs/upstream-failure', start, 201)
  await until(() => f.get('runs/upstream-failure'), r => r.status === 'failed')
  assert.deepEqual(f.calls.map(c => c.body.model), ['b', 'a'])
  await f.put('catalog', { allow: f.allow, deny: ['openai-api/a', 'openai-api/b'] })
  const ids = await f.ids()
  assert.ok(!ids.includes(model))
  assert.ok(ids.includes('auto-fast') && ids.includes('openai-api/c'))
  await f.chat(404)
  await f.put('runs/empty-pool', start, 201)
  const run = await until(() => f.get('runs/empty-pool'), r => r.status === 'failed')
  assert.equal(run.nodes.only.error, 'No eligible models in active profile pool')
  assert.equal(run.nodes.only.event_id, null)
  assert.equal(f.calls.length, 2)
})

test('Direct Catalog OFF hides only direct IDs and rejects cached direct calls', async t => {
  const f = await fixture(t)
  await install(f)
  const direct = 'openai-api/b'
  assert.ok((await f.ids('?provider=openai-api')).includes(direct))
  assert.equal((await f.chat(200, false, direct)).model, direct)
  await f.request('/api/orchestration/catalog', 401, { headers: {}, method: 'PUT', body: { enabled: false } })
  await f.put('catalog', { enabled: false, allow: f.allow })
  const ids = ['auto', 'auto-fast', model]
  assert.deepEqual(await f.ids(), ids)
  assert.deepEqual(await f.ids('?provider=routewise'), ids)
  assert.deepEqual(await f.ids('?provider=openai-api'), [])
  assert.deepEqual(await f.ids('?tools=false'), ids.slice(1))
  assert.deepEqual(await f.ids('?input_modality=image'), ['auto'])
  assert.deepEqual(await f.ids('?input_modality=image&tools=false'), [])
  await f.chat(404, false, direct)
  await f.chat(404, true, direct)
  await f.chat(404, false, model, { metadata: { subscription_only: true } })
  await f.chat(400, false, model, { tools: [{ type: 'function', function: { name: 'test_tool' } }] })
  assert.equal(f.calls.length, 1)
  assert.equal((await f.chat(200, false, 'auto-fast')).model, 'auto-fast')
  assert.equal((await f.chat()).model, model)
  const stream = await f.chat(200, true)
  const frames = stream.split('\n').filter(line => line.startsWith('data: ') && line !== 'data: [DONE]')
  assert.ok(frames.length > 0)
  for (const frame of frames) assert.equal(JSON.parse(frame.slice(6)).model, model)
  assert.match(stream, /data: \[DONE\]/)
  await f.put('runs/direct-off', start, 201)
  const run = await until(() => f.get('runs/direct-off'), r => r.status === 'complete')
  assert.equal(run.nodes.only.requested_model, model)
  assert.equal(run.nodes.only.actual_model, 'b')
  assert.deepEqual(f.calls.map(c => c.body.model), ['b', 'c', 'b', 'b', 'b'])

  await f.put('catalog', { enabled: false, allow: ['openai-api/b', 'openai-api/c'], deny: ['openai-api/b'] })
  assert.deepEqual(await f.ids(), ['auto', 'auto-fast'])
  await f.chat(404)
  await f.put('runs/direct-off-empty', start, 201)
  const failed = await until(() => f.get('runs/direct-off-empty'), r => r.status === 'failed')
  assert.equal(failed.nodes.only.error, 'No eligible models in active profile pool')
  assert.equal(failed.nodes.only.event_id, null)
  assert.equal(f.calls.length, 5)
  assert.equal((await f.chat(200, false, 'auto')).model, 'auto')
  assert.equal(f.calls.at(-1).body.model, 'c')
})

test('DAG reports a disabled custom profile without executing or reassigning it', async t => {
  const f = await fixture(t)
  await install(f)
  await f.put('profiles', { [model]: { ...profile, enabled: false }, 'auto-fast': builtIn })
  assert.ok(!(await f.ids()).includes(model))
  await f.chat(404)
  assert.equal((await f.get('agents/team')).model, model)
  await f.put('profiles', {}, 400)
  await f.put('runs/disabled', start, 201)
  const run = await until(() => f.get('runs/disabled'), r => r.status === 'failed')
  assert.equal(run.nodes.only.error, 'Auto profile is disabled or unavailable')
  assert.equal(run.nodes.only.event_id, null)
  assert.equal(f.calls.length, 0)
})
