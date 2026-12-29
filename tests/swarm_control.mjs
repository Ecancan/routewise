// cargo build --locked && node --test tests/swarm_control.mjs
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, mkdirSync, readFileSync, renameSync, rmdirSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import test from 'node:test'

const root = fileURLToPath(new URL('..', import.meta.url))
const bin = process.env.ROUTEWISE_BIN || join(root, 'target/debug/routewise')
const email = 'owner@example.test'
const other = 'other@example.test'
const password = 'fixture-password-not-used-elsewhere'
const changed = 'fixture-password-replacement'

async function fixture(t) {
  const dir = mkdtempSync(join(root, 'target/swarm-test-'))
  let child
  async function stop() {
    if (child?.exitCode === null && child.signalCode === null) {
      const done = once(child, 'exit'); child.kill(); await done
    }
  }
  t.after(async () => { await stop(); rmSync(dir, { recursive: true, force: true }) })
  const path = join(dir, 'routes.json')
  const cfg = JSON.parse(readFileSync(join(root, 'data/routes.example.json')))
  writeFileSync(path, JSON.stringify(cfg))
  const env = { HOME: dir, XDG_CONFIG_HOME: dir, HERMES_HOME: dir, ROUTEWISE_ROOT: root,
    ROUTEWISE_VAR_DIR: dir, ROUTEWISE_CONFIG: path, PATH: join(dir, 'empty'),
    ROUTEWISE_DASHBOARD_EMAIL: email, ROUTEWISE_DASHBOARD_PASSWORD: password }
  mkdirSync(env.PATH)
  const setup = spawnSync(bin, ['setup-token'], { env })
  assert.equal(setup.status, 0, String(setup.error || setup.stderr))
  const bearer = { authorization: 'Bearer ' + readFileSync(join(dir, 'routewise-token'), 'utf8').trim() }
  const socket = createServer()
  socket.listen(0, '127.0.0.1'); await once(socket, 'listening')
  const port = socket.address().port
  await new Promise(resolve => socket.close(resolve))
  const origin = `http://127.0.0.1:${port}`
  async function start() {
    child = spawn(bin, ['serve', '--port', String(port)], { env, stdio: 'ignore' })
    for (let i = 0; i < 400; ++i) {
      try { if ((await fetch(origin + '/health')).ok) return } catch {}
      if (child.exitCode !== null) break
      await new Promise(r => setTimeout(r, 30))
    }
    assert.fail('isolated router did not start')
  }
  await start()
  async function req(route, status, { method = 'GET', body, headers = {}, sameOrigin = method !== 'GET' } = {}) {
    const res = await fetch(origin + route, { method, headers: { ...(sameOrigin && { origin }),
      ...(body !== undefined && { 'content-type': 'application/json' }), ...headers },
      body: body === undefined ? undefined : JSON.stringify(body) })
    const data = await res.json()
    assert.equal(res.status, status, `${method} ${route}: ${JSON.stringify(data)}`)
    assert.equal(res.headers.get('cache-control'), 'no-store')
    return { data, cookie: res.headers.get('set-cookie') }
  }
  async function login(email, secret = password) {
    const { cookie } = await req('/api/session', 200, { method: 'POST', body: { email, password: secret } })
    assert.match(cookie, /HttpOnly; SameSite=Strict/)
    return { cookie: cookie.split(';')[0] }
  }
  const change = headers => req('/api/account/password', 200, { method: 'POST', headers,
    body: { current_password: password, new_password: changed } })
  return { req, login, change, bearer, path, restart: async () => { await stop(); await start() } }
}

test('session boundary, origin, legacy denial, and revocation', async t => {
  const { req, login, change, bearer } = await fixture(t)
  for (const path of ['/api/swarm', '/api/swarm/agents', '/api/config?x=1', '/api/worker/live?session=fixture', '/api/activity?limit=1']) {
    await req(path, 401)
    await req(path, 401, { headers: bearer })
  }
  assert.deepEqual((await req('/api/stats', 200)).data.recent, [])
  await req('/api/swarm/agents/test', 401, { method: 'DELETE', headers: bearer })
  await req('/v1/chat/completions', 401, { method: 'POST', body: {} })
  const session = await login(email)
  await req('/api/swarm', 403, { headers: session })
  await change(session)
  await req('/v1/chat/completions', 401, { method: 'POST', body: {}, headers: session })
  await req('/v1/chat/completions', 400, { method: 'POST', body: {}, headers: bearer })
  await req('/api/swarm', 200, { headers: session })
  await req('/api/swarm', 403, { headers: { ...session, origin: 'https://foreign.example.test' } })
  await req('/api/swarm/scheduler', 403, { method: 'PUT', body: {}, headers: { ...session, origin: 'null' } })
  await req('/api/swarm/agents/test', 403, { method: 'DELETE', headers: session, sameOrigin: false })
  await req('/api/logout', 403, { method: 'POST', body: {}, headers: { ...session, origin: 'https://foreign.example.test' } })
  const { cookie } = await req('/api/logout', 200, { method: 'POST', body: {}, headers: session })
  assert.match(cookie, /Max-Age=0/)
  await req('/api/swarm', 401, { headers: session })
})

test('owned CRUD, version history, DAG checks and atomic persistent config', async t => {
  const { req, login, change, path, restart } = await fixture(t)
  let headers = await login(email)
  await change(headers)
  const write = (route, body, status = 200) => req(route, status, { method: 'PUT', body, headers })
  const agent = { role: 'worker', model: 'openrouter/example/nested', rule: 'Original rule' }
  const graph = { nodes: { start: 'worker', finish: 'worker' }, edges: [['start', 'finish']] }
  await write('/api/swarm/catalog', { deny: ['openrouter/example/nested'] })
  await write('/api/swarm/profiles', { 'auto-fast': { enabled: true } })
  await write('/api/swarm/scheduler', { agent: { max_depth: 3 } })
  await write('/api/swarm/agents/worker', agent, 201)
  await write('/api/swarm/agents/worker', { ...agent, rule: 'Revised rule' })
  await write('/api/swarm/agents/worker', { ...agent, rule: 'Revised rule' })
  await write('/api/swarm/orchestrations/build', graph, 201)
  await write('/api/swarm/clients/runner', { enabled: true, agents: ['worker'], orchestrations: ['build'] }, 201)
  const before = readFileSync(path, 'utf8')
  await write('/api/swarm/orchestrations/build', { ...graph, edges: [...graph.edges, ['finish', 'start']] }, 400)
  await write('/api/swarm/scheduler', { agent: { max_depth: -1 } }, 400)
  await write('/api/swarm/scheduler', { max_concurrent: 1 }, 400)
  await write('/api/swarm/agents/worker', { ...agent, owner: other }, 400)
  await write('/api/swarm/agents/worker', { ...agent, subscription_only: true }, 400)
  await req('/api/swarm/agents/worker', 400, { method: 'DELETE', headers })
  await req('/api/config', 400, { method: 'POST', headers, body: { swarm: {} } })
  assert.equal(readFileSync(path, 'utf8'), before)
  // Make the destination unwritable by atomic rename, even as a privileged test user.
  renameSync(path, path + '.original')
  try {
    mkdirSync(path)
    await write('/api/swarm/scheduler', { agent: { max_depth: 4 } }, 500)
    assert.equal((await req('/api/swarm/scheduler', 200, { headers })).data.agent.max_depth, 3)
  } finally {
    rmdirSync(path)
    renameSync(path + '.original', path)
  }
  const legacy = (await req('/api/config', 200, { headers })).data
  assert.equal(legacy.swarm, undefined)
  const legacyWrite = (await req('/api/config', 200, { method: 'POST', headers, body: { min_confidence: 0.7 } })).data
  assert.equal(legacyWrite.config.swarm, undefined)
  const overview = (await req('/api/stats', 200)).data
  assert.doesNotMatch(JSON.stringify(overview), /Original rule|example\/nested|owner@example/)
  await req('/api/users', 200, { method: 'POST', headers, body: { action: 'add', email: other, password } })
  const foreign = await login(other)
  await change(foreign)
  await req('/api/users', 403, { method: 'POST', headers: foreign, body: { action: 'reset_password', email, password } })
  await req('/api/swarm/catalog', 403, { method: 'PUT', headers: foreign, body: {} })
  await req('/api/swarm/agents/worker', 404, { headers: foreign })
  await req('/api/swarm/agents/worker', 404, { method: 'PUT', body: agent, headers: foreign })
  await req('/api/swarm/clients/foreign', 400, { method: 'PUT', body: { enabled: true, agents: ['worker'] }, headers: foreign })
  await req('/api/swarm/clients/runner', 404, { method: 'DELETE', headers: foreign })
  assert.deepEqual((await req('/api/swarm/agents', 200, { headers: foreign })).data, {})
  await restart()
  await req('/api/swarm', 401, { headers })
  headers = await login(email, changed)
  const saved = (await req('/api/swarm', 200, { headers })).data
  assert.deepEqual(saved.agents.worker.rules.map(r => [r.version, r.content]), [[1, 'Original rule'], [2, 'Revised rule']])
  assert.deepEqual(saved.orchestrations.build.edges, graph.edges)
  assert.deepEqual(saved.catalog.deny, ['openrouter/example/nested'])
  assert.equal(saved.profiles['auto-fast'].enabled, true)
  assert.equal(saved.scheduler.agent.max_depth, 3)
  assert.equal(saved.clients.runner.enabled, true)
  for (const name of ['clients/runner', 'orchestrations/build', 'agents/worker', 'scheduler', 'profiles', 'catalog']) {
    await req('/api/swarm/' + name, 200, { method: 'DELETE', headers })
  }
  assert.deepEqual((await req('/api/swarm', 200, { headers })).data,
    { catalog: {}, profiles: {}, agents: {}, orchestrations: {}, scheduler: {}, clients: {} })
})
