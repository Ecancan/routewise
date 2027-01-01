import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { chmod, mkdir, mkdtemp, readdir, readFile, realpath, rm, stat, symlink, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'

const setup = fileURLToPath(new URL('./setup.mjs', import.meta.url))
const ids = ['auto', 'provider/vendor/model']
const token = randomUUID()
const bearer = `Bearer ${token}`

async function fixture(t) {
  const home = await mkdtemp(join(await realpath(tmpdir()), 'rw37-home-'))
  const hits = []
  const server = createServer(async (req, res) => {
    hits.push(req.url)
    const reply = (status, json) => res.writeHead(status, {'content-type': 'application/json'}).end(JSON.stringify(json))
    if (req.headers.authorization !== bearer) return reply(401, {secret: token})
    if (req.url === '/v1/models') return reply(200, {data: ids.map(id => ({id}))})
    if (req.url === '/v1/chat/completions' && req.headers['x-routewise-bridge'] === 'acp') {
      const chunks = []
      for await (const part of req) chunks.push(part)
      const body = JSON.parse(Buffer.concat(chunks))
      if (body.model === 'auto' && body.messages.at(-1)?.content === 'fixture') {
        assert.equal(body.messages[0]?.role, 'system')
        assert.match(body.messages[0].content, /Routewise ACP/)
        assert.match(body.messages[0].content, /Working directory:/)
        return reply(200, {choices: [{message: {content: 'fixture response'}}]})
      }
    }
    return reply(400, {})
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const origin = `http://127.0.0.1:${server.address().port}`
  const env = {HOME: home, XDG_CONFIG_HOME: join(home, 'cfg'), XDG_DATA_HOME: join(home, 'data'), HERMES_HOME: join(home, 'hermes')}
  t.after(async () => {
    server.closeAllConnections()
    await new Promise(resolve => server.close(resolve))
    await rm(home, {recursive: true, force: true})
  })
  return {home, origin, hits, env, run: (kind, flags, url = origin, input) => call(env, kind, url, flags, input)}
}

function call(env, kind, origin, flags, input) {
  const args = [setup, '--client', kind, '--url', origin, ...flags]
  assert.ok(!args.includes(token))
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, args, {env, timeout: 12_000})
    let out = '', err = ''
    child.stdout.on('data', x => { out += x })
    child.stderr.on('data', x => { err += x })
    child.stdin.on('error', reject)
    child.on('error', reject)
    child.on('close', code => {
      if ((out + err).includes(token)) return reject(new Error('Installer output leaked the fixture token'))
      resolve({code, out, err})
    })
    child.stdin.end(input)
  })
}

const apply = ['--apply', '--token-stdin']
const testMode = ['--test', '--token-stdin']
const input = () => `${token}\n`
const configJson = async path => JSON.parse(await readFile(path, 'utf8'))
const put = async (path, text) => {
  await mkdir(dirname(path), {recursive: true})
  await writeFile(path, text)
}
const ok = result => assert.equal(result.code, 0, result.err)
async function paths(root) { return (await readdir(root, {recursive: true})).sort() }

function acpTurn(t, registration, env) {
  const child = spawn(registration.command, registration.args, {env, timeout: 8_000})
  t.after(() => child.kill())
  return new Promise((resolve, reject) => {
    const tx = (id, method, params) => child.stdin.write(JSON.stringify({jsonrpc: '2.0', id, method, params}) + '\n')
    child.stdin.on('error', reject)
    child.on('error', reject)
    child.on('close', code => reject(new Error(`ACP subprocess closed: ${code}`)))
    const lines = createInterface({input: child.stdout})
    let seen = ''
    lines.on('line', line => {
      try {
        const msg = JSON.parse(line)
        if (msg.error) throw Error('ACP returned an error')
        if (msg.id === 1) {
          assert.equal(msg.result.protocolVersion, 1)
          tx(2, 'session/new', {cwd: env.HOME, mcpServers: []})
        }
        if (msg.id === 2) tx(3, 'session/prompt', {sessionId: msg.result.sessionId, prompt: [{type: 'text', text: 'fixture'}]})
        if (msg.method === 'session/update') seen += msg.params.update.content.text
        if (msg.id === 3) {
          assert.equal(msg.result.stopReason, 'end_turn')
          assert.equal(seen, 'fixture response')
          child.stdin.end()
          resolve()
        }
      } catch (error) { reject(error) }
    })
    tx(1, 'initialize', {protocolVersion: 1, clientCapabilities: {}})
  })
}

test('dry-run makes no network request or HOME write', async t => {
  const f = await fixture(t)
  ok(await f.run('openidea', ['--dry-run'], 'https://routewise.example'))
  assert.deepEqual(await readdir(f.home), [])
  assert.deepEqual(f.hits, [])
})

test('ACP test authenticates discovery and completes an actual v1 stdio handshake without installation', async t => {
  const f = await fixture(t)
  const result = await f.run('acp', testMode, f.origin, input())
  ok(result)
  assert.match(result.out, /ACP v1 handshake/)
  // Both installer and session/new independently verify the scoped catalog.
  assert.deepEqual(f.hits, ['/v1/models', '/v1/models'])
  assert.deepEqual(await readdir(f.home), [])
})

test('unauthorized response bodies are not echoed and nothing is installed', async t => {
  const f = await fixture(t)
  const result = await f.run('openai', apply, f.origin, 'denied\n')
  assert.equal(result.code, 1)
  assert.match(result.err, /HTTP 401/)
  assert.deepEqual(await readdir(f.home), [])
})

test('credentials, path, query, fragment and cleartext remote origins fail before networking', async t => {
  const f = await fixture(t)
  for (const url of ['http://example.org', 'https://user:pass@example.org', f.origin + '/v1', f.origin + '/?', f.origin + '/#', 'http://127.1:8766', 'https://routewise.example\\']) {
    const result = await f.run('openai', testMode, url, input())
    assert.equal(result.code, 1)
    assert.match(result.err, /origin/i)
  }
  assert.deepEqual(f.hits, [])
})

test('redirects are rejected even on the same origin', async t => {
  let destination = 0
  const server = createServer((req, res) => {
    if (req.url === '/v1/models') return res.writeHead(307, {location: '/destination'}).end()
    destination++
    return res.writeHead(200).end('{"data":[]}')
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  t.after(() => new Promise(resolve => server.close(resolve)))
  const f = await fixture(t)
  const result = await f.run('openai', testMode, `http://127.0.0.1:${server.address().port}`, input())
  assert.equal(result.code, 1)
  assert.equal(destination, 0)
  assert.match(result.err, /redirect/i)
})

test('Zed merges JSONC, backs up bytes, and relaunches the idempotent local installation', async t => {
  const f = await fixture(t)
  const config = join(f.env.XDG_CONFIG_HOME, 'zed', 'settings.json')
  const before = '{\n  // keep { comments }\n  "theme": "https://test.example/*",\n  "agent_servers": {"another": {"type": "registry"},},\n}\n'
  await put(config, before)
  ok(await f.run('zed', apply, f.origin, input()))
  const after = await readFile(config, 'utf8')
  assert.ok(after.includes('// keep { comments }'))
  assert.ok(after.includes('https://test.example/*'))
  assert.ok(after.includes('"another": {"type": "registry"}'))
  const tree = await paths(f.home)
  const backup = tree.find(p => p.startsWith('cfg/zed/settings.json.routewise-') && p.endsWith('.bak'))
  assert.ok(backup)
  assert.equal(await readFile(join(f.home, backup), 'utf8'), before)
  assert.equal((await stat(join(f.home, backup))).mode & 0o777, 0o600)
  const registration = JSON.parse(after.match(/"routewise":\s*(\{[^}]+\})/)[1])
  assert.equal(registration.type, 'custom')
  assert.ok(registration.args[0].startsWith(f.env.XDG_DATA_HOME))
  const tokenPath = tree.find(p => p.endsWith('/token'))
  assert.equal((await stat(join(f.home, tokenPath))).mode & 0o777, 0o600)
  assert.equal((await stat(dirname(join(f.home, tokenPath)))).mode & 0o777, 0o700)
  assert.equal(await readFile(join(f.home, tokenPath), 'utf8'), token)
  assert.ok(!after.includes(token))
  ok(await f.run('zed', apply, f.origin, input()))
  assert.deepEqual(await paths(f.home), tree)
  assert.equal(await readFile(config, 'utf8'), after)
  ok(await f.run('zed', ['--test']))
  await acpTurn(t, registration, {...f.env, ROUTEWISE_URL: 'https://wrong.example', ROUTEWISE_TOKEN_FILE: '/wrong'})
  await rm(registration.args[0])
  const missing = await f.run('zed', ['--test'])
  assert.equal(missing.code, 1)
  assert.match(missing.err, /installed ACP adapter/i)
  ok(await f.run('zed', apply, f.origin, input()))
  await chmod(join(f.home, tokenPath), 0o644)
  assert.equal((await f.run('zed', ['--test'])).code, 1)
})

test('invalid config or a symlink refuses before persistent credential writes', async t => {
  const f = await fixture(t)
  const config = join(f.env.XDG_CONFIG_HOME, 'zed', 'settings.json')
  await put(config, '{"agent_servers": []}')
  assert.equal((await f.run('zed', apply, f.origin, input())).code, 1)
  assert.equal(await readFile(config, 'utf8'), '{"agent_servers": []}')
  assert.equal((await paths(f.home)).some(p => p.endsWith('/token')), false)
  await rm(config)
  const sentinel = join(f.home, 'untouched')
  await writeFile(sentinel, '{}')
  await symlink(sentinel, config)
  assert.equal((await f.run('zed', apply, f.origin, input())).code, 1)
  assert.equal(await readFile(sentinel, 'utf8'), '{}')
})

test('OpenIDEA TOML and JetBrains JSON use documented stdio registrations', async t => {
  const f = await fixture(t)
  ok(await f.run('openidea', apply, f.origin, input()))
  const folder = process.platform === 'darwin' ? join(f.home, 'Library/Application Support') : f.env.XDG_CONFIG_HOME
  const toml = await readFile(join(folder, 'ai.l0ng.openidea/agents/routewise.toml'), 'utf8')
  assert.match(toml, /^driver = "acp"$/m)
  const command = JSON.parse(toml.match(/^command = (.+)$/m)[1])
  const args = JSON.parse(toml.match(/^args = (.+)$/m)[1])
  assert.equal(command, process.execPath)
  assert.ok(args[0].startsWith(f.env.XDG_DATA_HOME))
  assert.ok(!toml.includes(token))
  await acpTurn(t, {command, args}, f.env)
  const jb = join(f.home, '.jetbrains', 'acp.json')
  await put(jb, '{"default_mcp_settings": {"use_idea_mcp": true}, "agent_servers": {"other": {"command": "x"}}}')
  ok(await f.run('jetbrains', apply, f.origin, input()))
  const saved = await configJson(jb)
  assert.equal(saved.default_mcp_settings.use_idea_mcp, true)
  assert.equal(saved.agent_servers.other.command, 'x')
  await acpTurn(t, saved.agent_servers.routewise, f.env)
})

test('OpenCode merges v1 and v2 provider shapes and preserves the default', async t => {
  for (const major of ['1', '2']) {
    const f = await fixture(t)
    const key = major === '1' ? 'provider' : 'providers'
    const options = major === '1' ? 'options' : 'settings'
    const config = join(f.env.XDG_CONFIG_HOME, 'opencode', 'opencode.json')
    await put(config, JSON.stringify({model: 'other/original', [key]: {other: {name: 'Other'}}}))
    ok(await f.run('opencode', [...apply, '--opencode-major', major], f.origin, input()))
    const saved = await configJson(config)
    assert.equal(saved.model, 'other/original')
    assert.equal(saved[key].other.name, 'Other')
    const rw = saved[key].routewise
    assert.deepEqual(Object.keys(rw.models), ids)
    assert.equal(rw[options].baseURL, `${f.origin}/v1`)
    const ref = rw[options].apiKey.match(/^\{file:(.+)\}$/)[1]
    assert.equal(await readFile(ref, 'utf8'), token)
  }
})

test('generic ACP, OpenAI, Hermes and VS Code Cline exports are usable without inline secrets', async t => {
  const f = await fixture(t)
  for (const kind of ['acp', 'openai', 'hermes', 'vscode']) {
    ok(await f.run(kind, apply, f.origin, input()))
    const exportPath = join(f.env.XDG_DATA_HOME, 'routewise', 'clients', kind, 'connection.json')
    const manifest = await configJson(exportPath)
    assert.equal(manifest.origin, f.origin)
    assert.equal(manifest.baseURL, `${f.origin}/v1`)
    assert.deepEqual(manifest.models, ids)
    assert.equal(await readFile(manifest.tokenFile, 'utf8'), token)
    assert.ok(!(await readFile(exportPath, 'utf8')).includes(token))
    if (kind === 'vscode') assert.equal(manifest.extension, 'saoudrizwan.claude-dev')
    if (kind === 'hermes') {
      const yaml = await readFile(join(dirname(exportPath), 'model-alias.yaml'), 'utf8')
      assert.match(yaml, /model_aliases:[\s\S]*provider: custom[\s\S]*key_env: ROUTEWISE_CLIENT_API_KEY/)
      assert.ok(!yaml.includes(token))
      assert.ok(!(await paths(f.home)).some(p => p.startsWith('hermes/')))
    }
    if (kind === 'acp') await acpTurn(t, manifest.agent, f.env)
  }
})
