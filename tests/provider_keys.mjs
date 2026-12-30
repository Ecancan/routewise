import assert from 'node:assert/strict'
import test from 'node:test'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { createServer } from 'node:http'
import { mkdtempSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { dashboardEnv, dashboardSession, waitForRoutewise } from './dashboard_fixture.mjs'

async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'provider-keys-'))
  const calls = []
  const mock = createServer((req, res) => {
    const { pathname, searchParams } = new URL(req.url, 'http://localhost')
    calls.push([req.method, pathname])
    res.setHeader('content-type', 'application/json')
    if (pathname === '/v1/key') return res.end(JSON.stringify({ data: { usage: 1 } }))
    if (pathname.includes('/usage')) {
      const ai = pathname === '/v1/organization/usage/completions'
      const key = ai ? req.headers.authorization : req.headers['x-api-key']
      assert.ok(ai ? key.startsWith('Bearer ') : req.headers['anthropic-version'])
      assert.ok(ai ? Number(searchParams.get('start_time')) : Date.parse(searchParams.get('starting_at')))
      if (key.includes('denied')) res.writeHead(403)
      if (key.includes('denied') || key.includes('invalid')) return res.end(JSON.stringify({error:'synthetic-private'}))
      const row = { [ai ? 'input_tokens' : 'uncached_input_tokens']: 17, output_tokens: 4, model: 'synthetic-private' }
      return res.end(JSON.stringify({ data: [{results:[row, row]}], has_more:false }))
    }
    res.end(JSON.stringify({ data: [] }))
  })
  mock.listen(0, '127.0.0.1'); await once(mock, 'listening')
  const base = `http://127.0.0.1:${mock.address().port}`
  const probe = createServer()
  probe.listen(0, '127.0.0.1'); await once(probe, 'listening')
  const port = probe.address().port
  await new Promise(resolve => probe.close(resolve))
  const origin = `http://127.0.0.1:${port}`
  const bin = process.env.ROUTEWISE_BIN || join(process.cwd(), 'target/debug/routewise')
  const env = { ...dashboardEnv, HOME: dir, PATH: '', ROUTEWISE_VAR_DIR: dir, ROUTEWISE_ROOT: process.cwd(),
    ROUTEWISE_OPENAI_BASE_URL: base + '/v1', ROUTEWISE_ANTHROPIC_BASE_URL: base,
    ROUTEWISE_OPENROUTER_BASE_URL: base + '/v1', ROUTEWISE_OPENAI_API_KEY: 'fixture' }
  assert.equal(spawnSync(bin, ['setup-token'], { env }).status, 0)
  const child = spawn(bin, ['serve', '--port', String(port)], { env })
  t.after(async () => {
    if (child.kill()) await once(child, 'exit')
    mock.closeAllConnections(); mock.close(); rmSync(dir, { recursive: true, force: true })
  })
  await waitForRoutewise(child, origin)
  const headers = { origin, 'content-type': 'application/json', ...await dashboardSession(origin) }
  async function request(id, body, status = 200) {
    const r = await fetch(`${origin}/api/integrations/${id}`, { headers, method: body ? 'POST' : 'GET', body: JSON.stringify(body) })
    const text = await r.text()
    assert.doesNotMatch(text, /synthetic-private/)
    assert.equal(r.status, status, id)
    return JSON.parse(text)
  }
  const ready = id => JSON.parse(spawnSync(bin, ['doctor', '--json'], { env }).stdout).providers.find(p => p.provider === id).ready
  return { request, calls, ready, origin, headers }
}

test('OpenRouter can verify a monitoring key without enabling model routing', async t => {
  const { request, calls, ready } = await fixture(t)
  const id = 'openrouter'
  await request(id, { api_key: 'sk-or-' + 'synthetic-private-0000', usage_only: true })
  assert.equal((await request('status'))[id].key_present, true)
  assert.equal((await request(id + '/verify', {})).verified, true)
  assert.equal(ready(id), false)
  await request(id, { usage_only: false })
  assert.equal(ready(id), true)
  await request(id, { usage_only: true })
  assert.equal(ready(id), false)
  assert.deepEqual(calls, Array(4).fill(['GET', '/v1/key']))
})

test('legacy save, guarded mode change and disconnect override environment', async t => {
  const { request, ready } = await fixture(t)
  const id = 'openai-api'
  const status = async () => (await request('status'))[id]
  const saved = await request(id, { api_key: 'sk-synthetic-private-0000' })
  assert.equal(saved.usage_only, false)
  const { key_revision } = await status()
  assert.ok(key_revision)
  assert.equal((await request(id, { usage_only: true, key_revision })).status, 'saved')
  assert.equal((await status()).usage_only, true)
  assert.equal(ready('openai-codex'), false)
  await request(id, { remove: true, key_revision }, 409)
  assert.equal((await status()).key_present, true)
  await request(id, { remove: true })
  assert.equal((await status()).key_present, false)
  await request(id, { usage_only: false }, 400)
})

for (const [id, prefix, path] of [
  ['openai-api', 'sk-admin-', '/v1/organization/usage/completions'],
  ['anthropic-api', 'sk-ant-admin01-', '/v1/organizations/usage_report/messages'],
]) test(`${id} verifies usage permissions, not model access`, async t => {
  const { request, calls, ready } = await fixture(t)
  const body = { api_key: prefix + 'synthetic-private-0000', usage_only: true }
  const saved = await request(id, body)
  assert.equal(saved.verified, true)
  assert.equal(ready(id), false)
  assert.match(saved.usage_summary, /34.*8/)
  const verified = await request(id + '/verify', {})
  assert.equal(verified.usage_summary, saved.usage_summary)
  for (const suffix of ['denied', 'invalid']) await request(id, {api_key:body.api_key + suffix}, 400)
  assert.equal((await request(id + '/verify', {})).verified, true)
  assert.deepEqual(calls, Array(5).fill(['GET', path]))
})
