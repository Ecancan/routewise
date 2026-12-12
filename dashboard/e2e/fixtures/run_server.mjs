#!/usr/bin/env node
// Seed a throwaway router config + synthetic ledger, then serve it with the Rust binary.
//
// Must be launched with HERMES_HOME and ROUTEWISE_VAR_DIR already pointed at
// an isolated directory (see paths.ts / playwright.config.ts). It refuses to
// run without that, so an E2E run can never seed data into, or serve, a real
// machine's state. Playwright's `webServer` starts it and kills it at the end.
//
// The schema is created by the binary itself (a short-lived instance on a side
// port), so this file never duplicates the server's DDL; it only inserts rows.
import { spawn, spawnSync } from 'node:child_process'
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { fileURLToPath } from 'node:url'

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '..')
const BIN = process.env.ROUTEWISE_BIN || path.join(REPO_ROOT, 'bin', 'routewise')

const home = process.env.HERMES_HOME ?? ''
const varDir = process.env.ROUTEWISE_VAR_DIR ?? ''
const port = Number(process.env.E2E_PORT ?? 18867)
if (!home || !varDir) throw new Error('refusing to run without an isolated HERMES_HOME/ROUTEWISE_VAR_DIR')
if ([os.homedir(), '/'].includes(path.resolve(home)) || path.resolve(varDir) === '/') {
  throw new Error('refusing to run against what looks like a real home directory')
}
if (!existsSync(BIN)) throw new Error(`no binary at ${BIN}; run scripts/install.sh --no-restart first`)

// This script owns the fixture directories' lifecycle: wipe and recreate.
for (const dir of [home, varDir]) rmSync(dir, { recursive: true, force: true })
mkdirSync(home, { recursive: true })
mkdirSync(varDir, { recursive: true })

const env = { ...process.env, HERMES_HOME: home, ROUTEWISE_VAR_DIR: varDir }
if (spawnSync(BIN, ['setup-token'], { env, stdio: 'inherit' }).status !== 0) throw new Error('setup-token failed')
copyFileSync(path.join(REPO_ROOT, 'data', 'routes.example.json'), path.join(varDir, 'routes.json'))

async function waitHealthy(p) {
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch(`http://127.0.0.1:${p}/health`)).ok) return } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 100))
  }
  throw new Error(`server on ${p} never became healthy`)
}

// 1. Let the binary create the ledger + outcome tables, then stop it.
const sidePort = port + 1
const schema = spawn(BIN, ['serve', '--port', String(sidePort)], { env, stdio: 'ignore' })
await waitHealthy(sidePort)
const token = readFileSync(path.join(home, 'routewise-token'), 'utf8').trim()
for (const route of ['/api/stats', '/api/evolution']) {
  const res = await fetch(`http://127.0.0.1:${sidePort}${route}`, { headers: { Authorization: `Bearer ${token}` } })
  if (!res.ok) throw new Error(`${route} returned ${res.status} while creating the schema`)
}
schema.kill()

// 2. Synthetic rows. Every value is fabricated; no real prompt, account or cost.
const db = new DatabaseSync(path.join(home, 'routewise-usage.sqlite3'))
seedLedger(db)
seedEvolutionOutcomes(db)
db.close()

// 3. The server Playwright talks to.
const server = spawn(BIN, ['serve', '--port', String(port)], { env, stdio: 'inherit' })
for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, () => server.kill(sig))
server.on('exit', (code) => process.exit(code ?? 0))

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
