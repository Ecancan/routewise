#!/usr/bin/env node
import { spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { isAbsolute, join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { parseArgs } from 'node:util'
import { readToken, safeOrigin, validateToken } from './connection.mjs'
import { isObject, mergeEntry, readObject } from './jsonc.mjs'
import { localFile, privateDirectory, saveFile } from './local-files.mjs'

const acpKinds = ['openidea', 'zed', 'jetbrains', 'acp']
const kinds = [...acpKinds, 'vscode', 'hermes', 'opencode', 'openai']
const usage = `Usage: node integrations/clients/setup.mjs --client <${kinds.join('|')}> --url <origin> [--dry-run|--apply|--test]
  --apply          Merge the supported local config or write a client export.
  --test           Check bearer model discovery and, for ACP targets, local ACP v1 startup.
  --dry-run        Show the plan without prompting, networking or writing (default).
  --model <id>     Choose an exact advertised ID for ACP and exports (otherwise prefer auto).
  --opencode-major <1|2>  Override OpenCode format detection.
  --token-stdin    Read a single token from a trusted pipe, not from command arguments.`

function argumentsForSetup() {
  const options = Object.fromEntries(['client', 'url', 'model', 'opencode-major'].map(key => [key, {type: 'string'}]))
  for (const key of ['help', 'dry-run', 'apply', 'test', 'token-stdin']) options[key] = {type: 'boolean'}
  let args
  try { args = parseArgs({options}).values } catch { throw new Error(usage) }
  if (args.help) return args
  const modes = ['dry-run', 'apply', 'test'].filter(key => args[key])
  if (modes.length > 1 || !kinds.includes(args.client) ||
      (args['opencode-major'] && (args.client !== 'opencode' || !['1', '2'].includes(args['opencode-major']))) ||
      (args['token-stdin'] && !args.apply && !args.test)) throw new Error(usage)
  args.url = safeOrigin(args.url)
  return args
}

function hiddenPrompt(origin) {
  const stdin = process.stdin
  if (!stdin.isTTY || !process.stderr.isTTY) throw new Error('Use a terminal for the hidden token prompt, or --token-stdin with a trusted pipe.')
  return new Promise((done, fail) => {
    const rawBefore = stdin.isRaw
    let value = ''
    const finish = error => {
      stdin.removeListener('data', receive)
      stdin.setRawMode(rawBefore)
      stdin.pause()
      process.stderr.write('\n')
      if (error) fail(error)
      else done(value)
    }
    const receive = data => {
      for (const ch of data.toString('utf8')) {
        if (ch === '\u0003' || ch === '\u0004') return finish(new Error('Setup cancelled.'))
        if (ch === '\r' || ch === '\n') return finish()
        if (ch === '\b' || ch === '\u007f') value = value.slice(0, -1)
        else value += ch
        if (value.length > 4096) return finish(new Error('Token is too long.'))
      }
    }
    process.stderr.write(`Routewise client token for ${origin} (input hidden): `)
    stdin.setRawMode(true)
    stdin.on('data', receive)
    stdin.resume()
  })
}

async function inputToken(args, path) {
  if (args['token-stdin']) {
    if (process.stdin.isTTY) throw new Error('--token-stdin requires a pipe; use the hidden prompt in a terminal.')
    let value = ''
    for await (const data of process.stdin) {
      value += data.toString('utf8')
      if (value.length > 4098) throw new Error('Token is too long.')
    }
    return validateToken(value.replace(/\r?\n$/, ''))
  }
  if (args.test) {
    try { return readToken(path) } catch (error) { if (error.code !== 'ENOENT') throw error }
  }
  return validateToken(await hiddenPrompt(args.url))
}

async function discover(origin, token) {
  let response
  try {
    response = await fetch(`${origin}/v1/models`, {
      headers: {Authorization: `Bearer ${token}`}, redirect: 'manual', signal: AbortSignal.timeout(8000),
    })
  } catch { throw new Error('Routewise model discovery failed. Check the origin, TLS and network reachability.') }
  if (!response.ok) {
    await response.body?.cancel()
    if (response.status >= 300 && response.status < 400) throw new Error('Routewise redirected model discovery; use the final trusted origin.')
    throw new Error(`Model discovery returned HTTP ${response.status}. Check the client token and server access.`)
  }
  let data
  try {
    const chunks = []
    let size = 0
    for await (const chunk of response.body) {
      size += chunk.length
      if (size > 2 * 1024 * 1024) throw new Error()
      chunks.push(chunk)
    }
    data = JSON.parse(Buffer.concat(chunks).toString('utf8')).data
  } catch { throw new Error('Invalid or oversized Routewise model discovery response.') }
  // IDs are also inserted in OpenCode configuration, where braces denote interpolation.
  if (!Array.isArray(data) || data.some(row => typeof row?.id !== 'string' || !/^[A-Za-z0-9._/:@+~-]{1,256}$/.test(row.id))) {
    throw new Error('Routewise returned an invalid model catalog.')
  }
  return [...new Set(data.map(row => row.id))]
}

function userPaths(kind, origin) {
  const home = realpathSync(homedir())
  const configRoot = isAbsolute(process.env.XDG_CONFIG_HOME || '') ? resolve(process.env.XDG_CONFIG_HOME) : join(home, '.config')
  const dataRoot = isAbsolute(process.env.XDG_DATA_HOME || '') ? resolve(process.env.XDG_DATA_HOME) : join(home, '.local', 'share')
  const root = join(dataRoot, 'routewise', 'clients', kind)
  const connectionDir = join(root, createHash('sha256').update(origin).digest('hex'))
  const openIDEA = process.platform === 'darwin' ? join(home, 'Library', 'Application Support') : configRoot
  const targets = {
    openidea: join(openIDEA, 'ai.l0ng.openidea', 'agents', 'routewise.toml'),
    zed: join(configRoot, 'zed', 'settings.json'),
    jetbrains: join(home, '.jetbrains', 'acp.json'),
    opencode: join(configRoot, 'opencode'),
  }
  return {root, connectionDir, target: targets[kind] ?? join(root, 'connection.json')}
}

const json = value => JSON.stringify(value, null, 2) + '\n'
const agent = dir => ({command: process.execPath, args: [join(dir, 'launch-acp.mjs')]})
const bridgeFiles = [
  ['launch-acp.mjs', './launch-acp.mjs'],
  ['connection.mjs', './connection.mjs'],
  ['routewise-acp.mjs', '../acp/routewise-acp.mjs'],
]
function writeBridge(dir, config) {
  for (const [name, source] of bridgeFiles) saveFile(join(dir, name), readFileSync(new URL(source, import.meta.url), 'utf8'))
  saveFile(join(dir, 'connection.json'), json(config))
}

async function probeBridge(token, origin, model, installedDir) {
  const dir = installedDir ?? mkdtempSync(join(realpathSync(tmpdir()), 'routewise-acp-probe-'))
  try {
    const tokenFile = join(dir, 'token')
    if (installedDir) {
      const config = localFile(join(dir, 'connection.json'))
      if (!config || bridgeFiles.some(([name]) => !localFile(join(dir, name)))) {
        throw new Error('The installed ACP adapter is incomplete. Run --apply again.')
      }
      const parsed = readObject(config.text, false)
      if (parsed.origin !== origin || parsed.tokenFile !== tokenFile) {
        throw new Error('The installed ACP adapter does not match this origin and token file. Run --apply again.')
      }
    } else {
      saveFile(tokenFile, token, {mode: 0o600})
      writeBridge(dir, {origin, tokenFile, model})
    }
    const spec = agent(dir)
    const env = {...process.env}
    for (const name of ['NODE_OPTIONS', 'ROUTEWISE_URL', 'ROUTEWISE_TOKEN', 'ROUTEWISE_TOKEN_FILE', 'ROUTEWISE_MODEL']) delete env[name]
    const child = spawn(spec.command, spec.args, {env, stdio: ['pipe', 'pipe', 'ignore']})
    const lines = createInterface({input: child.stdout})
    try {
      await new Promise((done, fail) => {
        const send = (id, method, params) => child.stdin.write(JSON.stringify({jsonrpc: '2.0', id, method, params}) + '\n')
        const stop = () => fail(new Error('Local ACP v1 handshake failed. Check the Node runtime and adapter files.'))
        const timer = setTimeout(stop, 5000)
        const settle = cb => (...args) => { clearTimeout(timer); cb(...args) }
        child.once('error', settle(stop))
        child.once('exit', settle(stop))
        child.stdin.on('error', settle(stop))
        lines.on('line', line => {
          let message
          try { message = JSON.parse(line) } catch { return settle(stop)() }
          if (message.jsonrpc !== '2.0' || message.error) return settle(stop)()
          if (message.id === 1 && message.result?.protocolVersion === 1) {
            send(2, 'session/new', {cwd: dir, mcpServers: []})
          } else if (message.id === 2 && message.result?.sessionId) settle(done)()
          else return settle(stop)()
        })
        send(1, 'initialize', {protocolVersion: 1, clientCapabilities: {}})
      })
    } finally {
      lines.close()
      child.stdin.destroy()
      child.kill('SIGKILL')
    }
  } finally { if (!installedDir) rmSync(dir, {recursive: true, force: true}) }
}

const tomlString = value => JSON.stringify(value).replaceAll('\u007f', '\\u007f')
const openIDEAFile = spec => `# Managed by Routewise client setup\nname = "Routewise"\ndriver = "acp"\ncommand = ${tomlString(spec.command)}\nargs = [${spec.args.map(tomlString).join(', ')}]\n`
const storageRef = path => `{file:${path}}`

function opencodePlan(dir, flag, config, root) {
  if (process.env.OPENCODE_CONFIG || process.env.OPENCODE_CONFIG_DIR || process.env.OPENCODE_CONFIG_CONTENT) {
    throw new Error('Custom OpenCode configuration override detected. Unset it to merge the global config.')
  }
  const normal = join(dir, 'opencode.json')
  const commented = join(dir, 'opencode.jsonc')
  const a = localFile(normal), b = localFile(commented)
  if (a && b) throw new Error('Both opencode.json and opencode.jsonc exist; choose one global config before applying.')
  const target = b ? commented : normal
  const before = b ?? a
  const old = readObject(before?.text ?? '{}')
  const version = () => {
    if (Object.hasOwn(old, 'provider') && Object.hasOwn(old, 'providers')) throw new Error('Mixed OpenCode schemas; resolve before applying.')
    if (Object.hasOwn(old, 'provider')) return '1'
    if (Object.hasOwn(old, 'providers')) return '2'
    const probe = spawnSync('opencode', ['--version'], {encoding: 'utf8', timeout: 2000, maxBuffer: 4096})
    return probe.status === 0 ? `${probe.stdout}\n${probe.stderr}`.match(/(?:^|\s)v?([12])\.\d+\.\d+\b/)?.[1] : undefined
  }
  const major = flag ?? version()
  if (!major) throw new Error('OpenCode major version unknown. Install OpenCode or supply --opencode-major 1|2.')
  const [map, pkg, opts] = major === '1' ? ['provider', 'npm', 'options'] : ['providers', 'package', 'settings']
  if (Object.hasOwn(old, map === 'provider' ? 'providers' : 'provider')) throw new Error('Requested OpenCode major does not match the global config.')
  if (/[{}\r\n]/.test(config.tokenFile)) throw new Error('OpenCode token reference requires a path without braces or newlines.')
  const existing = Object.hasOwn(old, map) ? old[map] : {}
  if (!isObject(existing)) throw new Error('OpenCode provider list is not an object.')
  const previous = existing.routewise
  if (Object.hasOwn(existing, 'routewise') && (!isObject(previous) ||
      !previous[opts]?.apiKey?.startsWith?.(storageRef(join(root, '') + '/').slice(0, -1)))) {
    throw new Error('The existing Routewise provider is not managed by this installer; back it up and rename it first.')
  }
  const same = previous?.[opts]?.baseURL === config.baseURL ? previous : undefined
  const models = Object.fromEntries(config.models.map(id => [id, {
    name: id, ...(Object.hasOwn(same?.models ?? {}, id) ? same.models[id] : {}),
  }]))
  const value = {...same, name: 'Routewise', [pkg]: major === '1' ? '@ai-sdk/openai-compatible' : '@opencode/ai/providers/openai-compatible',
    [opts]: {...same?.[opts], baseURL: config.baseURL, apiKey: storageRef(config.tokenFile)}, models}
  return {target, before, text: mergeEntry(before?.text ?? '{}\n', map, 'routewise', value)}
}

function idePlan(kind, target, spec, root) {
  const before = localFile(target)
  if (kind === 'openidea') {
    if (before) {
      const oldPath = before.text.match(/^args = \[(.+)\]\n$/m)?.[1]
      const oldCommand = before.text.match(/^command = (.+)$/m)?.[1]
      let owned = false
      try {
        const old = {command: JSON.parse(oldCommand), args: [JSON.parse(oldPath)]}
        owned = old.args[0].startsWith(root + '/') && before.text === openIDEAFile(old)
      } catch { /* Not an intact generated registration. */ }
      if (!owned) throw new Error('Existing Routewise OpenIDEA registration is not installer-managed; back it up and rename it first.')
    }
    return {target, before, text: openIDEAFile(spec)}
  }
  const old = readObject(before?.text ?? '{}', kind === 'zed')
  const registry = Object.hasOwn(old, 'agent_servers') ? old.agent_servers : {}
  if (!isObject(registry)) throw new Error('ACP agent_servers is not an object.')
  const previous = registry.routewise
  if (Object.hasOwn(registry, 'routewise') && !previous?.args?.[0]?.startsWith?.(root + '/')) {
    throw new Error('Existing Routewise ACP registration is not installer-managed; back it up and rename it first.')
  }
  const value = { ...previous, ...(kind === 'zed' ? {type: 'custom'} : {}), ...spec }
  return {target, before, text: mergeEntry(before?.text ?? '{}\n', 'agent_servers', 'routewise', value)}
}

async function main() {
  const args = argumentsForSetup()
  if (args.help) return console.log(usage)
  if (!['linux', 'darwin'].includes(process.platform) || Number(process.versions.node.split('.')[0]) < 22) {
    throw new Error('Client setup requires Node.js 22+ on macOS or Linux.')
  }
  const kind = args.client
  const acp = acpKinds.includes(kind)
  const {root, connectionDir, target} = userPaths(kind, args.url)
  const tokenFile = join(connectionDir, 'token')
  if (!args.test && !args.apply) {
    return console.log(json({client: kind, origin: args.url, target, tokenFile, ...(acp ? {agent: agent(connectionDir)} : {}), applied: false}).trimEnd())
  }

  const token = await inputToken(args, tokenFile)
  const models = await discover(args.url, token)
  if (args.model && !models.includes(args.model)) throw new Error('Requested model was not advertised for this token.')
  const model = args.model ?? (models.includes('auto') ? 'auto' : models[0])
  if (args.test) {
    const installed = acp && !args['token-stdin'] && localFile(tokenFile)
    if (acp) await probeBridge(token, args.url, model, installed ? connectionDir : undefined)
    return console.log(`Authenticated model discovery succeeded (${models.length} model${models.length === 1 ? '' : 's'}).${acp ? ' ACP v1 handshake and session initialization succeeded.' : ''} No inference was sent.`)
  }
  if (!model) throw new Error('The token has no advertised models. Check its access in Routewise before installing.')

  const config = {client: kind, origin: args.url, baseURL: `${args.url}/v1`, models, model, tokenFile}
  if (acp) {
    config.agent = agent(connectionDir)
    config.agent.env = {ROUTEWISE_URL: config.origin, ROUTEWISE_TOKEN_FILE: tokenFile, ROUTEWISE_MODEL: model}
  }
  if (kind === 'vscode') Object.assign(config, {extension: 'saoudrizwan.claude-dev', provider: 'OpenAI Compatible'})
  const spec = agent(connectionDir)
  const plan = kind === 'opencode' ? opencodePlan(target, args['opencode-major'], config, root)
    : ['openidea', 'zed', 'jetbrains'].includes(kind) ? idePlan(kind, target, spec, root)
    : {target, before: localFile(target), text: json(config)}
  const alias = join(root, 'model-alias.yaml')
  const beforeAlias = kind === 'hermes' ? localFile(alias) : undefined
  privateDirectory(root)
  privateDirectory(connectionDir)
  // Refuse to silently repair unowned, symlinked or previously exposed credentials.
  if (localFile(tokenFile)) readToken(tokenFile)
  saveFile(tokenFile, token, {mode: 0o600})
  if (acp) writeBridge(connectionDir, config)
  if (kind === 'hermes') saveFile(alias,
    `model_aliases:\n  routewise-client:\n    provider: custom\n    model: ${JSON.stringify(model)}\n    base_url: ${JSON.stringify(config.baseURL)}\n    key_env: ROUTEWISE_CLIENT_API_KEY\n`,
    {before: beforeAlias, backup: true})
  saveFile(plan.target, plan.text, {before: plan.before, backup: true})
  console.log(`Routewise ${kind} setup saved at ${plan.target} (${models.length} advertised models). No default model changed.`)
}

main().catch(error => {
  // Runtime/socket errors can include payloads and paths. Only print our own messages.
  console.error(error instanceof Error && !error.code && !('cause' in error) && error.constructor === Error
    ? error.message : 'Routewise setup failed. Check local paths, file ownership and permissions.')
  process.exitCode = 1
})
