// cargo build --locked && node --test tests/worker_failover.mjs
// No client tools: the worker can mutate state even if no tool menu was sent.
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import http from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { managedKey, dashboardEnv, dashboardSession, waitForRoutewise } from './dashboard_fixture.mjs'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const bin = process.env.ROUTEWISE_BIN || join(root, 'target/debug/routewise')
const worker = `#!/bin/sh
case "$1" in
  --help) echo '  auth status'; exit 0 ;;
  auth) echo '{"loggedIn":true}'; exit 0 ;;
  -p) ;;
  *) exit 1 ;;
esac
if [ "$2" = 'Reply OK' ]; then
  echo probe >> "$HOME/probes"
  echo '{"type":"result","result":"OK","is_error":false}'
  exit 0
fi
/bin/cat >/dev/null
echo start >> "$HOME/starts"
[ "$CUT" = silent ] || echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Write","input":{}}]}}'
echo worker >> "$HOME/effects"
[ "$CUT" = silent ] && exit 42
echo '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"ok"}]}}'
case "$CUT" in
  success)
    if [ "$REPORT_MODEL" = yes ]; then
      echo '{"type":"result","result":"done","is_error":false,"modelUsage":{"claude-observed":{}}}'
    else
      echo '{"type":"result","result":"done","is_error":false}'
    fi
    exit 0 ;;
  # Exercise RunError::Timeout after EOF; open pipes can block run_live's reader joins.
  timeout) exec /bin/sleep 60 >/dev/null 2>&1 ;;
  quota) echo '{"type":"result","result":"usage limit","is_error":true}' ;;
esac
exit 42
`

async function listen(server) {
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  return server.address().port
}

async function exercise(t, mode, stream, cut) {
  const home = mkdtempSync(join(tmpdir(), 'rw-worker-'))
  t.after(() => rmSync(home, { recursive: true, force: true }))
  const file = name => join(home, name)
  for (const name of ['bin', 'var', 'xdg']) mkdirSync(file(name))
  for (const name of ['effects', 'starts', 'probes']) writeFileSync(file(name), '')
  const cli = file('bin/claude')
  writeFileSync(cli, cut === 'spawn' ? '#!/nonexistent/rw-interpreter\n' : worker, { mode: 0o700 })
  const calls = []
  const mock = http.createServer(async (req, res) => {
    if (req.method === 'GET' && req.url === '/health') {
      res.writeHead(204).end()
      return
    }
    let raw = ''
    for await (const chunk of req) raw += chunk
    calls.push(JSON.parse(raw).model)
    res.setHeader('content-type', 'application/json')
    res.end(JSON.stringify({ id: 'mock', model: 'gpt-test', created: 1, object: 'chat.completion',
      choices: [{ index: 0, message: { role: 'assistant', content: 'alternate' }, finish_reason: 'stop' }] }))
  })
  const upstream = await listen(mock)
  t.after(() => mock.close())
  const health = await fetch(`http://127.0.0.1:${upstream}/health`, {
    headers: { connection: 'close' }, signal: AbortSignal.timeout(5000),
  })
  assert.equal(health.status, 204, 'upstream fixture must be ready before starting Routewise')
  const cfg = JSON.parse(readFileSync(join(root, 'data/routes.example.json')))
  cfg.routing_mode = mode
  cfg.decision_backends = [{ provider: 'openrouter', model: 'unused' }]
  cfg.matrix_refresh = { max_age_seconds: 0 }
  cfg.anthropic_direct = false
  cfg.fallback_free_only = cut === 'free'
  Object.assign(cfg.claude_worker, { enabled: true, binary: cli, timeout_seconds: 30 })
  const routes = [{ provider: 'anthropic', model: 'claude-test' }]
  if (!['free', 'budget'].includes(cut)) routes.push({ provider: 'openai-codex', model: 'gpt-test' })
  cfg.routes.subscription = routes
  cfg.pool.subscriptions = routes.map(({ provider }) => ({ provider, credential: provider }))
  cfg.pool.target_share = Object.fromEntries(routes.map(r => [r.provider, 1 / routes.length]))
  cfg.pool.shortlist_size = 1
  const models = routes.map((r, i) => ({ ...r, quality: { general: i ? 0.1 : 1 } }))
  const pricedRetry = mode === 'legacy' && cut === 'spawn'
  if (pricedRetry) {
    // The retry resolves the Codex seat to the API transport, with its own price.
    cfg.swarm = { scheduler: { agent: { max_cost_microusd: 3000 } } }
    models.push({ provider: 'openai-api', model: 'gpt-test', max_usd_per_m: 2 })
  }
  writeFileSync(file('var/routes.json'), JSON.stringify(cfg))
  writeFileSync(file('var/capability_matrix.json'), JSON.stringify({ models }))
  const env = { ...dashboardEnv, PATH: file('bin'), HOME: home, XDG_CONFIG_HOME: file('xdg'), TMPDIR: home,
    CUT: cut, REPORT_MODEL: stream ? 'yes' : 'no', ROUTEWISE_ROOT: root, ROUTEWISE_VAR_DIR: file('var'), ROUTEWISE_OPENAI_API_KEY: 'fixture-only',
    ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${upstream}/v1` }
  assert.equal(spawnSync(bin, ['setup-token'], { env }).status, 0)
  const probe = http.createServer()
  const port = await listen(probe)
  await new Promise(resolve => probe.close(resolve))
  const url = `http://127.0.0.1:${port}`
  const child = spawn(bin, ['serve', '--port', String(port)], { env, stdio: ['ignore', 'ignore', 'pipe'] })
  try {
    await waitForRoutewise(child, url)
    const session = await dashboardSession(url)
    const token = await managedKey(url, session)
    const response = await fetch(url + '/v1/chat/completions', {
      method: 'POST', signal: AbortSignal.timeout(45000),
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: JSON.stringify({ model: 'auto', stream, ...(pricedRetry && { max_tokens: 32 }),
        messages: [{ role: 'user', content: 'Increment once' }] }),
    })
    const raw = await response.text()
    const activity = await fetch(url + '/api/activity', { headers: session })
    assert.equal(activity.status, 200)
    const { events } = await activity.json()
    const attempts = events.filter(e => e.kind === 'inference')
    const snapshot = await fetch(url + '/api/activity/flow', { headers: session })
    assert.equal(snapshot.status, 200)
    const [trace] = await snapshot.json()
    assert.equal(trace.requested, 'auto')
    assert.equal(trace.events[0].kind, 'received')
    assert.equal(trace.events[0].at, trace.started)
    assert.ok(trace.events.some(e => e.kind === 'decision' && e.reason))
    assert.equal(trace.events.at(-1).kind, 'terminal')
    assert.equal(trace.events.at(-1).at, trace.finished)
    assert.equal(trace.events.at(-1).status, ['spawn','success'].includes(cut) ? 'complete' : 'error')
    assert.ok(trace.events.every((e,i) => Number.isFinite(e.at) && (!i || e.at >= trace.events[i-1].at)))
    assert.doesNotMatch(JSON.stringify(trace.events), /Increment once|fixture-only/)
    const fallback = trace.events.findIndex(e => e.kind === 'fallback')
    if (cut === 'spawn') {
      assert.ok(fallback > 0)
      assert.deepEqual([trace.events[fallback-1].kind, trace.events[fallback-1].status], ['attempt','error'])
      assert.match(trace.events[fallback].reason, /next eligible subscription/)
      assert.equal(trace.events[fallback+1].kind, 'selected')
      assert.equal(trace.events[fallback+2].status, 'running')
    } else {
      assert.equal(fallback,-1)
    }
    assert.deepEqual(trace.attempts.map(a => [a.provider, a.status]),
      [...attempts].reverse().map(a => [a.provider, a.status]))
    if (cut === 'success') {
      assert.equal(trace.selected, 'claude-test')
      assert.equal(trace.actual, stream ? 'claude-observed' : null)
    }
    if (cut === 'spawn') assert.equal(trace.actual, 'gpt-test')
    assert.doesNotMatch(raw, /"_(execution|configured)_model"/)
    assert.equal(readFileSync(file('probes'), 'utf8'), cut === 'spawn' ? '' : 'probe\n')
    assert.equal(readFileSync(file('starts'), 'utf8'), cut === 'spawn' ? '' : 'start\n')
    assert.equal(readFileSync(file('effects'), 'utf8'), cut === 'spawn' ? '' : 'worker\n')
    assert.deepEqual(calls, cut === 'spawn' ? ['gpt-test'] : [])
    assert.equal(response.headers.get('content-type').includes('text/event-stream'), stream)
    const data = stream ? raw.split('\n').filter(s => s.startsWith('data:')).map(s => s.slice(5).trim()) : [raw]
    if (stream) assert.equal(data.pop(), '[DONE]')
    const frames = data.map(s => JSON.parse(s))
    assert.doesNotMatch(raw, /tool_calls/)
    if (cut === 'spawn' || cut === 'success') {
      assert.equal(response.status, 200)
      assert.equal(attempts.length, cut === 'spawn' ? 2 : 1)
      const completed = attempts.find(e => e.status === 'complete')
    assert.equal(completed.provider, cut === 'spawn' ? 'openai-api' : 'claude-code')
    if (pricedRetry) assert.equal(completed.cost_basis, 'api')
      assert.equal(frames.map(f => (f.choices[0].message ?? f.choices[0].delta).content).join(''),
        cut === 'spawn' ? 'alternate' : 'done')
    } else {
      assert.equal(attempts.length, 1)
      assert.equal(attempts[0].provider, 'claude-code')
      assert.equal(attempts[0].error_class, cut === 'timeout' ? 'timeout' : 'worker_outcome_unknown')
      if (cut === 'timeout') assert.equal(attempts[0].error_detail, 'operational_cap 30s')
      assert.equal(response.status, stream ? 200 : 422)
      assert.equal(frames.filter(f => f.error).length, 1)
      const { error } = frames.at(-1)
      assert.equal(error.code, 'worker_outcome_unknown')
      assert.equal(error.retryable, false)
      assert.match(error.message, /may have.*check.*before retrying/i)
      if (stream && cut === 'after') assert.match(raw, /finished/)
      if (cut === 'timeout') assert.ok(frames.some(f => f.choices?.[0].delta.content === ''))
    }
  } finally {
    if (child.exitCode === null && child.signalCode === null) {
      child.kill('SIGKILL')
      await once(child, 'exit')
    }
  }
}

for (const mode of ['legacy', 'subscription_pool']) {
  for (const stream of [false, true]) {
    for (const cut of ['spawn', 'silent', 'after', 'budget', 'free', 'quota', 'success']) {
      test(`${mode} ${stream ? 'SSE' : 'JSON'} worker ${cut}`, t => exercise(t, mode, stream, cut))
    }
  }
}
test('worker timeout after SSE heartbeat', t => exercise(t, 'subscription_pool', true, 'timeout'))

// The adapter streams the billing refusal as assistant text and then answers the prompt
// with a generic -32000. No tool ran, so the proxy must fail over instead of a 422.
const acpBillingAdapter = `#!/bin/sh
read -r _
/bin/cat <<'EOF'
{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}
EOF
read -r _
/bin/cat <<'EOF'
{"jsonrpc":"2.0","id":2,"result":{"sessionId":"e2e","configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"default","options":[]}]}}
EOF
read -r _
/bin/cat <<'EOF'
{"jsonrpc":"2.0","id":3,"result":{"configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"claude-test","options":[]}]}}
EOF
read -r _
/bin/cat <<'EOF'
{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"e2e","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Claude Code can't use your Claude subscription, usually because a payment is past due"}}}}
{"jsonrpc":"2.0","id":4,"error":{"code":-32000,"message":"Authentication required"}}
EOF
exec /bin/sleep 30
`

async function acpRefusal(t, stream) {
  const home = mkdtempSync(join(tmpdir(), 'rw-acp-'))
  t.after(() => rmSync(home, { recursive: true, force: true }))
  const file = name => join(home, name)
  for (const name of ['bin', 'var', 'xdg']) mkdirSync(file(name))
  for (const name of ['effects', 'starts', 'probes']) writeFileSync(file(name), '')
  const cli = file('bin/claude')
  writeFileSync(cli, worker, { mode: 0o700 })
  writeFileSync(file('bin/claude-agent-acp'), acpBillingAdapter, { mode: 0o700 })
  const mock = http.createServer(async (req, res) => {
    for await (const _ of req) { /* drain */ }
    res.setHeader('content-type', 'application/json')
    res.end(JSON.stringify({ id: 'mock', model: 'gpt-test', created: 1, object: 'chat.completion',
      choices: [{ index: 0, message: { role: 'assistant', content: 'alternate' }, finish_reason: 'stop' }] }))
  })
  const upstream = await listen(mock)
  t.after(() => mock.close())
  const cfg = JSON.parse(readFileSync(join(root, 'data/routes.example.json')))
  cfg.routing_mode = 'subscription_pool'
  cfg.decision_backends = [{ provider: 'openrouter', model: 'unused' }]
  cfg.matrix_refresh = { max_age_seconds: 0 }
  cfg.anthropic_direct = false
  cfg.acp = { enabled: true, 'openai-codex': 'auto', 'claude-code': 'auto' }
  Object.assign(cfg.claude_worker, { enabled: true, binary: cli, timeout_seconds: 30 })
  const routes = [{ provider: 'anthropic', model: 'claude-test' }, { provider: 'openai-codex', model: 'gpt-test' }]
  cfg.routes.subscription = routes
  cfg.pool.subscriptions = routes.map(({ provider }) => ({ provider, credential: provider }))
  cfg.pool.target_share = { anthropic: 0.5, 'openai-codex': 0.5 }
  cfg.pool.shortlist_size = 1
  writeFileSync(file('var/routes.json'), JSON.stringify(cfg))
  writeFileSync(file('var/capability_matrix.json'), JSON.stringify({
    models: routes.map((r, i) => ({ ...r, quality: { general: i ? 0.1 : 1 } })),
  }))
  const env = { ...dashboardEnv, PATH: file('bin'), HOME: home, XDG_CONFIG_HOME: file('xdg'), TMPDIR: home,
    ROUTEWISE_ROOT: root, ROUTEWISE_VAR_DIR: file('var'), ROUTEWISE_OPENAI_API_KEY: 'fixture-only',
    ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${upstream}/v1` }
  assert.equal(spawnSync(bin, ['setup-token'], { env }).status, 0)
  const probe = http.createServer()
  const port = await listen(probe)
  await new Promise(resolve => probe.close(resolve))
  const url = `http://127.0.0.1:${port}`
  const child = spawn(bin, ['serve', '--port', String(port)], { env, stdio: ['ignore', 'ignore', 'pipe'] })
  try {
    await waitForRoutewise(child, url)
    const session = await dashboardSession(url)
    const token = await managedKey(url, session)
    const response = await fetch(url + '/v1/chat/completions', {
      method: 'POST', signal: AbortSignal.timeout(45000),
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: JSON.stringify({ model: 'auto', stream, messages: [{ role: 'user', content: 'Increment once' }] }),
    })
    const raw = await response.text()
    assert.equal(response.status, 200)
    const data = stream ? raw.split('\n').filter(s => s.startsWith('data:')).map(s => s.slice(5).trim()) : [raw]
    if (stream) assert.equal(data.pop(), '[DONE]')
    const content = data.map(s => JSON.parse(s))
      .map(f => (f.choices[0].message ?? f.choices[0].delta).content).join('')
    assert.equal(content, 'alternate')
    const { events } = await (await fetch(url + '/api/activity', { headers: session })).json()
    const attempts = events.filter(e => e.kind === 'inference')
    const refused = attempts.find(e => e.provider === 'claude-code')
    assert.equal(refused.status, 'error')
    assert.equal(refused.error_class, 'quota')
    assert.equal(attempts.find(e => e.status === 'complete').provider, 'openai-api')
    // The native worker was never involved.
    assert.equal(readFileSync(file('probes'), 'utf8'), '')
    assert.equal(readFileSync(file('starts'), 'utf8'), '')
    assert.equal(readFileSync(file('effects'), 'utf8'), '')
    const [trace] = await (await fetch(url + '/api/activity/flow', { headers: session })).json()
    assert.ok(trace.events.findIndex(e => e.kind === 'fallback') > 0)
    assert.equal(trace.events.at(-1).status, 'complete')
  } finally {
    if (child.exitCode === null && child.signalCode === null) {
      child.kill('SIGKILL')
      await once(child, 'exit')
    }
  }
}

for (const stream of [false, true]) {
  test(`acp billing refusal fails over (${stream ? 'SSE' : 'JSON'})`, t => acpRefusal(t, stream))
}
