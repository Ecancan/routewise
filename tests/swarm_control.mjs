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

import { createServer as upstream } from 'node:http'

test('signed-in Swarm browser flow persists edits and purges private content', { skip: !process.env.ROUTEWISE_BROWSER }, async t => {
  const { chromium, expect } = await import('../dashboard/node_modules/@playwright/test/index.mjs')
  const { calls, configure } = await dagUpstream(t)
  const { origin, login, change, req, bearer, restart } = await fixture(t, configure)
  await change(await login(email))
  const browser = await chromium.launch({ executablePath: process.env.ROUTEWISE_BROWSER })
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 375, height: 812 } })
  const pageErrors = []
  page.on('pageerror', err => pageErrors.push(err.message))
  const signIn = async () => {
    await page.getByLabel('E-mail').fill(email)
    await page.getByLabel('Password', { exact: true }).fill(changed)
    await page.getByRole('button', { name: 'Sign in' }).click()
    await expect(page.getByRole('heading', { name: 'Swarm', exact: true })).toBeVisible({ timeout: 10000 })
  }
  await page.goto(origin + '/dashboard#/swarm')
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible()
  await req('/api/swarm', 401)
  await req('/api/swarm/options', 401, { headers: bearer })
  await req('/api/swarm/monitor', 401)
  await req('/api/swarm/agents/helper', 401, { method: 'PUT', headers: bearer, body: {} })
  await signIn()
  const button = name => page.getByRole('button', { name, exact: true })
  await page.getByLabel('Enable direct catalog').check()
  await button('Save catalog').click()
  await expect(page.getByRole('status')).toHaveText('Saved')
  await page.getByLabel('auto-fast', { exact: true }).check()
  await button('Save profiles').click()
  await expect(page.getByRole('status')).toHaveText('Saved')
  await page.getByRole('button', { name: 'Agents', exact: true }).click()
  await page.getByLabel('Agent ID').fill('helper')
  await page.getByLabel('Requested model').fill('auto-fast')
  await page.getByLabel('Rule text').fill('synthetic-private-rule')
  await page.getByRole('button', { name: 'Save agent' }).click()
  await expect(page.getByText('Version 1', { exact: true })).toBeVisible()
  await restart()
  await page.reload()
  await signIn()
  await page.getByRole('button', { name: 'Agents', exact: true }).click()
  await page.getByRole('button', { name: 'helper', exact: true }).click()
  await expect(page.getByLabel('Rule text')).toHaveValue('synthetic-private-rule')
  await page.getByLabel('Rule text').fill('synthetic-private-rule-2')
  await page.getByRole('button', { name: 'Save agent' }).click()
  await expect(page.getByText('Version 2', { exact: true })).toBeVisible()
  await button('Models').click()
  await expect(page.getByText('helper (worker)', { exact: true })).toBeVisible()
  await button('Scheduler').click()
  await page.getByLabel('Maximum queue length').fill('9')
  await button('Save scheduler').click()
  await expect(page.getByRole('status')).toHaveText('Saved')
  await button('Orchestrations').click()
  await page.getByLabel('Orchestration ID').fill('job')
  await button('Add node').click()
  await button('Add node').click()
  await button('Add dependency').click()
  await button('Save orchestration').click()
  await expect(button('Start run')).toBeVisible()
  await button('Clients').click()
  await page.getByLabel('Client ID').fill('fixture-runner')
  await page.getByLabel('Client integration').selectOption('opencode')
  await page.getByLabel('Client enabled').check()
  await page.getByLabel('helper', { exact: true }).check()
  await page.getByLabel('job', { exact: true }).check()
  await button('Save client').click()
  await expect(page.getByRole('status')).toHaveText('Saved')
  await page.reload()
  await button('Clients').click()
  await button('fixture-runner').click()
  await expect(page.getByLabel('Client integration')).toHaveValue('opencode')
  await expect(page.getByText('node integrations/swarm/client.mjs sync opencode', { exact: true })).toBeVisible()
  await button('Orchestrations').click()
  await button('job').click()
  await expect(page.getByRole('combobox', { name: 'Dependent', exact: true })).toHaveValue('node-2')
  await page.getByLabel('Run input').fill('fixture test input')
  await button('Start run').click()
  const first = page.getByRole('article', { name: 'Node node-1', exact: true })
  const second = page.getByRole('article', { name: 'Node node-2', exact: true })
  await expect(first.getByRole('heading')).toHaveText('node-1 · running', { timeout: 10000 })
  await second.getByLabel('Priority for node-2').fill('80')
  await second.getByRole('button', { name: 'Set priority' }).click()
  await expect(second.getByText(/Priority 80/)).toBeVisible()
  await until(() => calls.length === 1)
  calls[0].finish('first result')
  await until(() => calls.length === 2)
  assert.deepEqual(JSON.parse(calls[1].body.messages[1].content).dependencies, { 'node-1': 'first result' })
  calls[1].finish('last result')
  await expect(page.getByRole('heading', { name: 'job · complete' })).toBeVisible()
  await expect(second.getByText(/Requested: auto-fast · Actual: .+/)).toBeVisible()
  await expect(second.getByText(/5 tokens/)).toBeVisible()
  await expect(page.getByText(/Requested: auto-fast · worker/).first()).toBeAttached()
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true)
  await page.setViewportSize({ width: 1440, height: 900 })
  await page.getByRole('button', { name: email }).click()
  await page.getByRole('menuitem', { name: 'Sign out' }).click()
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible()
  await expect(page.getByLabel('Rule text')).toHaveCount(0)
  await expect(page.getByText('last result')).toHaveCount(0)
  assert.equal(await page.evaluate(async () => (await fetch('/api/swarm')).status), 401)
  assert.equal(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]).includes('synthetic-private-rule')), false)
  assert.deepEqual(pageErrors, [])
})

async function fixture(t, configure) {
  const dir = mkdtempSync(join(root, 'target/swarm-test-'))
  let child
  async function stop(signal = 'SIGTERM') {
    if (child?.exitCode === null && child.signalCode === null) {
      const done = once(child, 'exit'); child.kill(signal); await done
    }
  }
  t.after(async () => { await stop(); rmSync(dir, { recursive: true, force: true }) })
  const path = join(dir, 'routes.json')
  const cfg = JSON.parse(readFileSync(join(root, 'data/routes.example.json')))
  writeFileSync(path, JSON.stringify(cfg))
  const env = { HOME: dir, XDG_CONFIG_HOME: dir, HERMES_HOME: dir, ROUTEWISE_ROOT: root,
    ROUTEWISE_VAR_DIR: dir, ROUTEWISE_CONFIG: path, PATH: join(dir, 'empty'),
    ROUTEWISE_DASHBOARD_EMAIL: email, ROUTEWISE_DASHBOARD_PASSWORD: password }
  if (configure) {
    configure(cfg, env, dir)
    writeFileSync(path, JSON.stringify(cfg))
  }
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
  return { origin, req, login, change, bearer, path, restart: async signal => { await stop(signal); await start() } }
}

test('session boundary, origin, legacy denial, and revocation', async t => {
  const { req, login, change, bearer } = await fixture(t)
  for (const path of ['/api/swarm', '/api/swarm/agents', '/api/config?x=1', '/api/worker/live?session=fixture', '/api/activity?limit=1', '/api/evolution']) {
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
  await req('/api/worker/live?session=fixture', 200, { headers: session })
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
  await req('/api/swarm/clients/runner', 401, { method: 'PUT', body: { integration: 'claude', enabled: true } })
  const client = { integration: 'codex', enabled: true, agents: ['worker'], orchestrations: ['build'] }
  await write('/api/swarm/clients/runner', client, 201)
  const before = readFileSync(path, 'utf8')
  await write('/api/swarm/clients/runner', { ...client, integration: 'unknown' }, 400)
  await write('/api/swarm/clients/runner', { ...client, api_key: 'fake-not-a-credential' }, 400)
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
  await write('/api/swarm/runs/private',{orchestration:'build',input:'owner only'},201)
  await req('/api/swarm/runs/private',404,{headers:foreign})
  await req('/api/swarm/runs/private/cancel',404,{method:'PUT',headers:foreign,body:{}})
  assert.deepEqual((await req('/api/swarm/runs',200,{headers:foreign})).data,[])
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
  assert.equal(saved.clients.runner.integration, 'codex')
  for (const name of ['clients/runner', 'orchestrations/build', 'agents/worker', 'scheduler', 'profiles', 'catalog']) {
    await req('/api/swarm/' + name, 200, { method: 'DELETE', headers })
  }
  assert.deepEqual((await req('/api/swarm', 200, { headers })).data,
    { catalog: {}, profiles: {}, agents: {}, orchestrations: {}, scheduler: {}, clients: {} })
})

async function dagUpstream(t) {
  const calls = []
  const server = upstream(async (req, res) => {
    let text = ''
    for await (const chunk of req) text += chunk
    const body = JSON.parse(text)
    calls.push({ body, finish(content) {
      res.setHeader('Content-Type', 'application/json')
      res.end(JSON.stringify({ model: body.model, choices: [{message: {role:'assistant', content}, finish_reason:'stop'}], usage:{prompt_tokens:2,completion_tokens:3} }))
    } })
  })
  server.listen(0,'127.0.0.1'); await once(server,'listening')
  t.after(() => { server.closeAllConnections(); server.close() })
  return { calls, configure: (cfg,env,dir) => {
    env.ROUTEWISE_OPENAI_API_KEY = 'fixture'
    env.ROUTEWISE_OPENAI_BASE_URL = `http://127.0.0.1:${server.address().port}/v1`
    cfg.matrix_refresh = { max_age_seconds: 0 }
    cfg.fallback_free_only = false
    cfg.swarm = {catalog:{allow:['openai-api/a','openai-api/b']}}
    writeFileSync(join(dir,'capability_matrix.json'),JSON.stringify({models:['a','b'].map(model=>({provider:'openai-api',model,max_usd_per_m:1,quota_cost:1}))}))
  } }
}

async function dag(t) {
  const { calls, configure } = await dagUpstream(t)
  const {req,login,change,bearer,restart} = await fixture(t, configure)
  let headers = await login(email); await change(headers)
  const put = async (p,body,status=200) => (await req('/api/swarm/'+p,status,{headers,body,method:'PUT'})).data
  const get = async (p='runs/demo') => (await req('/api/swarm/'+p,200,{headers})).data
  for (const id of ['a','b']) await put('agents/'+id,{role:'worker',model:'openai-api/'+id,rule:'private-'+id},201)
  await put('orchestrations/job',{nodes:{left:'a',right:'b',join:'b'},edges:[['left','join'],['right','join']]},201)
  const start = {orchestration:'job',input:'task',parallelism:2}
  return {put,get,req,bearer,start,calls,reboot:async signal=>{await restart(signal);headers=await login(email,changed)}}
}
async function until(predicate) {
  for (let i=0;i<200;i++) {
    if (await predicate()) return
    await new Promise(resolve=>setTimeout(resolve,25))
  }
  assert.fail('DAG transition timed out')
}
test('DAG runs real isolated children, pins rules and aggregates only terminal outputs', async t => {
  const {put,get,req,bearer,start,calls,reboot} = await dag(t)
  await req('/api/swarm/runs',401,{headers:bearer})
  await req('/api/swarm/runs/demo',401,{method:'PUT',headers:bearer,body:start})
  await put('runs/demo',start,201)
  await put('runs/demo',start)
  await put('runs/demo',{...start,input:'different'},409)
  await until(()=>calls.length===2)
  for (const {body} of calls) {
    assert.equal(body.messages[0].content,'private-'+body.model)
    assert.equal(body.tools,undefined)
    assert.equal(body.metadata,undefined)
  }
  await put('agents/b',{role:'worker',model:'openai-api/b',rule:'new'})
  for (const c of calls.slice()) c.finish('result-'+c.body.model)
  await until(()=>calls.length===3)
  assert.equal(calls[2].body.messages[0].content,'private-b')
  assert.deepEqual(JSON.parse(calls[2].body.messages[1].content).dependencies,{left:'result-a',right:'result-b'})
  calls[2].finish('done')
  await until(async()=>(await get()).status==='complete')
  await reboot()
  const run=await get()
  assert.deepEqual(run.result,{join:'done'})
  assert.equal(run.nodes.join.rule_version,1)
  assert.equal(new Set(Object.values(run.nodes).map(n=>n.event_id)).size,3)
  const rows=(await get('monitor')).runs.filter(r=>r.swarm_id===run.swarm_id)
  assert.equal(rows.length,3)
  assert.equal(rows.find(r=>r.agent_id==='join').parent_event_id,run.nodes.left.event_id)
  assert.equal(calls.length,3)
})

test('DAG controls serialize with claim, cancel and restart without replay', async t => {
  const {put,get,start,calls,reboot} = await dag(t)
  const body={...start,parallelism:1}
  await put('orchestrations/job',{nodes:{first:'a',second:'b',third:'b'},edges:[]})
  await put('runs/demo',{...body,command:'not supported'},400)
  await put('runs/demo',{...body,metadata:{priority:10}},400)
  await put('runs/demo',{...body,parallelism:9},400)
  await put('runs/demo',body,201)
  await until(()=>calls.length===1)
  await put('runs/demo/priority',{node:'first',priority:5},409)
  await put('runs/demo/priority',{node:'third',priority:5})
  await put('runs/demo/reassign',{node:'third',agent_id:'missing'},404)
  await put('runs/demo/reassign',{node:'third',agent_id:'a'})
  assert.equal(calls.length,1)
  calls[0].finish('ok')
  await until(()=>calls.length===2)
  assert.equal(JSON.parse(calls[1].body.messages[1].content).node,'third')
  assert.equal(calls[1].body.model,'a')
  await put('runs/demo/cancel',{})
  calls[1].finish('too late')
  await put('runs/demo/cancel',{})
  await put('runs/interrupted',body,201)
  await until(()=>calls.length===3)
  await reboot('SIGKILL')
  const run=await put('runs/interrupted',body)
  assert.equal(run.status,'interrupted')
  assert.equal(run.nodes.first.status,'interrupted')
  assert.equal((await get()).status,'cancelled')
  assert.equal((await get()).nodes.third.output,undefined)
  await put('runs/interrupted/reassign',{node:'third',agent_id:'b'},409)
  await put('runs/covered',{...body,subscription_only:true},201)
  await until(async()=>(await get('runs/covered')).status==='failed')
  await put('agents/review',{role:'reviewer',model:'openai-api/a',rule:'review'},201)
  await put('orchestrations/job',{nodes:{first:'a',check:'review'},edges:[['first','check']]})
  await put('runs/review',body,201)
  await until(()=>calls.length===4)
  calls[3].finish('work')
  await until(async()=>(await get('runs/review')).status==='failed')
  assert.equal((await get('runs/review')).nodes.check.status,'failed')
  assert.equal(calls.length,4)
})
