#!/usr/bin/env node
// Seed a throwaway router config + synthetic ledger, then serve it with the Rust binary.

//
// The schema is created by the binary itself (a short-lived instance on a side
// port), so this file never duplicates the server's DDL; it only inserts rows.
import { spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { once } from 'node:events'
import { createServer } from 'node:http'
import path from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { fileURLToPath } from 'node:url'

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '..')
const BIN = path.resolve(process.env.ROUTEWISE_BIN || path.join(REPO_ROOT, 'target/debug/routewise'))
const port = Number(process.env.E2E_PORT)
const { E2E_EMAIL: email, E2E_INITIAL_PASSWORD: initial, E2E_PASSWORD: password } = process.env
if (!email || !initial || !password || !Number.isInteger(port) || port < 1024 || port > 65533) {
  throw new Error('start this fixture through playwright.config.ts')
}
if (!existsSync(BIN)) throw new Error(`no binary at ${BIN}; run cargo build --locked --offline first`)
mkdirSync(path.join(REPO_ROOT, 'target'), { recursive: true })
const home = mkdtempSync(path.join(REPO_ROOT, 'target', `dashboard-e2e-${port}-`))
const origin = p => `http://127.0.0.1:${p}`
const env = {
  HOME: home, HERMES_HOME: home, XDG_CONFIG_HOME: home, ROUTEWISE_ROOT: REPO_ROOT,
  ROUTEWISE_VAR_DIR: home, ROUTEWISE_CONFIG: path.join(home, 'routes.json'), PATH: path.join(home, 'empty'),
  ROUTEWISE_DASHBOARD_EMAIL: email, ROUTEWISE_DASHBOARD_PASSWORD: initial,
  ROUTEWISE_OPENAI_API_KEY: 'fixture', ROUTEWISE_OPENAI_BASE_URL: `${origin(port + 2)}/v1`,
}

let calls = 0
let lastModel
const heldReplies = new Map()
const mock = createServer(async (req, res) => {
  // Do not let idle fixture sockets carry over between desktop and mobile tests.
  res.setHeader('Connection', 'close')
  if (req.method === 'GET' && req.url === '/calls') return res.end(String(calls))
  if (req.method === 'GET' && req.url === '/last-model') return res.end(lastModel)
  if (req.method === 'POST' && req.url?.startsWith('/release/')) {
    const release = heldReplies.get(req.url.slice('/release/'.length))
    res.writeHead(release ? 204 : 404).end()
    release?.()
    return
  }
  if (req.method !== 'POST' || req.url !== '/v1/chat/completions') { res.writeHead(404).end(); return }
  calls++
  let text = ''
  for await (const chunk of req) text += chunk
  const { model, messages } = JSON.parse(text)
  lastModel = model
  if (messages?.at(-1)?.content === 'hold-live-routing-fixture') {
    await new Promise(resolve => {
      heldReplies.set(model, resolve)
      res.once('close', resolve)
    })
    heldReplies.delete(model)
    if (res.destroyed) return
  }
  res.setHeader('Content-Type', 'application/json')
  res.end(JSON.stringify({ model, choices: [{ message: { role: 'assistant', content: 'loopback DAG result' }, finish_reason: 'stop' }],
    usage: { prompt_tokens: 2, completion_tokens: 3 } }))
})
let child, exited
function start(p) {
  child = spawn(BIN, ['serve', '--port', String(p)], { env, stdio: 'ignore' })
  exited = once(child, 'exit')
}
async function stop() {
  if (child?.exitCode === null && child.signalCode === null) child.kill()
  await exited
}
for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, () => child?.kill())

async function waitHealthy(p) {
  for (let i = 0; i < 100; i++) {
    if (child.exitCode !== null || child.signalCode !== null) break
    try { if ((await fetch(`${origin(p)}/health`)).ok) return } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 100))
  }
  throw new Error(`server on ${p} never became healthy`)
}

const side = origin(port + 1)
async function request(route, status, body, cookie) {
  const res = await fetch(side + route, {
    method: body ? 'POST' : 'GET',
    headers: { ...(body && { origin: side, 'content-type': 'application/json' }), ...(cookie && { cookie }) },
    body: body && JSON.stringify(body),
  })
  if (res.status !== status) throw new Error(`${route} returned ${res.status}; expected ${status}`)
  return res
}

try {
  mock.listen(port + 2, '127.0.0.1')
  await once(mock, 'listening')
  mkdirSync(env.PATH)
  if (spawnSync(BIN, ['setup-token'], { env, stdio: 'ignore' }).status !== 0) throw new Error('setup-token failed')
  const cfg = JSON.parse(readFileSync(path.join(REPO_ROOT, 'data', 'routes.example.json'), 'utf8'))
  cfg.matrix_refresh = { max_age_seconds: 0 }
  cfg.fallback_free_only = false
  cfg.orchestration = { catalog: { allow: ['openai-api/e2e-dag', 'openai-api/e2e-alternate'] } }
  const summaries = process.env.E2E_COMPACTION_ACTIVITY === '1'
  if (summaries) {
    env.OPENCODE_GO_API_KEY = 'fixture'
    cfg.orchestration.catalog.allow.push('opencode-go/summary-fixture')
  }
  writeFileSync(env.ROUTEWISE_CONFIG, JSON.stringify(cfg))
  writeFileSync(path.join(home, 'capability_matrix.json'), JSON.stringify({ models: [
    { provider: 'openai-api', model: 'e2e-dag', max_usd_per_m: 1, quota_cost: 1 },
    { provider: 'openai-api', model: 'e2e-alternate', max_usd_per_m: 1, quota_cost: 1 },
    ...(summaries ? [{ provider: 'opencode-go', model: 'summary-fixture', quota_cost: 1 }] : []),
  ] }))

  start(port + 1)
  await waitHealthy(port + 1)
  await request('/api/stats', 200)
  const session = await request('/api/session', 200, { email, password: initial })
  const cookie = session.headers.get('set-cookie')?.split(';')[0]
  if (!cookie || !(await session.json()).must_change_password) throw new Error('expected initial-password account session')
  await request('/api/evolution', 401, undefined, cookie)
  await request('/api/account/password', 200, { current_password: initial, new_password: password }, cookie)
  await request('/api/evolution', 200, undefined, cookie)
  await stop()

  const db = new DatabaseSync(path.join(home, 'routewise-usage.sqlite3'))
  try { seedLedger(db); seedEvolutionOutcomes(db) } finally { db.close() }
  start(port)
  const [code] = await exited
  process.exitCode = code ?? 0
} finally {
  await stop()
  mock.closeAllConnections()
  mock.close()
  rmSync(home, { recursive: true, force: true })
}

// Small seeded generator: the same fixture data on every run.
function rng(seed) {
  let x = (seed * 2654435761) >>> 0 || 1
  return () => ((x = (x * 1664525 + 1013904223) >>> 0) / 2 ** 32)
}
function between(r, lo, hi) { return lo + Math.floor(r() * (hi - lo + 1)) }

function seedLedger(db) {
  // Usage spread over 14 days so the overview chart, model breakdown and activity log render.
  const now = Math.floor(Date.now() / 1000)
  const providers = [
    ['openai-codex', 'gpt-6.2-sol', 'subscription'],
    ['openrouter', 'deepseek/deepseek-v3.2', 'budget'],
    ['anthropic', 'claude-sonnet-5-5', 'subscription'],
  ]
  // Fabricated machines/harnesses: (machine, os, harness, version, address).
  const clients = [
    ['studio-mac', 'macOS', 'hermes', '0.23.1', '100.64.0.10'],
    ['studio-mac', 'macOS', 'opencode', '2.4.2', '100.64.0.10'],
    ['build-box', 'linux', 'hermes', '0.23.0', '100.64.0.11'],
  ]
  const rows = []
  for (let day = 0; day < 14; day++) {
    const dayTs = now - day * 86400
    const count = between(rng(day + 1), 2, 5)
    for (let i = 0; i < count; i++) {
      const [provider, model, route] = providers[between(rng(day * 10 + i + 1), 0, providers.length - 1)]
      const ts = dayTs - i * 600
      const r = rng(ts)
      const inputTokens = between(r, 200, 4000)
      const outputTokens = between(r, 100, 1500)
      const cost = provider === 'openrouter' ? Math.round((0.001 + r() * 0.079) * 1e5) / 1e5 : null
      const client = clients[between(r, 0, clients.length - 1)]
      const session = `e2e-${day}-${i}`
      rows.push([ts, session, 'inference', provider, model, 'general', 'complete', 'jev', 'catalog_choice', route,
        inputTokens, outputTokens, cost, cost === null ? 'unreported' : 'reported', ...client])
      rows.push([ts - 5, session, 'decision', 'openrouter', 'typesafe/jev-1.13', 'routing', 'complete', 'same_task', '',
        route, 120, 40, 0.0004, 'reported', ...client])
    }
  }
  rows.sort((a, b) => a[0] - b[0]) // ids follow time, like a real ledger
  const insert = db.prepare(`INSERT INTO events (ts, session, kind, provider, model, workload, status, reason,
    model_reason, route, input_tokens, output_tokens, cost_usd, cost_basis, client_machine, client_os,
    client_harness, client_version, client_address) VALUES (${Array(19).fill('?').join(',')})`)
  for (const row of rows) insert.run(...row)
  if (process.env.E2E_COMPACTION_ACTIVITY === '1') {
    const compaction = db.prepare(`INSERT INTO events (ts, session, kind, provider, model, workload,
      status, reason, cost_basis, compaction_method, compaction_threshold, compaction_before_tokens,
      compaction_after_tokens) VALUES (?, '', 'compaction', ?, ?, '', 'complete', ?, 'none', ?, ?, ?, ?)`)
    compaction.run(now - 30, 'openai-api', 'e2e-dag', 'initial', 'model_summary', 0.6, 2100, 720)
    db.prepare('UPDATE events SET compaction_summarizer = ? WHERE id = last_insert_rowid()').run('opencode-go/summary-fixture')
    compaction.run(now - 20, 'openai-api', 'e2e-dag', 'rolling', 'extractive_fallback', 0.537125, 1800, 690)
    compaction.run(now - 10, 'claude-code', 'claude-sonnet-5-5', 'worker_rotation', 'fresh_session', 0.6, 135000, null)
  }
  // One failed worker call (newest row) so the Activity error-details modal has data.
  db.prepare(`INSERT INTO events (ts, session, kind, provider, model, workload, status, reason, model_reason,
    route, cost_basis, client_machine, client_os, client_harness, client_version, error_class, latency_ms,
    error_detail) VALUES (?, 'e2e-error', 'inference', 'claude-code', 'claude-sonnet-5-5', 'coding', 'error',
    'jev', 'jev_model', 'subscription', 'subscription', 'studio-mac', 'macOS', 'hermes', '0.23.1', 'quota', 1834, ?)`)
    .run(now, 'ClaudeWorkerError (HTTP 429): claude worker failed (status 429, exit 1); '
      + 'error: E2E fixture usage limit reached -> failed over to opencode-go/kimi-k3.1-pro')
}

function seedEvolutionOutcomes(db) {
  // Gate-5 fixture shape (75% first-pass rate, 40% coverage, +25pp vs. the prior
  // window), scaled 3x so both windows clear the dashboard's min_sample=10, plus
  // one model/workload with only 'unknown' outcomes for the null-rate/null-delta row.
  const day = 86400
  const windowEnd = Math.floor(Date.now() / 1000 / day) * day
  const windowStart = windowEnd - 7 * day
  const groups = [
    ['cur-acc', 9, 'openrouter', 'deepseek/deepseek-v3.2', 'coding', 'accepted', 'explicit_unambiguous_endorsement', windowEnd - 100],
    ['cur-rej', 3, 'openrouter', 'deepseek/deepseek-v3.2', 'coding', 'rejected_rework', 'explicit_correction_requested', windowEnd - 100],
    ['cur-unk', 18, 'openrouter', 'deepseek/deepseek-v3.2', 'coding', 'unknown', 'no_unambiguous_signal', windowEnd - 100],
    ['prior-acc', 6, 'openrouter', 'deepseek/deepseek-v3.2', 'coding', 'accepted', 'explicit_unambiguous_endorsement', windowStart - 100],
    ['prior-rej', 6, 'openrouter', 'deepseek/deepseek-v3.2', 'coding', 'rejected_rework', 'explicit_correction_requested', windowStart - 100],
    ['null-unk', 5, 'anthropic', 'claude-sonnet-5-5', 'general', 'unknown', 'no_unambiguous_signal', windowEnd - 50],
  ]
  const upsert = db.prepare(`INSERT INTO outcomes (turn_id, provider, model, workload, label, positive_reasoning,
    reason_code, rubric_version, answer_ts, imported_at) VALUES (?, ?, ?, ?, ?, 0, ?, 'v1', ?, ?)
    ON CONFLICT(turn_id) DO NOTHING`)
  const now = Math.floor(Date.now() / 1000)
  for (const [tag, n, provider, model, workload, label, reason, ts] of groups) {
    for (let i = 0; i < n; i++) upsert.run(`e2e-evo-${tag}-${i}`, provider, model, workload, label, reason, ts, now)
  }
}
