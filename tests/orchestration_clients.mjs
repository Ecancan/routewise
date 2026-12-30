import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { createServer } from 'node:http'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import test from 'node:test'

const entry = fileURLToPath(new URL('../integrations/orchestration/client.mjs', import.meta.url))
const direct = 'openrouter/vendor/nested-model'
const auto = { id: 'auto', supports_tools: true, input_modalities: ['text', 'image'] }
const nested = { id: direct, supports_tools: false, input_modalities: ['text'], context_length: 4096 }
const key = 'synthetic-client-fixture'

async function fixture(t) {
  const seen = []
  let catalog = [auto, nested]
  let redirect = false
  const server = createServer(async (req, res) => {
    const chunks = []
    for await (const chunk of req) chunks.push(chunk)
    const body = chunks.length ? JSON.parse(Buffer.concat(chunks)) : undefined
    seen.push({ path: req.url, method: req.method, auth: req.headers.authorization, cookie: req.headers.cookie, body })
    if (req.headers.authorization !== `Bearer ${key}`) return res.writeHead(401).end('private diagnostic')
    if (redirect && req.url === '/v1/models') return res.writeHead(302, { location: '/unexpected' }).end()
    if (req.url === '/v1/models') return res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ object: 'list', data: catalog }))
    if (req.url !== '/v1/chat/completions') return res.writeHead(404).end()
    if (!catalog.some(m => m.id === body.model)) return res.writeHead(404).end('private diagnostic')
    if (body.stream) return res.writeHead(200, { 'content-type': 'text/event-stream' }).end(`data: ${JSON.stringify({ model: body.model, choices: [{ delta: { content: 'ok' } }] })}\n\ndata: [DONE]\n\n`)
    res.setHeader('content-type', 'application/json')
    res.end(JSON.stringify({ model: body.model, choices: [{ message: { content: 'ok' } }] }))
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => new Promise(resolve => server.close(resolve)))
  const env = { ROUTEWISE_BASE_URL: `http://127.0.0.1:${server.address().port}/v1`, ROUTEWISE_API_KEY: key }
  function child(args, overrides) {
    return spawn(process.execPath, [entry, ...args], { env: { ...env, ...overrides } })
  }
  async function run(args, input = '', overrides) {
    const proc = child(args, overrides)
    let stdout = '', stderr = ''
    proc.stdout.on('data', d => { stdout += d })
    proc.stderr.on('data', d => { stderr += d })
    proc.stdin.end(input)
    const [status] = await once(proc, 'close')
    assert.doesNotMatch(stdout + stderr, /synthetic-client-fixture|private diagnostic/)
    return { status, stdout, stderr }
  }
  return { seen, child, run, redirectModels: () => { redirect = true }, setCatalog: models => { catalog = models } }
}

test('Hermes aliases and OpenCode provider sync refresh from bearer discovery without changing defaults', async t => {
  const { run, seen, setCatalog } = await fixture(t)
  async function sync(kind) {
    const result = await run(['sync', kind])
    assert.equal(result.status, 0, result.stderr)
    return JSON.parse(result.stdout)
  }
  const hermes = await sync('hermes')
  const h = Object.values(hermes.model_aliases)
  assert.deepEqual(h.map(m => m.model), ['auto', direct])
  assert.equal(h[1].provider, 'custom')
  assert.equal(h[1].key_env, 'ROUTEWISE_API_KEY')
  const oc = await sync('opencode')
  assert.equal(oc.model, undefined)
  assert.equal(oc.provider.routewise.options.apiKey, '{env:ROUTEWISE_API_KEY}')
  assert.equal(oc.provider.routewise.models[direct].tool_call, false)
  assert.deepEqual(oc.provider.routewise.models[direct].modalities.input, ['text'])
  assert.equal(oc.provider.routewise.models[direct].limit.context, 4096)
  const alias = Object.keys(hermes.model_aliases)[0]
  setCatalog([auto])
  assert.deepEqual(Object.keys((await sync('hermes')).model_aliases), [alias])
  assert.deepEqual(Object.keys((await sync('opencode')).provider.routewise.models), ['auto'])
  assert.equal(seen.length, 4)
  assert.ok(seen.every(x => x.path === '/v1/models' && x.method === 'GET' && x.auth === `Bearer ${key}` && !x.cookie))
})

test('Chat body stays explicit and streaming is lossless; rejection never retries with Auto', async t => {
  const { run, seen, setCatalog } = await fixture(t)
  const body = { model: direct, stream: true, messages: [{ role: 'user', content: 'fixture' }], metadata: { agent_id: 'hint', subscription_only: true } }
  const ok = await run(['chat'], JSON.stringify(body))
  assert.equal(ok.status, 0, ok.stderr)
  assert.match(ok.stdout, /data: \[DONE\]/)
  assert.deepEqual(seen[0].body, body)
  setCatalog([auto])
  const rejected = await run(['chat'], JSON.stringify(body))
  assert.equal(rejected.status, 1)
  assert.match(rejected.stderr, /HTTP 404/)
  assert.equal(seen.length, 2)
  const absent = await run(['chat'], JSON.stringify({ messages: body.messages }))
  assert.equal(absent.status, 1)
  assert.equal(seen.length, 2)
  const bad = await run(['models'], '', { ROUTEWISE_API_KEY: '' })
  assert.equal(bad.status, 1)
  assert.equal(seen.length, 2)
})

test('Discovery errors emit no replacement config and do not follow redirects', async t => {
  const { run, seen, redirectModels } = await fixture(t)
  const denied = await run(['sync', 'opencode'], '', { ROUTEWISE_API_KEY: 'invalid-fixture-key' })
  assert.equal(denied.status, 1)
  assert.equal(denied.stdout, '')
  assert.match(denied.stderr, /HTTP 401/)
  redirectModels()
  const redirect = await run(['sync', 'hermes'])
  assert.equal(redirect.status, 1)
  assert.equal(redirect.stdout, '')
  assert.deepEqual(seen.map(r => r.path), ['/v1/models', '/v1/models'])
})

test('Codex and Claude stdio tool adapter performs live discovery and only explicitly selected text inference', async t => {
  const { child, seen, setCatalog } = await fixture(t)
  const proc = child(['mcp'])
  t.after(() => proc.kill())
  const lines = createInterface({ input: proc.stdout })[Symbol.asyncIterator]()
  let id = 0
  async function rpc(method, params) {
    proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: ++id, method, params }) + '\n')
    const response = JSON.parse((await lines.next()).value)
    assert.equal(response.id, id)
    return response.result
  }
  assert.equal((await rpc('initialize', { protocolVersion: '2025-06-18' })).protocolVersion, '2025-06-18')
  proc.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
  const tools = await rpc('tools/list', {})
  assert.deepEqual(tools.tools.map(tool => tool.name), ['routewise_models', 'routewise_chat'])
  async function call(name, args) { return rpc('tools/call', { name, arguments: args }) }
  const models = await call('routewise_models', {})
  assert.deepEqual(JSON.parse(models.content[0].text).data.map(m => m.id), ['auto', direct])
  const refused = await call('routewise_chat', { model: 'auto', prompt: 'fixture', metadata: { priority: 1 } })
  assert.equal(refused.isError, true)
  assert.equal(seen.length, 1)
  for (const model of [direct, 'auto']) {
    const reply = await call('routewise_chat', { model, prompt: 'fixture', subscription_only: true })
    assert.deepEqual(JSON.parse(reply.content[0].text), { model, text: 'ok' })
    assert.deepEqual(seen.at(-1).body, { model, messages: [{ role: 'user', content: 'fixture' }], metadata: { subscription_only: true } })
  }
  setCatalog([auto])
  assert.equal((await call('routewise_chat', { model: direct, prompt: 'fixture' })).isError, true)
  assert.equal(seen.filter(r => r.method === 'POST').length, 2)
  proc.stdin.end()
  assert.deepEqual(await once(proc, 'exit'), [0, null])
})
