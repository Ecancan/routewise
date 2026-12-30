// Dependency-free, opt-in Orchestration client. Never writes installed configuration.
import { Buffer } from 'node:buffer'
import { createInterface } from 'node:readline'
import { Readable } from 'node:stream'
import { pipeline } from 'node:stream/promises'

class ClientError extends Error {}
const fail = message => { throw new ClientError(message) }
const record = value => value !== null && typeof value === 'object' && !Array.isArray(value)
const idOK = id => typeof id === 'string' && id.length > 0 && id.trim() === id
const safeMessage = err => err instanceof ClientError ? err.message : 'Routewise request or I/O failed'
const textResult = (value, isError = false) => ({ content: [{ type: 'text', text: JSON.stringify(value) }], ...(isError ? { isError } : {}) })

function endpoint() {
  let url
  try { url = new URL(process.env.ROUTEWISE_BASE_URL || 'http://127.0.0.1:8766') }
  catch { fail('Invalid ROUTEWISE_BASE_URL') }
  const path = url.pathname.replace(/\/+$/, '')
  const loopback = ['127.0.0.1', '[::1]', 'localhost'].includes(url.hostname)
  if ((url.protocol !== 'https:' && !(loopback && url.protocol === 'http:')) ||
      url.username || url.password || url.search || url.hash || !['', '/v1'].includes(path)) {
    fail('Use a Routewise HTTPS origin (HTTP only for loopback), with optional /v1')
  }
  return `${url.origin}/v1`
}

async function request(route, body) {
  const key = process.env.ROUTEWISE_API_KEY
  if (!key || /\s/.test(key)) fail('Set ROUTEWISE_API_KEY using the client bearer')
  const response = await fetch(endpoint() + route, {
    headers: { Authorization: `Bearer ${key}`, ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}) },
    ...(body !== undefined ? { method: 'POST', body: JSON.stringify(body) } : {}),
    redirect: 'error', cache: 'no-store', signal: AbortSignal.timeout(body === undefined ? 15_000 : 300_000),
  })
  if (!response.ok) {
    await response.body?.cancel()
    fail(`Routewise HTTP ${response.status}`)
  }
  return response
}

async function models() {
  const result = await (await request('/models')).json()
  if (result?.object !== 'list' || !Array.isArray(result.data) ||
      result.data.some(m => !record(m) || !idOK(m.id)) ||
      new Set(result.data.map(m => m.id)).size !== result.data.length) fail('Invalid Routewise catalog')
  return result
}

function render(kind, { data }) {
  const api = endpoint()
  if (kind === 'hermes') return { model_aliases: Object.fromEntries(data.map(m => [
    // Hex is stable and case/normalization-safe in a picker; auto has a friendly alias.
    m.id === 'auto' ? 'rw-auto' : `rw-id-${Buffer.from(m.id).toString('hex')}`,
    { model: m.id, provider: 'custom', base_url: api, key_env: 'ROUTEWISE_API_KEY' },
  ])) }
  const entries = data.map(m => {
    const input = ['text', ...(Array.isArray(m.input_modalities) && m.input_modalities.includes('image') ? ['image'] : [])]
    const context = Number.isSafeInteger(m.context_length) && m.context_length > 0 ? m.context_length : 100_000
    return [m.id, {
      name: m.id === 'auto' ? 'Auto' : m.id,
      limit: { context, output: Math.min(context, 8192) },
      tool_call: m.supports_tools === true, attachment: input.includes('image'),
      modalities: { input, output: ['text'] },
    }]
  })
  return { provider: { routewise: {
    npm: '@ai-sdk/openai-compatible', name: 'Routewise',
    options: { baseURL: api, apiKey: '{env:ROUTEWISE_API_KEY}' }, models: Object.fromEntries(entries),
  } } }
}

const tools = [
  { name: 'routewise_models', description: 'Fetch the current Routewise list, including explicit direct IDs and Auto.',
    inputSchema: { type: 'object', properties: {}, additionalProperties: false }, annotations: { readOnlyHint: true, openWorldHint: true } },
  { name: 'routewise_chat', description: 'Send a text prompt to Routewise using exactly the selected catalog ID (auto for Auto). May incur inference cost. Does not execute tools.',
    inputSchema: { type: 'object', required: ['model', 'prompt'], additionalProperties: false,
      properties: { model: { type: 'string' }, prompt: { type: 'string' }, subscription_only: { type: 'boolean' } } } },
]

async function callTool(params) {
  const args = params?.arguments ?? {}
  if (!record(args)) fail('Invalid tool arguments')
  if (params?.name === 'routewise_models' && !Object.keys(args).length) return textResult(await models())
  if (params?.name !== 'routewise_chat' || Object.keys(args).some(k => !['model', 'prompt', 'subscription_only'].includes(k)) ||
      !idOK(args.model) || typeof args.prompt !== 'string' || !args.prompt.trim() ||
      (Object.hasOwn(args, 'subscription_only') && typeof args.subscription_only !== 'boolean')) fail('Invalid Routewise tool arguments')
  if (!(await models()).data.some(m => m.id === args.model)) fail('Selected model is not in the current catalog')
  const result = await (await request('/chat/completions', {
    model: args.model, messages: [{ role: 'user', content: args.prompt }],
    ...(Object.hasOwn(args, 'subscription_only') ? { metadata: { subscription_only: args.subscription_only } } : {}),
  })).json()
  const message = result?.choices?.[0]?.message
  if (result?.model !== args.model || typeof message?.content !== 'string' || message.tool_calls?.length || message.function_call) {
    fail('Expected a text completion for the selected model')
  }
  return textResult({ model: result.model, text: message.content })
}

async function serveMcp() {
  const lines = createInterface({ input: process.stdin, crlfDelay: Infinity })
  const send = (id, payload) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...payload }) + '\n')
  const error = (id, code, message) => send(id, { error: { code, message } })
  const versions = ['2024-11-05', '2025-03-26', '2025-06-18', '2025-11-25']
  let initialized = false
  for await (const line of lines) {
    let msg
    try { msg = JSON.parse(line) } catch { error(null, -32700, 'Parse error'); continue }
    if (!record(msg) || msg.jsonrpc !== '2.0' || typeof msg.method !== 'string') { error(null, -32600, 'Invalid request'); continue }
    const { id, method, params } = msg
    if (id === undefined) continue // Notifications do not initiate work.
    if (typeof id !== 'number' && typeof id !== 'string') { error(null, -32600, 'Invalid request ID'); continue }
    if (method === 'initialize') {
      initialized = true
      send(id, { result: { protocolVersion: versions.includes(params?.protocolVersion) ? params.protocolVersion : versions.at(-1),
        capabilities: { tools: {} }, serverInfo: { name: 'routewise', version: '1.0.0' } } })
    } else if (method === 'ping') send(id, { result: {} })
    else if (!initialized) error(id, -32002, 'Server not initialized')
    else if (method === 'tools/list') send(id, { result: { tools } })
    else if (method === 'tools/call') {
      try { send(id, { result: await callTool(params) }) }
      catch (err) { send(id, { result: textResult({ error: safeMessage(err) }, true) }) }
    } else error(id, -32601, 'Method not found')
  }
}

async function main([command, kind, ...rest]) {
  const print = value => process.stdout.write(JSON.stringify(value, null, 2) + '\n')
  if (command === 'models' && kind === undefined) return print(await models())
  if (command === 'sync' && ['hermes', 'opencode'].includes(kind) && !rest.length) return print(render(kind, await models()))
  if (command === 'mcp' && kind === undefined) return serveMcp()
  if (command === 'chat' && (kind === undefined || ['--show-orchestration-id', '--show-swarm-id'].includes(kind)) && !rest.length) {
    let body
    try { body = JSON.parse(await new Response(Readable.toWeb(process.stdin)).text()) }
    catch { fail('Supply one Chat Completions JSON body on stdin') }
    if (!record(body) || !idOK(body.model) || !Array.isArray(body.messages) || !body.messages.length) fail('Explicit model and nonempty messages required')
    const response = await request('/chat/completions', body)
    const orchestrationId = response.headers.get('x-routewise-orchestration') ?? response.headers.get('x-routewise-swarm')
    if (kind && /^[0-9a-f]{32}$/.test(orchestrationId ?? '')) {
      const header = kind === '--show-swarm-id' ? 'X-Routewise-Swarm' : 'X-Routewise-Orchestration'
      console.error(`${header}: ${orchestrationId}`)
    }
    await pipeline(Readable.fromWeb(response.body), process.stdout)
    return
  }
  fail('Usage: client.mjs models | sync {hermes|opencode} | chat [--show-orchestration-id] < request.json | mcp')
}

try { await main(process.argv.slice(2)) }
catch (err) { console.error(safeMessage(err)); process.exitCode = 1 }
