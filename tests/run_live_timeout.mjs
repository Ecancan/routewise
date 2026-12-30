import { dashboardEnv, dashboardSession, managedKey } from './dashboard_fixture.mjs'
// cargo build --locked && node --test tests/run_live_timeout.mjs (Node 22.13+)
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import test from 'node:test'
import { setTimeout as sleep } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const binary = process.env.ROUTEWISE_BIN || join(root, 'target/debug/routewise')
// Use the shortest timeout the production configuration validator accepts.
const timeoutMs = 30_000
const worker = `#!/bin/sh
case "$1" in
  --help) echo '  auth status'; exit 0 ;;
  auth) echo '{"loggedIn":true}'; exit 0 ;;
  -p) ;;
  *) exit 1 ;;
esac
if [ "$2" = 'Reply OK' ]; then
  echo '{"type":"result","is_error":false,"result":"OK"}'
  exit 0
fi
/bin/cat > /dev/null
printf '%s\n' "$$" >> "$HOME/parent.pid"
[ "$CASE" = first-response ] && { echo '{"type":"system","subtype":"init"}'; exec /bin/sleep 60; }
[ "$CASE" = stream-idle ] && /bin/sleep 1
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"fixture progress"}]}}'
printf '%s\n' 'fixture stderr' >&2
case "$CASE" in
  success)
    printf '%s' '{"type":"result","result":"done","is_error":false,"usage":{"input_tokens":3,"output_tokens":2}}'
    exit 0 ;;
  exec-open|stream-idle) exec /bin/sleep 60 ;;
  exec-closed)
    # A fresh timer after EOF would add this delay to the configured timeout.
    /bin/sleep 5
    exec /bin/sleep 60 >/dev/null 2>&1 ;;
  child-both) (exec /bin/sleep 60) & ;;
  child-stdout) (exec /bin/sleep 60 2>/dev/null) & ;;
  child-stderr) (exec /bin/sleep 60 >/dev/null) & ;;
esac
child=$!
printf '%s\n' "$child" >> "$HOME/child.pid"
# Leaving the leader alive also exercises group cleanup with a running parent.
[ "$CASE" = child-both ] && wait "$child"
exit 0
`

async function localPort() {
  const probe = createServer().listen(0, '127.0.0.1')
  await once(probe, 'listening')
  const { port } = probe.address()
  await new Promise(resolve => probe.close(resolve))
  return port
}

function processState(pid) {
  const ps = spawnSync('/bin/ps', ['-o', 'stat=', '-p', String(pid)], { encoding: 'utf8' })
  assert.ifError(ps.error)
  assert.ok(ps.status === 0 || ps.status === 1, ps.stderr)
  return ps.stdout.trim()
}

async function exercise(t, scenario, stream = false) {
  const progressWins = ['first-response', 'stream-idle'].includes(scenario)
  const inferenceSeconds = progressWins ? 2 : 120
  const expectedTimeoutMs = progressWins ? inferenceSeconds * 1000 + (scenario === "stream-idle" ? 1000 : 0) : timeoutMs
  const expectedDetail = scenario === 'first-response' ? 'first_response 2s'
    : scenario === 'stream-idle' ? 'stream_idle 2s' : 'operational_cap 30s'
  const home = mkdtempSync(join(tmpdir(), 'rw-run-live-'))
  const file = name => join(home, name)
  const pids = name => existsSync(file(name))
    ? readFileSync(file(name), 'utf8').trim().split('\n').map(Number) : []
  let server
  let stopped
  try {
    for (const name of ['bin', 'var', 'hermes', 'xdg']) mkdirSync(file(name))
    const cli = file('bin/claude')
    writeFileSync(cli, worker, { mode: 0o700 })
    const cfg = JSON.parse(readFileSync(join(root, 'data/routes.example.json'), 'utf8'))
    const route = { provider: 'anthropic', model: 'claude-test', credential: 'anthropic' }
    cfg.decision_backends = [{ provider: 'openrouter', model: 'unused' }]
    cfg.matrix_refresh = { max_age_seconds: 0 }
    cfg.inference_timeout_seconds = inferenceSeconds
    cfg.anthropic_direct = false
    cfg.fallback_free_only = false
    cfg.routes.subscription = [route]
    // Deliberately omit a budget target in this fixture: baseline policy could
    // otherwise fall back after the worker fails. No alternate inference is tested.
    cfg.routes.budget = []
    Object.assign(cfg.pool, { subscriptions: [route], target_share: { anthropic: 1 }, shortlist_size: 1 })
    Object.assign(cfg.claude_worker, { enabled: true, binary: cli, workdir: home, timeout_seconds: timeoutMs / 1000 })
    writeFileSync(file('var/routes.json'), JSON.stringify(cfg))
    writeFileSync(file('var/capability_matrix.json'), JSON.stringify({ models: [{ ...route, quality: { general: 1 } }] }))
    // Replace, don't inherit, the environment. No real CLI, accounts, or API keys.
    const env = { ...dashboardEnv,
      HOME: home, XDG_CONFIG_HOME: file('xdg'), HERMES_HOME: file('hermes'), TMPDIR: home,
      PATH: file('bin'), ROUTEWISE_ROOT: root, ROUTEWISE_VAR_DIR: file('var'), CASE: scenario,
    }
    const setup = spawnSync(binary, ['setup-token'], { env })
    assert.ifError(setup.error)
    assert.equal(setup.status, 0, String(setup.stderr))
    const port = await localPort()
    const url = `http://127.0.0.1:${port}`
    server = spawn(binary, ['serve', '--port', String(port)], { env, stdio: ['ignore', 'ignore', 'pipe'] })
    let stderr = ''
    server.stderr.setEncoding('utf8').on('data', chunk => { stderr += chunk })
    stopped = once(server, 'exit')
    let ready = false
    for (let i = 0; i < 500 && server.exitCode === null; i++) {
      try {
        ready = (await fetch(url + '/health', { signal: AbortSignal.timeout(250) })).ok
        if (ready) break
      } catch {}
      await sleep(20)
    }
    assert.ok(ready, `fixture server did not become ready: ${stderr}`)

    const token = await managedKey(url, await dashboardSession(url))
    const started = performance.now()
    const response = await fetch(url + '/v1/chat/completions', {
      method: 'POST', signal: AbortSignal.timeout(expectedTimeoutMs + 8000),
      headers: { authorization: 'Bearer ' + token, 'content-type': 'application/json' },
      body: JSON.stringify({ model: 'auto', stream, messages: [{ role: 'user', content: 'Say hi' }] }),
    })
    const body = await response.text()
    const elapsedMs = Math.round(performance.now() - started)
    const parents = pids('parent.pid')
    const children = pids('child.pid')
    assert.equal(parents.length, 1, 'worker started once')
    assert.equal(children.length, scenario.startsWith('child-') ? 1 : 0)
    assert.equal(processState(parents[0]), '', 'worker was reaped by Routewise')
    for (const pid of children) {
      // The OS, not Routewise, reaps an orphaned grandchild. A zombie is dead.
      const state = processState(pid)
      assert.match(state, /^(?:$|Z)/, `descendant ${pid} is still running`)
    }

    const db = new DatabaseSync(file('hermes/routewise-usage.sqlite3'), { readOnly: true })
    let rows
    try { rows = db.prepare("SELECT * FROM events WHERE kind = 'inference'").all() }
    finally { db.close() }
    assert.equal(rows.length, 1, 'exactly one inference row per request')
    const row = rows[0]
    assert.equal(row.provider, 'claude-code')
    assert.equal(row.cost_basis, 'subscription')
    assert.equal(row.cost_usd, null)
    t.diagnostic(`response=${elapsedMs}ms worker=${row.latency_ms}ms HTTP=${response.status} ledger=${row.provider}/${row.status}/${row.error_class || '-'} ${row.error_detail || '-'} parent=${parents[0]} children=${children.join(',') || '-'}`)
    if (scenario === 'success') {
      assert.equal(response.status, 200)
      assert.equal(JSON.parse(body).choices[0].message.content, 'done')
      assert.equal(row.status, 'complete')
      assert.equal(row.input_tokens, 3)
      assert.equal(row.output_tokens, 2)
      assert.equal(row.usage_state, 'reported')
      assert.equal(row.usage_scope, 'attempt_total')
      assert.equal(row.cache_read_tokens, null)
      assert.equal(row.cache_write_tokens, null)
      assert.equal(row.total_tokens, null)
    } else {
      assert.ok(elapsedMs >= expectedTimeoutMs - 50 && elapsedMs < expectedTimeoutMs + 2500, `unexpected response time: ${elapsedMs}ms`)
      assert.ok(row.latency_ms >= expectedTimeoutMs - 50 && row.latency_ms < expectedTimeoutMs + 1500, `unexpected worker time: ${row.latency_ms}ms`)
      assert.equal(row.status, 'error')
      // The internal timeout remains 504; the public no-retry contract is separate.
      assert.equal(row.error_class, 'timeout')
      assert.equal(row.error_detail, expectedDetail)
      assert.equal(row.input_tokens, null)
      assert.equal(row.output_tokens, null)
      assert.equal(row.usage_state, 'missing')
      assert.equal(row.usage_scope, null)
      let error
      if (stream) {
        assert.equal(response.status, 200)
        assert.match(response.headers.get('content-type'), /text\/event-stream/)
        const frames = body.split('\n').filter(line => line.startsWith('data: ')).map(line => line.slice(6))
        assert.equal(frames.pop(), '[DONE]')
        const errors = frames.map(JSON.parse).filter(frame => frame.error)
        assert.equal(errors.length, 1)
        error = errors[0].error
      } else {
        assert.equal(response.status, 422)
        error = JSON.parse(body).error
      }
      assert.equal(error.code, 'worker_outcome_unknown')
      assert.equal(error.retryable, false)
    }
  } finally {
    if (server && server.exitCode === null && server.signalCode === null) {
      server.kill('SIGKILL')
      await stopped
    }
    // Also clean up when the fixture fails against a regressed binary.
    for (const pid of [...pids('child.pid'), ...pids('parent.pid')]) {
      if (Number.isSafeInteger(pid) && pid > 1 && !/^(?:$|Z)/.test(processState(pid))) {
        try { process.kill(pid, 'SIGKILL') } catch (err) { if (err.code !== 'ESRCH') throw err }
      }
    }
    rmSync(home, { recursive: true, force: true })
  }
}

for (const scenario of ['success', 'exec-open', 'exec-closed', 'child-both', 'child-stdout', 'child-stderr']) {
  test(`run_live ${scenario}`, t => exercise(t, scenario, scenario === 'child-stdout'))
}
test('run_live first-response beats operational cap', t => exercise(t, 'first-response'))
test('run_live stream-idle beats operational cap', t => exercise(t, 'stream-idle', true))
