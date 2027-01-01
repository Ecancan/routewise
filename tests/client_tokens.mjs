// ROUTEWISE_BIN=/absolute/path/to/routewise node --test tests/client_tokens.mjs
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { once } from 'node:events'
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, isAbsolute } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import test from 'node:test'
import { dashboardEnv, dashboardSession, waitForRoutewise } from './dashboard_fixture.mjs'

const root = fileURLToPath(new URL('..', import.meta.url))
const bin = process.env.ROUTEWISE_BIN || join(root, 'target/debug/routewise')
const model = 'openai-api/fixture/nested'
const other = 'openai-api/other'
const auth = token => ({ authorization: `Bearer ${token}` })

async function fixture(t) {
  assert.ok(isAbsolute(bin))
  const dir = mkdtempSync(join(tmpdir(), 'rw-client-tokens-'))
  const calls = []
  const upstream = createServer(async (req, res) => {
    let raw = ''
    for await (const chunk of req) raw += chunk
    const { model, stream } = JSON.parse(raw)
    calls.push(model)
    if (stream) {
      res.writeHead(200, { 'content-type': 'text/event-stream' })
      return res.end(`data: ${JSON.stringify({ id: 'fixture', model, choices: [{ index: 0, delta: { content: 'fixture reply' }, finish_reason: 'stop' }] })}\n\ndata: ${JSON.stringify({ id: 'fixture', model, choices: [], usage: { prompt_tokens: 4, completion_tokens: 3, total_tokens: 7 } })}\n\ndata: [DONE]\n\n`)
    }
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ model, choices: [{ message: { role: 'assistant', content: 'fixture reply' }, finish_reason: 'stop' }], usage: { prompt_tokens: 4, completion_tokens: 3, total_tokens: 7 } }))
  })
  upstream.listen(0, '127.0.0.1'); await once(upstream, 'listening')
  const probe = createServer()
  probe.listen(0, '127.0.0.1'); await once(probe, 'listening')
  const port = probe.address().port
  await new Promise(resolve => probe.close(resolve))
  const origin = `http://127.0.0.1:${port}`
  const cfg = JSON.parse(readFileSync(join(root, 'data/routes.example.json')))
  cfg.matrix_refresh = { max_age_seconds: 0 }
  cfg.orchestration = { catalog: { allow: [model, other] } }
  const matrix = join(dir, 'capability_matrix.json')
  const writeMatrix = ids => writeFileSync(matrix, JSON.stringify({ models: ids.map(id => ({ provider: 'openai-api', model: id.slice('openai-api/'.length), tools: true, vision: true, context_length: 1000000 })) }))
  writeMatrix([model, other])
  const config = join(dir, 'routes.json')
  writeFileSync(config, JSON.stringify(cfg))
  const env = { HOME: dir, XDG_CONFIG_HOME: dir, HERMES_HOME: dir, ROUTEWISE_ROOT: root,
    ROUTEWISE_VAR_DIR: dir, ROUTEWISE_CONFIG: config, PATH: '', ...dashboardEnv,
    ROUTEWISE_OPENAI_API_KEY: 'fixture', ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${upstream.address().port}/v1` }
  let child
  async function stop() {
    if (child?.pid && child.exitCode === null && child.signalCode === null) {
      const exited = once(child, 'exit'); child.kill(); await exited
    }
  }
  t.after(async () => {
    await stop(); upstream.closeAllConnections(); upstream.close()
    rmSync(dir, { recursive: true, force: true })
  })
  async function boot() {
    child = spawn(bin, ['serve', '--port', String(port)], { env, stdio: ['ignore', 'ignore', 'pipe'] })
    await waitForRoutewise(child, origin)
  }
  const setup = spawnSync(bin, ['setup-token'], { env })
  assert.equal(setup.status, 0)
  const master = auth(readFileSync(join(dir, 'routewise-token'), 'utf8').trim())
  await boot()
  const admin = await dashboardSession(origin)
  async function request(path, status, { body, headers = admin, stream = false, requestOrigin = origin, method } = {}) {
    const response = await fetch(origin + path, {
      method: method || (body === undefined ? 'GET' : 'POST'), headers: { origin: requestOrigin, 'content-type': 'application/json', ...headers },
      body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(7500),
    })
    assert.equal(response.status, status, `${path}: ${response.status === status ? '' : (await response.clone().json().catch(() => null))?.error?.message ?? ''}`)
    if (path === '/api/clients') assert.equal(response.headers.get('cache-control'), 'no-store')
    return stream ? response.text() : response.json()
  }
  const adminPost = (body, status = 200) => request('/api/clients', status, { body })
  const list = () => request('/api/clients', 200)
  const ids = async (headers, query = '') => (await request('/v1/models' + query, 200, { headers })).data.map(v => v.id)
  const chat = (headers, status, requested, stream = false) => request('/v1/chat/completions', status, {
    headers, stream: stream && status === 200, body: { model: requested, stream, messages: [{ role: 'user', content: 'Synthetic input' }] },
  })
  return { dir, origin, calls, master, request, adminPost, list, ids, chat, writeMatrix, restart: async () => { await stop(); await boot() } }
}

test('admin-only clients API creates a private, scoped token with one-time disclosure', async t => {
  const f = await fixture(t)
  await f.request('/api/clients', 401, { headers: {} })
  await f.request('/api/clients', 401, { headers: f.master })
  const create = { action: 'create', scope: 'client', id: 'fixture-client', kind: 'openai', label: 'Fixture', models: [model] }
  await f.request('/api/clients', 403, { requestOrigin: 'https://example.invalid', body: create })
  await f.request('/api/clients', 403, { requestOrigin: 'https://example.invalid' })
  assert.deepEqual((await f.list()).clients, [])
  await f.adminPost({ ...create, kind: 'unsupported' }, 400)
  await f.adminPost({ ...create, models: ['unknown-model'] }, 400)
  const issued = await f.adminPost(create)
  assert.ok(issued.ok && typeof issued.token === 'string' && issued.token.length >= 32)
  const listing = await f.list()
  await f.request('/v1/models', 401, { headers: f.master })
  assert.ok(listing.models.includes(model) && listing.models.includes(other))
  const [{ id, ...row }] = listing.clients
  assert.equal(id, 'fixture-client')
  assert.deepEqual(row, { kind: 'openai', scope: 'client', label: 'Fixture', models: [model], revoked: false, agents: [], workflows: [], requests: 0, tokens: null, last_used: null })
  await f.adminPost(create, 409)
  const file = join(f.dir, 'routewise-clients.json')
  assert.equal(statSync(file).mode & 0o777, 0o600)
  const stored = readFileSync(file, 'utf8')
  const digest = createHash('sha256').update(issued.token).digest('hex')
  assert.ok(stored.includes(digest) && !stored.includes(issued.token) && !JSON.stringify(listing).includes(digest))
  const scoped = auth(issued.token)
  await f.request('/api/clients', 401, { headers: scoped, body: { action: 'test', id } })
  await f.request('/api/config', 401, { headers: scoped })
  await f.request('/v1/worker/live', 404, { headers: scoped })
  assert.deepEqual(await f.ids(scoped), [model])
  assert.deepEqual(await f.ids(scoped, '?provider=routewise'), [])
  assert.deepEqual(await f.adminPost({ action: 'test', id }), { ok: true, models: [model] })
  await f.adminPost({ action: 'test', id, url: 'http://127.0.0.1:1' }, 400)
  assert.equal(f.calls.length, 0)
  await f.chat({ ...scoped, 'x-routewise-client-id': 'another-client' }, 403, other, true)
  assert.equal(f.calls.length, 0)
  assert.equal((await f.chat(scoped, 200, model)).model, model)
  const stream = await f.chat(scoped, 200, model, true)
  assert.ok(stream.includes(model) && stream.includes('fixture reply') && stream.includes('[DONE]'))
  assert.equal(f.calls.length, 2)
  f.writeMatrix([other])
  assert.deepEqual(await f.ids(scoped), [])
  await f.chat(scoped, 404, model)
  assert.equal(f.calls.length, 2)
  f.writeMatrix([model, other])
  assert.deepEqual(await f.adminPost({ action: 'update', id, models: [] }), { ok: true })
  assert.deepEqual(await f.ids(scoped), [])
  await f.chat(scoped, 403, model)
  assert.deepEqual(await f.adminPost({ action: 'update', id, models: null }), { ok: true })
  assert.deepEqual(await f.ids(scoped), listing.models)
  await f.adminPost({ action: 'update', id, label: 'Renamed' })
  assert.equal((await f.list()).clients[0].models, null)
  const rotated = await f.adminPost({ action: 'rotate', id })
  assert.ok(rotated.token && rotated.token !== issued.token)
  await f.request('/v1/models', 401, { headers: scoped })
  await f.request('/v1/worker/live', 401, { headers: scoped })
  await f.chat(scoped, 401, model)
  const used = (await f.list()).clients[0]
  assert.equal(used.requests, 2)
  assert.equal(used.tokens, 14)
  assert.match(used.last_used, /^\d{4}-\d{2}-\d{2}T.*Z$/)
  await f.restart()
  assert.deepEqual(await f.ids(auth(rotated.token)), listing.models)
})

test('revocation is persistent and invalidates discovery and streaming admission', async t => {
  const f = await fixture(t)
  const { token } = await f.adminPost({ action: 'create', scope: 'shared', kind: 'acp', label: 'Adapter' })
  const [{ id }] = (await f.list()).clients
  assert.deepEqual(await f.ids(auth(token)), [])
  assert.deepEqual(await f.adminPost({ action: 'revoke', id }), { ok: true })
  assert.equal((await f.list()).clients[0].revoked, true)
  assert.deepEqual(await f.adminPost({ action: 'test', id }), { ok: true, models: [] })
  await f.request('/v1/worker/live', 401, { headers: auth(token) })
  await f.request('/api/usage', 401, { headers: auth(token) })
  await f.request('/api/limits', 401, { headers: auth(token) })
  await f.restart()
  await f.request('/v1/models', 401, { headers: auth(token) })
  await f.chat(auth(token), 401, model, true)
  await f.request('/v1/models', 401, { headers: f.master })
  assert.equal(f.calls.length, 0)
})

test('the installed Zed launcher selects an advertised model through the real router', async t => {
  const f = await fixture(t)
  await f.request('/api/acp', 200, { body: { enabled: true, 'openai-codex': 'auto', 'claude-code': 'native' } })
  const { token } = await f.adminPost({ action: 'create', scope: 'client', id: 'zed-fixture', kind: 'zed', label: 'Zed', models: [model, other] })
  const home = join(realpathSync(f.dir), 'device')
  mkdirSync(home, { mode: 0o700 })
  const env = { HOME: home, XDG_CONFIG_HOME: join(home, 'config'), PATH: '/usr/bin:/bin' }
  const installer = join(home, 'install.sh')
  const download = spawnSync('curl', ['-qfsS', '--noproxy', '*', `${f.origin}/install-client.sh`, '-o', installer], { env })
  assert.equal(download.status, 0, 'proxy must serve the standalone installer')
  const installEnv = { ...env, PATH: `${join(process.execPath, '..')}:${env.PATH}`, TMPDIR: home }
  const argsForSetup = [installer, '--client', 'zed', '--url', f.origin]
  const result = spawnSync('sh', [...argsForSetup, '--apply', '--token-stdin'], { cwd: home, env: installEnv, input: `${token}\n`, timeout: 10_000, encoding: 'utf8' })
  assert.equal(result.status, 0, `isolated setup must succeed: ${String(result.error || result.stderr).replaceAll(token, '[redacted]')}`)
  assert.ok(!result.stdout.includes(token) && !result.stderr.includes(token))
  assert.equal(spawnSync('sh', [...argsForSetup, '--test'], { cwd: home, env: installEnv, timeout: 10_000 }).status, 0)
  const { command, args } = JSON.parse(readFileSync(join(env.XDG_CONFIG_HOME, 'zed/settings.json'), 'utf8')).agent_servers.routewise
  const child = spawn(command, args, { env, timeout: 10_000 })
  const exited = once(child, 'exit')
  t.after(async () => { child.kill(); await exited })
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]()
  async function rpc(id, method, params) {
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    for (;;) {
      const line = await lines.next()
      assert.ok(!line.done, 'ACP stdout closed')
      const reply = JSON.parse(line.value)
      if (reply.id === id) {
        assert.ok(!reply.error, `ACP rejected ${method}`)
        return reply.result
      }
    }
  }
  assert.equal((await rpc(1, 'initialize', { protocolVersion: 1, clientCapabilities: {} })).protocolVersion, 1)
  const session = await rpc(2, 'session/new', { cwd: home, mcpServers: [] })
  assert.deepEqual(session.models.availableModels.map(v => v.modelId).sort(), (await f.ids(auth(token))).sort())
  await rpc(3, 'session/set_model', { sessionId: session.sessionId, modelId: model })
  const turn = await rpc(4, 'session/prompt', { sessionId: session.sessionId, prompt: [{ type: 'text', text: 'Fixture' }] })
  assert.equal(turn.stopReason, 'end_turn')
  assert.deepEqual(f.calls, ['fixture/nested'])
  child.stdin.end()
})

test('managed Auto admits long standalone history without widening direct model budgets', async t => {
  const f = await fixture(t)
  const { token } = await f.adminPost({ action: 'create', scope: 'client', id: 'long-auto', kind: 'hermes', label: 'Long Auto', models: ['auto', model] })
  const send = (requested, status) => f.request('/v1/chat/completions', status, {
    headers: auth(token), body: { model: requested, max_tokens: 64, messages: [{ role: 'user', content: 'abc '.repeat(26000) }] },
  })
  await send(model, 429)
  assert.deepEqual(f.calls, [])
  assert.equal((await send('auto', 200)).model, 'auto')
  assert.deepEqual(f.calls, ['fixture/nested'])
  const path = '/api/orchestration/scheduler'
  const limit = (auto_max_tokens, status = 200) => f.request(path, status, { method: 'PUT', body: { auto_max_tokens } })
  await limit(-1, 400)
  await limit(100000)
  assert.equal((await f.request(path, 200)).auto_max_tokens, 100000)
  await send('auto', 429)
  await limit(250000)
  await send('auto', 200)
  await send(model, 429)
  await f.restart()
  await send('auto', 200)
  assert.equal(f.calls.length, 3)
})

test('Direct Catalog off preserves scoped Auto grants and preview without advertising direct IDs', async t => {
  const f = await fixture(t)
  await f.request('/api/orchestration/catalog', 200, { method: 'PUT', body: { enabled: false, allow: [model, other] } })
  assert.ok((await f.list()).models.includes(model), 'panel can grant a concrete Auto target')
  const { token } = await f.adminPost({ action: 'create', scope: 'client', id: 'profile-key', label: 'Profile', models: ['auto', model] })
  const scoped = auth(token)
  assert.deepEqual(await f.ids(scoped), ['auto'])
  assert.deepEqual(await f.adminPost({ action: 'test', id: 'profile-key' }), { ok: true, models: ['auto'] })
  assert.equal((await f.chat(scoped, 200, 'auto')).model, 'auto')
  await f.chat(scoped, 404, model)
  assert.deepEqual(f.calls, ['fixture/nested'])
})

test('Auto and workflow execution require concrete model and every agent grant', async t => {
  const f = await fixture(t)
  const put = (path,body,status=201,headers) => f.request('/api/orchestration/'+path,status,{method:'PUT',body,headers})
  await put('agents/lead',{role:'orchestrator',model:'auto',rule:'Synthetic private rule'})
  await put('agents/worker',{role:'worker',model,rule:'Another synthetic rule'})
  await put('workflows/fixture',{nodes:{one:'lead',two:'worker'},edges:[['one','two']]})
  const { token } = await f.adminPost({action:'create',scope:'shared',label:'Workflow',models:['auto'],agents:['lead'],workflows:['fixture']})
  const scoped = auth(token)
  const {clients,agents,workflows} = await f.list()
  assert.deepEqual(agents.sort(),['lead','worker'])
  assert.deepEqual(workflows,['fixture'])
  const id = clients[0].id
  assert.deepEqual(await f.ids(scoped),[])
  await f.chat(scoped,404,'auto')
  await f.adminPost({action:'update',id,models:['auto',model]})
  const run = {workflow:'fixture',input:'synthetic work',parallelism:1}
  await put('runs/shared',run,403,scoped)
  assert.equal(f.calls.length,0)
  await f.request('/v1/chat/completions',403,{headers:scoped,body:{model,messages:[{role:'user',content:'Test'}],metadata:{agent_id:'worker'}}})
  await f.adminPost({action:'update',id,agents:['lead','worker']})
  await f.chat(scoped,200,'auto')
  const started = await put('runs/shared',run,201,scoped)
  assert.equal(started.nodes.one.rule,undefined)
  const path = '/api/orchestration/runs/shared'
  const timeout = performance.now()+7500
  let status
  do {
    status = (await f.request(path,200,{headers:scoped})).status
    if (status !== 'active') break
    await new Promise(resolve => setTimeout(resolve,25))
  } while (performance.now()<timeout)
  assert.equal(status,'complete')
  assert.deepEqual(f.calls, ['fixture/nested','fixture/nested','fixture/nested'])
  const {token:unrelated} = await f.adminPost({action:'create',scope:'client',label:'Other',models:null,agents:['lead','worker'],workflows:['fixture']})
  await f.request(path,404,{headers:auth(unrelated)})
  await f.adminPost({action:'update',id,workflows:[]})
  await f.request(path,403,{headers:scoped})
})
