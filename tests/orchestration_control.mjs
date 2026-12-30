import { managedKey } from './dashboard_fixture.mjs'
// cargo build --locked && node --test tests/orchestration_control.mjs
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import * as modules from 'node:module'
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

test('signed-in Orchestration browser flow persists edits and purges private content', { skip: !process.env.ROUTEWISE_BROWSER }, async t => {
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
    const session = page.waitForResponse(r => r.url() === origin + '/api/session' && r.request().method() === 'POST')
    await page.getByRole('button', { name: 'Sign in' }).click()
    assert.equal((await session).status(), 200)
    await expect(page.getByRole('heading', { name: 'Orchestration', exact: true })).toBeVisible({ timeout: 10000 })
  }
  await page.goto(origin + '/dashboard#/orchestration')
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible()
  await req('/api/orchestration', 401)
  await req('/api/orchestration/options', 401, { headers: bearer })
  await req('/api/orchestration/monitor', 401)
  await req('/api/orchestration/agents/helper', 401, { method: 'PUT', headers: bearer, body: {} })
  await signIn()
  const button = name => page.getByRole('button', { name, exact: true })
  await page.getByRole('link', { name: 'Manage profiles and pools in Models' }).click()
  await page.getByLabel('Enable direct catalog').uncheck()
  async function save(label) {
    const written = page.waitForResponse(r => r.url().includes('/api/orchestration/') && r.request().method() === 'PUT')
    await button(label).click()
    assert.equal((await written).ok(), true)
    await expect(page.getByRole('region', { name: /Notifications/ }).getByText('Saved', { exact: true }).last()).toBeVisible()
  }
  await save('Save catalog')
  await expect(page.getByText('Saved catalog: off')).toBeVisible()
  await page.getByLabel('Enable auto-fast', { exact: true }).check()
  await save('Save profiles')
  await page.goto(origin + '/dashboard#/orchestration')
  await page.getByRole('button', { name: 'Agents', exact: true }).click()
  await page.getByLabel('Agent ID').fill('helper')
  await page.getByLabel('Assigned model').fill('auto-fast')
  await page.getByRole('textbox', { name: 'Rule text' }).fill('synthetic-private-rule')
  await page.getByRole('button', { name: 'Save agent' }).click()
  await page.getByText(/^Rule history/).click()
  await expect(page.getByText('Version 1 · Current', { exact: true })).toBeVisible()
  await restart()
  await page.reload()
  await signIn()
  await page.getByRole('button', { name: 'Agents', exact: true }).click()
  await page.getByRole('button', { name: 'helper', exact: true }).click()
  await expect(page.getByRole('textbox', { name: 'Rule text' })).toHaveValue('synthetic-private-rule')
  await page.getByRole('textbox', { name: 'Rule text' }).fill('synthetic-private-rule-2')
  await page.getByRole('button', { name: 'Save agent' }).click()
  await page.getByText(/^Rule history/).click()
  await expect(page.getByText('Version 2 · Current', { exact: true })).toBeVisible()
  await expect(page.getByRole('combobox', { name: 'Assigned model' })).toHaveValue('auto-fast')
  await button('Scheduler').click()
  await page.getByLabel('Maximum queue length').fill('9')
  await page.getByLabel('Standalone Auto token limit').fill('250000')
  await save('Save scheduler')
  await page.reload()
  await button('Scheduler').click()
  await expect(page.getByLabel('Standalone Auto token limit')).toHaveValue('250000')
  await expect(page.getByLabel('Maximum queue length')).toHaveValue('9')
  await button('Workflows').click()
  await page.getByLabel('Workflow ID').fill('job')
  await button('Add node').click()
  await button('Add node').click()
  await button('Add dependency').click()
  await button('Save workflow').click()
  await expect(button('Start run')).toBeVisible()
  await page.goto(origin + '/dashboard#/api-keys')
  await expect(button('Create API Key')).toBeEnabled()
  await expect(page.getByText('Legacy client registrations', { exact: true })).toHaveCount(0)
  await page.goto(origin + '/dashboard#/orchestration')
  await button('Workflows').click()
  await button('job').click()
  await expect(page.getByRole('combobox', { name: 'Dependent', exact: true })).toHaveValue('node-2')
  await page.getByLabel('Run input').fill('fixture test input')
  await button('Start run').click()
  const first = page.getByRole('article', { name: 'Node node-1', exact: true })
  const second = page.getByRole('article', { name: 'Node node-2', exact: true })
  await expect(first.getByRole('heading')).toHaveText('node-1 · running', { timeout: 10000 })
  await second.getByLabel('Priority for node-2').fill('80')
  await second.getByRole('button', { name: 'Set priority' }).click()
  await second.getByText('Task details', { exact: true }).click()
  await expect(second.getByText(/Priority 80/)).toBeVisible()
  await until(() => calls.length === 1)
  calls[0].finish('first result')
  await until(() => calls.length === 2)
  assert.deepEqual(JSON.parse(calls[1].body.messages[1].content).dependencies, { 'node-1': 'first result' })
  calls[1].finish('last result')
  await expect(page.getByRole('heading', { name: 'job · complete' })).toBeVisible()
  await expect(second.locator('dd').first()).toHaveText('auto-fast')
  await expect(second.locator('dd').last()).toHaveText(calls[1].body.model)
  await expect(second.getByText(/5 tokens/)).toBeVisible()
  await expect(page.getByText(/worker · Rule v.* · Depth .* · Client/).first()).toBeAttached()
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true)
  await page.setViewportSize({ width: 1440, height: 900 })
  await page.getByRole('button', { name: email }).click()
  await page.getByRole('menuitem', { name: 'Sign out' }).click()
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible()
  await expect(page.getByRole('textbox', { name: 'Rule text' })).toHaveCount(0)
  await expect(page.getByText('last result')).toHaveCount(0)
  assert.equal(await page.evaluate(async () => (await fetch('/api/orchestration')).status), 401)
  assert.equal(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]).includes('synthetic-private-rule')), false)
  assert.deepEqual(pageErrors, [])
})

async function fixture(t, configure) {
  const dir = mkdtempSync(join(root, 'target/orchestration-test-'))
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
    child = spawn(bin, ['serve', '--port', String(port)], { env, stdio: ['ignore', 'ignore', 'pipe'] })
    let stderr = ''
    child.stderr.on('data', chunk => { stderr = (stderr + chunk).slice(-4096) })
    for (let i = 0; i < 400; ++i) {
      try { if ((await fetch(origin + '/health')).ok) return } catch {}
      if (child.exitCode !== null) break
      await new Promise(r => setTimeout(r, 30))
    }
    assert.fail(`isolated router did not start: ${stderr}`)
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
  return { origin, req, login, change, bearer, path, env, dir, restart: async signal => { await stop(signal); await start() } }
}

test('installed master grants no loopback client, progress or management access', async t => {
  const { req, bearer: headers } = await fixture(t)
  for (const path of ['/v1/models', '/v1/worker/live?session=fixture&after=0', '/api/usage', '/api/limits', '/api/limits?refresh=1', '/api/integrations/status', '/api/me', '/api/clients', '/api/swarm/runs/demo']) {
    await req(path, 401, { headers })
  }
  for (const path of ['/v1/chat/completions', '/api/settings', '/api/clients']) {
    await req(path, 401, { method: 'POST', headers, body: {} })
  }
})

async function progressFixture(t) {
  const f = await fixture(t, (cfg, env, dir) => {
    const cli = join(dir, 'claude-fixture')
    writeFileSync(cli, `#!/bin/sh
case "$1" in
  --help) printf '  auth status\n'; exit 0 ;;
  auth) printf '%s\n' '{"loggedIn":true}'; exit 0 ;;
  -p) ;;
  *) exit 1 ;;
esac
if [ "$2" = 'Reply OK' ]; then
  echo '{"type":"result","is_error":false,"result":"OK"}'
  exit 0
fi
/bin/cat >/dev/null
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Read","input":{"path":"fixture-private-arg"}}]}}'
for i in $(/usr/bin/seq 1 200); do
  [ -f "$HOME/release" ] && break
  /bin/sleep 0.1
done
[ -f "$HOME/release" ] || exit 1
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"fixture-private-result"}]}}'
printf '%s\n' '{"type":"result","result":"FINAL-OK","is_error":false}'
`, { mode: 0o700 })
    cfg.routing_mode = 'legacy'
    cfg.anthropic_direct = false
    cfg.matrix_refresh = { max_age_seconds: 0 }
    cfg.routes.subscription = [{ provider: 'anthropic', model: 'claude-test' }]
    Object.assign(cfg.claude_worker, { enabled: true, binary: cli, timeout_seconds: 30 })
    writeFileSync(join(dir, 'capability_matrix.json'), JSON.stringify({ models: cfg.routes.subscription }))
    env.ROUTEWISE_LIVE_STREAM = '1'
  })
  const session = await f.login(email)
  await f.change(session)
  const key = await managedKey(f.origin, session, { scope: 'client', id: 'progress', kind: 'hermes' })
  f.bearer = { authorization: 'Bearer ' + key }
  const release = () => writeFileSync(join(f.dir, 'release'), '')
  const clientEnv = { ...f.env, ROUTEWISE_BASE_URL: f.origin, ROUTEWISE_API_KEY: f.bearer.authorization.slice(7) }
  const complete = (stream, headers = {}, body = {}) => fetch(f.origin + '/v1/chat/completions', {
    method: 'POST', headers: { ...f.bearer, 'content-type': 'application/json', ...headers },
    body: JSON.stringify({ model: 'auto', messages: [{ role: 'user', content: 'fixture-private-prompt' }], stream, ...body }),
    signal: AbortSignal.timeout(26000),
  })
  return { ...f, release, clientEnv, complete }
}

test('Hermes polls the running completion before final and drains its own cursor', { timeout: 35000 }, async t => {
  const { clientEnv, release } = await progressFixture(t)
  const python = spawn(process.env.ROUTEWISE_PYTHON || 'python3', ['-B', join(root, 'tests/hermes_progress.py')], {
    env: { ...clientEnv, PATH: process.env.PATH, ROUTEWISE_LIVE_POLL_INTERVAL: '0.05', ROUTEWISE_LIVE_MAX_IDLE: '200' },
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  let output = '', errors = ''
  python.stdout.on('data', chunk => {
    output += chunk
    if (output.includes('progress before final')) release()
  })
  python.stderr.on('data', chunk => { errors += chunk })
  const [code] = await once(python, 'close')
  assert.equal(code, 0, errors)
  assert.match(output, /progress before final\ncursor and done verified/)
})

test('OpenCode polls before final; shared bearer, session and metadata alone grant no access', { timeout: 35000 }, async t => {
  const { clientEnv, release, complete, req, bearer } = await progressFixture(t)
  const keys = ['ROUTEWISE_BASE_URL', 'ROUTEWISE_API_KEY']
  const prior = keys.map(k => process.env[k])
  keys.forEach(k => { process.env[k] = clientEnv[k] })
  // Only the legacy switching plugin's SDK loader is stubbed, never the polling or HTTP transport.
  function resolve(specifier, context, next) {
    if (specifier === '@opencode/plugin' && context.parentURL?.endsWith('/integrations/opencode/index.js')) {
      return { shortCircuit: true, url: 'data:text/javascript,export const Plugin={define:x=>x}' }
    }
    return next(specifier, context)
  }
  const hooks = modules.registerHooks?.({ resolve })
  if (!hooks) modules.register('data:text/javascript,' + encodeURIComponent(`export ${resolve.toString()}`))
  const adapters = await import('../integrations/opencode/index.js').finally(() => {
    hooks?.deregister()
    keys.forEach((k, i) => { if (prior[i] === undefined) delete process.env[k]; else process.env[k] = prior[i] })
  })
  const scope = adapters.createProgressScope('same+fixture&session')
  const other = adapters.createProgressScope('same+fixture&session')
  const secret = scope.headers['X-Routewise-Progress']
  const route = '/v1/worker/live?' + new URLSearchParams({ session: scope.headers['X-Routewise-Session'], after: 0 })
  assert.deepEqual(await adapters.fetchLiveEvents(scope), { events: [], done: false, nextAfter: 0 })
  let final = false
  const response = complete(false, scope.headers).then(res => { final = true; return res })
  const seen = []
  const polling = adapters.pollLiveEventsLoop(scope, event => seen.push(event), { interval: 50, maxIdle: 200 })
  try {
    await until(() => seen.some(e => e.detail.calls.includes('Read')))
    assert.equal(final, false)
    const cursor = seen.at(-1).seq
    assert.deepEqual(await adapters.fetchLiveEvents(scope, cursor), { events: [], done: false, nextAfter: cursor })
    const offset = await adapters.fetchLiveEvents(scope, 1)
    assert.deepEqual(offset, { events: [], done: false, nextAfter: 1 })
    await req(route, 404, { headers: bearer })
    await req(route, 404, { headers: { ...bearer, 'x-routewise-progress': other.headers['X-Routewise-Progress'] } })
    await req(route.replace(/session=[^&]+/, 'session=other'), 404, { headers: { ...bearer, 'x-routewise-progress': secret } })
    await req(route, 401, { headers: { 'x-routewise-progress': secret } })
    await req(route, 401, { headers: { authorization: 'Bearer unrecognized-fixture', 'x-routewise-progress': secret } })
    assert.equal((await complete(false, scope.headers)).status, 409)
    assert.equal((await complete(false, { 'X-Routewise-Session': scope.headers['X-Routewise-Session'] }, {
      messages: [], metadata: { progress: other.headers['X-Routewise-Progress'] },
    })).status, 400)
    await req(route, 404, { headers: { ...bearer, 'x-routewise-progress': other.headers['X-Routewise-Progress'] } })
  } finally { release() }
  const res = await response
  assert.equal(res.status, 200)
  const answer = await res.json()
  assert.equal(answer.model, 'auto')
  assert.equal(answer.choices[0].message.content, 'FINAL-OK')
  await polling
  assert.deepEqual(seen.map(e => e.detail.calls), [['Read'], []])
  assert.deepEqual(seen[1].detail.finished, [{ name: 'Read', failed: false }])
  const serialized = JSON.stringify(seen)
  for (const value of [secret, clientEnv.ROUTEWISE_API_KEY, 'fixture-private', 'FINAL-OK', '"turn"']) assert.ok(!serialized.includes(value))
  assert.deepEqual(await adapters.fetchLiveEvents(scope, seen[1].seq), { events: [], done: true, nextAfter: seen[1].seq })
})

test('separate SSE worker request has progress before a single final, stop and DONE', { timeout: 35000 }, async t => {
  const { release, complete } = await progressFixture(t)
  const response = await complete(true)
  assert.equal(response.status, 200)
  assert.match(response.headers.get('content-type'), /text\/event-stream/)
  let text = ''
  const decoder = new TextDecoder()
  for await (const chunk of response.body) {
    text += decoder.decode(chunk, { stream: true })
    if (text.includes('▸ Read')) {
      if (!text.includes('finished')) {
        assert.ok(!text.includes('FINAL-OK'))
        release()
      }
    }
  }
  const data = text.split('\n').filter(line => line.startsWith('data: ')).map(line => line.slice(6))
  assert.equal(data.at(-1), '[DONE]')
  assert.equal(data.filter(line => line === '[DONE]').length, 1)
  const chunks = data.slice(0, -1).map(line => JSON.parse(line).choices[0])
  const progressIndex = chunks.findIndex(c => c.delta.reasoning_content?.includes('▸ Read'))
  const finalIndex = chunks.findIndex(c => c.delta.content === 'FINAL-OK')
  assert.ok(progressIndex >= 0 && progressIndex < finalIndex)
  assert.deepEqual(chunks.map(c => c.delta.content).filter(Boolean), ['FINAL-OK'])
  assert.deepEqual(chunks.map(c => c.finish_reason).filter(Boolean), ['stop'])
  assert.doesNotMatch(text, /fixture-private|tool_calls/)
})

test('canonical Orchestration and legacy routes share access policy and persisted records', async t => {
  const { req, login, change, bearer, path, restart } = await fixture(t)
  const prefixes = ['/api/swarm', '/api/orchestration']
  const paths = ['', '/options', '/monitor', '/catalog', '/profiles', '/scheduler', '/agents', '/clients', '/orchestrations', '/runs']
  for (const prefix of prefixes) {
    for (const tail of paths) {
      await req(prefix + tail, 401)
      await req(prefix + tail, 401, { headers: bearer })
    }
  }
  let headers = await login(email)
  for (const prefix of prefixes) await req(prefix + '/options', 403, { headers })
  await change(headers)
  const agent = { role: 'worker', model: 'auto', rule: 'Synthetic owner-only rule' }
  for (const prefix of prefixes) {
    await req(prefix + '/agents/probe', 403, { method: 'PUT', headers, body: agent, sameOrigin: false })
    await req(prefix + '/monitor', 403, { headers: { ...headers, origin: 'https://foreign.example.test' } })
  }
  await req('/api/swarm/agents/probe', 201, { method: 'PUT', headers, body: agent })
  const blockedRemoval = await req('/api/users', 409, { method: 'POST', headers, body: { action: 'remove', email } })
  assert.equal(blockedRemoval.data.error.message, "Delete the account's Orchestration records before removing it")
  await req('/api/orchestration/agents/probe', 200, { method: 'PUT', headers, body: { ...agent, rule: 'Revised owner-only rule' } })
  const write = (path, body, status = 201) => req(path, status, { method: 'PUT', headers, body })
  await write('/api/swarm/orchestrations/swarm', { nodes: { swarm: 'probe' }, edges: [] })
  await write('/api/swarm/clients/swarm', { enabled: true, orchestrations: ['swarm'] })
  await write('/api/swarm/scheduler', { swarm: { max_depth: 3 } }, 200)
  const legacyRun = await write('/api/swarm/runs/same', { orchestration: 'swarm', input: 'synthetic' })
  const canonicalRun = await write('/api/orchestration/runs/same', { workflow: 'swarm', input: 'synthetic' }, 200)
  assert.equal(canonicalRun.data.orchestration_id, legacyRun.data.swarm_id)
  assert.equal(canonicalRun.data.request.workflow, 'swarm')
  assert.equal(canonicalRun.data.request.orchestration, undefined)
  await write('/api/orchestration/runs/same', { workflow: 'swarm', orchestration: 'different', input: 'synthetic' }, 400)
  for (const tail of paths) {
    const legacy = await req('/api/swarm' + tail, 200, { headers })
    const canonical = await req('/api/orchestration' + (tail === '/orchestrations' ? '/workflows' : tail), 200, { headers })
    if (!tail) {
      assert.deepEqual(canonical.data.workflows, legacy.data.orchestrations)
      assert.equal(canonical.data.orchestrations, undefined)
    } else if (tail === '/clients') {
      assert.deepEqual(canonical.data.swarm.workflows, legacy.data.swarm.orchestrations)
    } else if (tail === '/scheduler') {
      assert.deepEqual(canonical.data.orchestration, legacy.data.swarm)
    } else if (!['/monitor', '/runs'].includes(tail)) assert.deepEqual(canonical.data, legacy.data, tail)
  }
  await req('/api/users', 200, { method: 'POST', headers, body: { action: 'add', email: other, password } })
  const foreign = await login(other)
  await change(foreign)
  for (const prefix of prefixes) await req(prefix + '/agents/probe', 404, { headers: foreign })
  const saved = JSON.parse(readFileSync(path, 'utf8'))
  assert.equal(saved.swarm, undefined)
  assert.equal(saved.orchestration.agents.probe.rules.length, 2)
  await restart()
  headers = await login(email, changed)
  const restored = await req('/api/orchestration/agents/probe', 200, { headers })
  assert.deepEqual(restored.data, saved.orchestration.agents.probe)
  const restoredRun = await req('/api/orchestration/runs/same', 200, { headers })
  assert.equal(restoredRun.data.orchestration_id, canonicalRun.data.orchestration_id)
  await req('/api/orchestration/clients/swarm', 200, { method: 'DELETE', headers })
  await req('/api/swarm/orchestrations/swarm', 200, { method: 'DELETE', headers })
  await req('/api/orchestration/agents/probe', 200, { method: 'DELETE', headers })
  await req('/api/swarm/agents/probe', 404, { headers })
  await req('/api/logout', 200, { method: 'POST', headers, body: {} })
  for (const prefix of prefixes) await req(prefix + '/monitor', 401, { headers })
})

test('session boundary, origin, legacy denial, and revocation', async t => {
  const { origin, req, login, change, bearer } = await fixture(t)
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
  const key = await managedKey(origin, session, { scope: 'client', id: 'status', kind: 'hermes' })
  const managed = { authorization: 'Bearer ' + key }
  await req('/api/usage', 200, { headers: managed })
  await req('/api/limits', 200, { headers: managed })
  await req('/api/limits?refresh=1', 401, { headers: managed })
  await req('/api/integrations/status', 401, { headers: managed })
  await req('/v1/chat/completions', 401, { method: 'POST', body: {}, headers: session })
  await req('/v1/chat/completions', 400, { method: 'POST', body: {}, headers: managed })
  await req('/api/swarm', 200, { headers: session })
  await req('/api/worker/live?session=fixture', 200, { headers: session })
  await req('/v1/worker/live?session=fixture&after=0', 401, { headers: session })
  await req('/v1/worker/live?session=fixture&after=0', 401)
  await req('/v1/worker/live?session=fixture&after=0', 404, { headers: managed })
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

test('only the administrator can persist named profile pools', async t => {
  const { req, login, change, bearer, path, restart } = await fixture(t)
  let headers = await login(email)
  await change(headers)
  const profiles = {
    'auto-fast': { enabled: true, active_pool: 'focus', pools: {
      focus: { name: 'Private fixture pool', models: ['openrouter/vendor/model:free'] },
    } },
    'auto-quality': { enabled: true },
  }
  const route = '/api/swarm/profiles'
  const put = (headers, status) => req(route, status, { method: 'PUT', headers, body: profiles })
  await put(bearer, 401)
  await put(headers, 200)
  await req('/api/users', 200, { method: 'POST', headers, body: { action: 'add', email: other, password } })
  const foreign = await login(other)
  await change(foreign)
  await put(foreign, 403)
  await req('/api/activity/flow', 403, { headers: foreign })
  for (const invalid of [
    { active_pool: 'absent' }, { active_pool: null }, { active_pool: 'default' },
    { active_pool: undefined, pools: { default: profiles['auto-fast'].pools.focus } },
    ...[
      { name: ' ', models: ['openai-api/a'] }, { name: 'a'.repeat(121), models: ['openai-api/a'] },
      { name: 'Empty', models: [] }, { name: 'Broken', models: ['auto'] },
      { name: 'Duplicate', models: ['openai-api/a', 'openai-api/a'] },
      { name: 'Unknown field', models: ['openai-api/a'], private: true },
    ].map(focus => ({ pools: { focus } })),
    ...['bad slug', 'ç', 'a'.repeat(49)].map(id => ({ active_pool: id, pools: { [id]: profiles['auto-fast'].pools.focus } })),
    { pools: Object.fromEntries(Array.from({ length: 33 }, (_, i) => [`p${i}`, profiles['auto-fast'].pools.focus])) },
    { pools: { focus: { name: 'Too many', models: Array.from({ length: 2049 }, (_, i) => `openai-api/m${i}`) } } },
  ]) await req(route, 400, { method: 'PUT', headers, body: { ...profiles, 'auto-fast': { ...profiles['auto-fast'], ...invalid } } })
  assert.deepEqual(JSON.parse(readFileSync(path, 'utf8')).orchestration.profiles, profiles)
  assert.equal((await req('/api/config', 200, { headers })).data.config?.swarm, undefined)
  for (const path of ['/api/stats', '/api/activity/summary', '/api/limits']) {
    assert.doesNotMatch(JSON.stringify((await req(path, 200)).data), /Private fixture pool|vendor\/model:free/)
  }
  await restart()
  headers = await login(email, changed)
  assert.deepEqual((await req(route, 200, { headers })).data, profiles)
})

async function dagUpstream(t) {
  const calls = []
  const server = upstream(async (req, res) => {
    let text = ''
    for await (const chunk of req) text += chunk
    const body = JSON.parse(text)
    calls.push({ body, fail() { res.writeHead(429).end('{}') }, finish(content) {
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
  const {origin,req,login,change,bearer,restart} = await fixture(t, configure)
  let headers = await login(email); await change(headers)
  const put = async (p,body,status=200) => (await req('/api/swarm/'+p,status,{headers,body,method:'PUT'})).data
  const get = async (p='runs/demo') => (await req('/api/swarm/'+p,200,{headers})).data
  for (const id of ['a','b']) await put('agents/'+id,{role:'worker',model:'openai-api/'+id,rule:'private-'+id},201)
  await put('orchestrations/job',{nodes:{left:'a',right:'b',join:'b'},edges:[['left','join'],['right','join']]},201)
  const start = {orchestration:'job',input:'task',parallelism:2}
  const discovery = { authorization: 'Bearer ' + await managedKey(origin, headers) }
  return {put,get,req,bearer,discovery,start,calls,reboot:async signal=>{await restart(signal);headers=await login(email,changed)}}
}
async function until(predicate) {
  for (let i=0;i<200;i++) {
    if (await predicate()) return
    await new Promise(resolve=>setTimeout(resolve,25))
  }
  assert.fail('DAG transition timed out')
}
test('live flow keeps concurrent DAG attempts separate without leaking input', async t => {
  const {put,req,bearer,start,calls,get} = await dag(t)
  const path='/api/activity/flow'
  await req(path,401)
  await req(path,401,{headers:bearer})
  await put('orchestrations/job',{nodes:{left:'a',right:'b'},edges:[]})
  await put('runs/demo',{...start,input:'private-request'},201)
  await until(()=>calls.length===2)
  const flow=()=>get('../activity/flow')
  const rows=await flow()
  assert.equal(rows.length,2)
  assert.equal(new Set(rows.map(r=>r.id)).size,2)
  assert.deepEqual(rows.map(r=>r.selected).sort(),['a','b'])
  for (const r of rows) {
    assert.equal(r.status,'running')
    assert.equal(r.provider,'openai-api')
    assert.equal(r.actual,null)
    assert.deepEqual(r.events.map(e=>[e.kind,e.status]), [
      ['received', 'routing'], ['selected', 'running'], ['attempt', 'running'],
    ])
    assert.equal(r.events.at(-1).model,r.selected)
    assert.match(r.events[1].reason, /eligible direct route/)
    assert.equal(r.events[0].at,r.started)
    assert.equal(r.finished,undefined)
  }
  assert.doesNotMatch(JSON.stringify(rows), /private-/)
  const first=rows[1], second=rows[0]
  const finish=r=>calls.find(c=>c.body.model===r.selected).finish('private-response')
  finish(second)
  await until(async()=>(await flow()).find(r=>r.id===second.id)?.finished)
  const middle=await flow()
  assert.equal(middle[0].id,first.id,'active request precedes completed history')
  assert.equal(middle.find(r=>r.id===first.id).status,'running')
  assert.equal(middle.find(r=>r.id===second.id).actual,second.selected)
  finish(first)
  await until(async()=>(await get()).status==='complete')
  await until(async()=>(await flow()).every(r=>r.finished))
  const finished=await flow()
  for (const r of rows) {
    const end=finished.find(v=>v.id===r.id)
    assert.equal(end.status,'complete')
    assert.equal(end.actual,r.selected)
    assert.deepEqual(end.events.map(e=>[e.kind,e.status]), [
      ['received','routing'], ['selected','running'], ['attempt','running'],
      ['attempt','complete'], ['terminal','complete'],
    ])
    assert.equal(end.events.at(-1).at,end.finished)
    assert.ok(end.events.every((e,i) => Number.isFinite(e.at) && (!i || e.at >= end.events[i-1].at)))
    assert.ok(end.events.at(-1).at > r.events.at(-1).at,'terminal stamped after the gated attempt')
  }
  assert.doesNotMatch(JSON.stringify(finished), /private-/)
})

test('custom profiles require a pool, support discovery and protect assigned agents', async t => {
  const {put,req,bearer,discovery,calls,start,get} = await dag(t)
  const model = 'auto-team'
  const profile = { enabled:true, strategy:'auto-fast', active_pool:'mix', pools:{mix:{name:'Mix',models:['openai-api/b']}} }
  for (const bad of [{strategy:model},{active_pool:undefined},{strategy:undefined}]) {
    await put('profiles',{[model]:{...profile,...bad}},400)
  }
  await put('profiles',{[model]:profile})
  assert.ok((await req('/v1/models',200,{headers:discovery})).data.data.some(m=>m.id===model))
  await put('agents/team',{role:'worker',model,rule:'Test team'},201)
  await put('profiles',{},400)
  await put('orchestrations/job',{nodes:{only:'team'},edges:[]})
  await put('runs/demo',start,201)
  await until(()=>calls.length===1)
  assert.equal(calls[0].body.model,'b')
  calls[0].finish('done')
  await until(async()=>(await get()).status==='complete')
})

test('DAG profile failures never fall back outside the active pool', async t => {
  const { put, get, start, calls } = await dag(t)
  const model = 'auto-fast'
  const pools = { preferred: { name: 'Private DAG pool', models: ['openai-api/b'] } }
  await put('profiles', { [model]: { enabled: true, pools, active_pool: 'preferred' } })
  await put('agents/profile', { role: 'worker', model, rule: 'Private DAG rule' }, 201)
  await put('orchestrations/job', { nodes: { only: 'profile' }, edges: [] })
  await put('runs/demo', start, 201)
  await until(() => calls.length === 1)
  assert.equal(calls[0].body.model, 'b')
  calls[0].fail()
  await until(async () => (await get()).status === 'failed')
  assert.deepEqual(calls.map(c => c.body.model), ['b'])

  await put('catalog', { allow: ['openai-api/a', 'openai-api/b'], deny: ['openai-api/b'] })
  await put('runs/empty', start, 201)
  await until(async () => (await get('runs/empty')).status === 'failed')
  const node = (await get('runs/empty')).nodes.only
  assert.equal(node.error, 'No eligible models in active profile pool')
  assert.equal(node.event_id, null)
  assert.equal(calls.length, 1)
})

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
  await until(async()=> (await get('../activity/flow')).find(r=>r.agent==='third')?.finished)
  const stopped = (await get('../activity/flow')).find(r=>r.agent==='third')
  assert.deepEqual([stopped.events.at(-1).kind,stopped.events.at(-1).status],['terminal','stopped'])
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
