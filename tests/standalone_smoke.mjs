// Run the real binary against isolated mock APIs or a fake CLI, without Hermes.
// Run: `cargo build --release && node --test tests/standalone_smoke.mjs`
import assert from 'node:assert/strict'
import { execFile, spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdtempSync, mkdirSync, readdirSync, readFileSync, writeFileSync, rmSync, statSync } from 'node:fs'
import { createInterface } from 'node:readline'
import { Readable } from 'node:stream'
import http from 'node:http'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { managedKey, dashboardEnv, dashboardSession, waitForRoutewise } from './dashboard_fixture.mjs'

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const BIN = process.env.ROUTEWISE_BIN || join(ROOT, 'target/release/routewise')
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

function runClient(origin, key, args, body, entry = 'integrations/orchestration/client.mjs') {
  return new Promise((resolve, reject) => {
    const proc = execFile(process.execPath, [join(ROOT, entry), ...args], {
      env: { ROUTEWISE_BASE_URL: origin, ROUTEWISE_API_KEY: key },
    }, (err, stdout, stderr) => err ? reject(new Error(stderr)) : resolve({ stdout, stderr }))
    proc.stdin.end(body === undefined ? undefined : JSON.stringify(body))
  })
}

function startMock({ failModel, failSeed, accountModels, catalogModels } = {}) {
  const seen = []
  const server = http.createServer((req, res) => {
    let raw = ''
    req.on('data', (c) => (raw += c))
    req.on('end', () => {
      const body = raw ? JSON.parse(raw) : null
      seen.push({ method: req.method, url: req.url, headers: req.headers, body })
      res.setHeader('content-type', 'application/json')
      if (failModel && body?.model === failModel && (failSeed === undefined || body.seed === failSeed)) {
        res.statusCode = 429
        res.end(JSON.stringify({ error: { message: 'test quota exceeded' } }))
        return
      }
      if (req.url === '/v1/models/user' && accountModels) {
        res.end(JSON.stringify({ data: accountModels() }))
      } else if (req.url === '/v1/models' && catalogModels) {
        res.end(JSON.stringify({ data: catalogModels() }))
      } else if (req.url.startsWith('/v1/benchmarks?') && catalogModels) {
        res.end(JSON.stringify({ data: [] }))
      } else if (req.url === '/v1/chat/completions') {
        if (body.seed === 931) {
          const timer = setTimeout(() => res.end(JSON.stringify({ model: body.model,
            choices: [{ message: { role: 'assistant', content: 'too late' } }] })), 2500)
          res.on('close', () => clearTimeout(timer))
          return
        }
        if (body.stream) {
          res.setHeader('content-type', 'text/event-stream')
          const reportedModel = body.seed === 123 ? 'fixture/substitution' : body.model
          res.write(`data: ${JSON.stringify({ id: 'fixture', model: reportedModel, choices: [{ index: 0, delta: { content: 'live' }, finish_reason: 'stop' }], usage: { prompt_tokens: 3, completion_tokens: 2 } })}\n\n`)
          res.end(body.seed === 124 ? '' : 'data: [DONE]\n\n')
          return
        }
        if (body.seed === 555) {
          setTimeout(() => res.end(JSON.stringify({model:body.model, choices:[{message:{role:'assistant',content:'late'}}]})), 750)
          return
        }
        const marker = body.tools?.find(t => t.function.name === 'mcp__client__marker')
        const choice = marker ? { index: 0, finish_reason: 'tool_calls', message: {
          role: 'assistant', content: null, tool_calls: [{ id: 'marker-1', type: 'function', function: { name: marker.function.name, arguments: '{}' } }],
        } } : { index: 0, message: { role: 'assistant', content: 'openai-mock-ok' }, finish_reason: 'stop' }
        res.end(JSON.stringify({
          id: 'chatcmpl-mock', object: 'chat.completion', created: 1, model: body.model,
          choices: [choice],
          usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 },
        }))
      } else if (req.url === '/v1/messages') {
        const wantsTool = Array.isArray(body.tools) && body.tools.length > 0
        res.end(JSON.stringify({
          id: 'msg_mock', type: 'message', role: 'assistant', model: body.model,
          stop_reason: wantsTool ? 'tool_use' : 'end_turn',
          content: wantsTool
            ? [{ type: 'tool_use', id: 'toolu_1', name: body.tools[0].name, input: { city: 'Rome' } }]
            : [{ type: 'text', text: 'anthropic-mock-ok' }],
          usage: { input_tokens: 7, output_tokens: 4 },
        }))
      } else {
        res.statusCode = 404
        res.end('{}')
      }
    })
  })
  return new Promise((ok) => server.listen(0, '127.0.0.1', () => ok({ server, seen, port: server.address().port })))
}

async function boot({ route, env, pool = false, worker = false, configure = () => {} }) {
  const dir = mkdtempSync(join(process.env.ROUTEWISE_FIXTURE_TMP || tmpdir(), 'rw-standalone-'))
  const home = join(dir, 'home')
  const xdg = join(dir, 'xdg')
  const vars = join(dir, 'var')
  for (const d of [home, xdg, vars]) mkdirSync(d, { recursive: true })
  const cfg = JSON.parse(readFileSync(join(ROOT, 'data/routes.example.json'), 'utf8'))
  cfg.routing_mode = pool ? 'subscription_pool' : 'legacy'
  const seats = worker && route.provider !== 'anthropic' ? [{ provider: 'anthropic', model: 'claude-test' }, route] : [route]
  cfg.routes.subscription = seats
  cfg.claude_worker = { ...cfg.claude_worker, enabled: false }
  const runs = join(dir, 'worker-runs')
  const preflights = join(dir, 'worker-preflights')
  if (worker) {
    const binary = join(dir, 'fake-worker')
    writeFileSync(binary, `#!/bin/sh
if [ "$2" = "Reply OK" ]; then
  printf 'preflight\\n' >> "$HOME/../worker-preflights"
  printf '%s\\n' '{"type":"result","is_error":false,"result":"OK","session_id":"preflight"}'
  exit 0
fi
printf 'run\\n' >> "$HOME/../worker-runs"
/bin/cat >/dev/null
printf '%s\\n' '{"type":"result","is_error":false,"result":"vm-report","session_id":"test"}'
`, { mode: 0o700 })
    cfg.claude_worker = { enabled: true, binary, workdir: join(dir, 'vm'), workloads: ['general', 'coding', 'agentic'], min_difficulty: 'simple', pool_with_tools: true }
    cfg.decision_backends = [cfg.decision_backends[0]]
    writeFileSync(runs, '')
    writeFileSync(preflights, '')
  }
  if (pool) {
    cfg.pool = { ...cfg.pool, subscriptions: seats.map(({ provider }) => ({ provider, credential: provider })),
      target_share: Object.fromEntries(seats.map(({ provider }) => [provider, 1 / seats.length])) }
    writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: seats.map(seat => ({
      ...seat, quality: { general: seat.provider === 'anthropic' ? 1 : 0.9 }, quota_cost: 0.5,
    })) }))
  }
  configure(cfg, vars)
  writeFileSync(join(vars, 'routes.json'), JSON.stringify(cfg))
  // An empty PATH: no codex, no claude, no opencode, no hermes.
  const base = { HOME: home, XDG_CONFIG_HOME: xdg, ROUTEWISE_VAR_DIR: vars, ROUTEWISE_ROOT: ROOT, PATH: join(dir, 'empty-bin') }
  const full = { ...base, ...dashboardEnv, ...env }
  const tok = spawnSync(BIN, ['setup-token'], { env: full })
  assert.equal(tok.status, 0, String(tok.stderr))
  const port = 20000 + Math.floor(Math.random() * 20000)
  const child = spawn(BIN, ['serve', '--port', String(port)], { env: full, stdio: ['ignore', 'ignore', 'pipe'] })
  let logs = ''
  child.stderr.on('data', chunk => { logs = (logs + chunk).slice(-8192) })
  const stop = () => { child.kill(); rmSync(dir, { recursive: true, force: true }) }
  let session, token
  try {
    const origin = `http://127.0.0.1:${port}`
    await waitForRoutewise(child, origin)
    session = await dashboardSession(origin)
    token = await managedKey(origin, session)
  } catch (error) {
    stop()
    throw error
  }
  const ask = (extra = {}, session = `s-${Math.random()}`, signal) => fetch(`http://127.0.0.1:${port}/v1/chat/completions`, {
    signal,
    method: 'POST',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json', 'x-routewise-session': session },
    body: JSON.stringify({ model: 'auto', messages: [{ role: 'user', content: 'Say hi' }], ...extra }),
  })
  const models = (query = '', auth = true) => fetch(`http://127.0.0.1:${port}/v1/models${query}`, {
    headers: auth ? { authorization: `Bearer ${token}` } : {},
  })

  const activity = async () => {
    const origin = `http://127.0.0.1:${port}`
    const response = await fetch(origin + '/api/activity', { headers: session })
    assert.equal(response.status, 200)
    return response.json()
  }
  const client = (args, body) => runClient(`http://127.0.0.1:${port}`, token, args, body)
  return { ask, models, client, session, token, stop, logs: () => logs, origin: `http://127.0.0.1:${port}`, env: full, activity, account: async () => session, workerRuns: () => readFileSync(runs, 'utf8'), workerPreflights: () => readFileSync(preflights, 'utf8') }
}

test('native Codex PNG is opt-in, scoped and single use', async t => {
  const bin = mkdtempSync(join(tmpdir(), 'rw-png-'))
  t.after(() => rmSync(bin, { recursive: true, force: true }))
  const dir = join(bin, 'generated_images', 'thread')
  mkdirSync(dir, { recursive: true })
  const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', 'base64')
  writeFileSync(join(dir, 'img.png'), png)
  writeFileSync(join(bin, 'codex'), `#!${process.execPath}
    if (process.argv[2] === 'login') { console.log('Logged in'); process.exit(0) }
    const send = event => console.log(JSON.stringify(event))
    require('node:readline').createInterface({input:process.stdin}).on('line', line => {
      const {id,method} = JSON.parse(line)
      if (!id) return
      const results = {'account/read':{account:{type:'chatgpt'}},'thread/start':{thread:{id:'thread'},model:'gpt-test'},'turn/start':{turn:{id:'turn'}}}
      send({id,result:results[method] || {}})
      if (method !== 'turn/start') return
      const mode = require('node:fs').readFileSync(process.env.CODEX_HOME+'/mode','utf8')
      const savedPath = process.env.CODEX_HOME+'/generated_images/thread/img.png'
      const item = {type:'imageGeneration',status:mode==='failed'?'failed':'completed',savedPath}
      const items = [{type:'agentMessage',phase:'final_answer',text:'Done'}]
      if (mode==='terminal') items.push(item)
      if (mode!=='text' && mode!=='terminal') send({method:'item/completed',params:{turnId:mode==='foreign'?'other':'turn',item}})
      send({method:'turn/completed',params:{turn:{id:'turn',status:'completed',items}}})
    })
  `, {mode:0o700})
  const rw = await boot({route:{provider:'openai-codex',model:'gpt-test'},env:{PATH:bin,CODEX_HOME:bin}})
  t.after(rw.stop)
  const other = await managedKey(rw.origin, rw.session, {label:'Second'})
  for (const [i,mode] of ['native','text','foreign','failed','disabled','terminal'].entries()) {
    writeFileSync(join(bin,'mode'),mode)
    const nonce = String(i).repeat(64)
    const headers = {authorization:`Bearer ${rw.token}`, 'x-routewise-progress':nonce, 'x-routewise-session':'same', 'content-type':'application/json'}
    if (mode !== 'disabled') headers['x-routewise-images'] = 'png'
    const res = await fetch(rw.origin+'/v1/chat/completions',{method:'POST',headers,
      body:JSON.stringify({model:'auto',messages:[{role:'user',content:mode}]})})
    assert.equal(res.status,200)
    const expected = mode === 'native' || mode === 'terminal'
    assert.equal((await res.json()).choices[0].message.content, expected ? 'Done\n[[routewise-png]]' : 'Done')
    const get = (session='same', key=rw.token, scope=nonce) => fetch(rw.origin+'/v1/worker/image?session='+session,
      {headers:{authorization:`Bearer ${key}`,'x-routewise-progress':scope}})
    if (expected) {
      assert.equal((await get('other')).status,404)
      assert.equal((await get('same',other)).status,404)
      assert.equal((await get('same','invalid')).status,401)
      assert.equal((await get('same',rw.token,'a'.repeat(64))).status,404)
      const results = await Promise.all([get(),get()])
      assert.deepEqual(results.map(r=>r.status).sort(),[200,404])
      const ok = results.find(r=>r.ok)
      assert.equal(ok.headers.get('content-type'),'image/png')
      assert.equal(ok.headers.get('cache-control'),'no-store')
      assert.deepEqual(Buffer.from(await ok.arrayBuffer()),png)
    }
    assert.equal((await get()).status,404)
  }
})

test('ACP dashboard persists policy and gates bridge traffic', async t => {
  const mock = await startMock()
  t.after(() => mock.server.close())
  const rw = await boot({route:{provider:'openai-api',model:'fast'},env:{ROUTEWISE_OPENAI_API_KEY:'fixture',
    ROUTEWISE_OPENAI_BASE_URL:`http://127.0.0.1:${mock.port}/v1`}})
  t.after(rw.stop)
  const url = rw.origin+'/api/acp'
  const token = rw.token
  const auth = {authorization:`Bearer ${token}`}
  assert.equal((await fetch(url,{headers:auth})).status,401)
  const headers = {...rw.session,origin:rw.origin,'content-type':'application/json'}
  const save = policy => fetch(url,{method:'POST',headers,body:JSON.stringify(policy)})
  const ask = () => fetch(rw.origin+'/v1/chat/completions',{method:'POST', headers:{...auth,'content-type':'application/json','x-routewise-bridge':'acp'},body:JSON.stringify({model:'auto',messages:[{role:'user',content:'hi'}]})})
  assert.equal((await ask()).status,403)
  const policy = {enabled:true,'openai-codex':'auto','claude-code':'native'}
  assert.equal((await save({...policy,extra:'unknown'})).status,400)
  assert.equal((await save(policy)).status,200)
  const defaults = {enabled:true,allowed:[],blocked:[]}
  assert.deepEqual((await (await fetch(url,{headers})).json()).policy, {...policy, tools:defaults, mcp:[]})
  assert.equal((await ask()).status,200)
  const restricted = {...policy, tools:{enabled:true, allowed:['read_file','terminal'], blocked:['terminal']},
    mcp:[{name:'files', command:'npx', args:['-y','server-filesystem','/tmp']}]}
  assert.equal((await save(restricted)).status,200)
  const saved = await (await fetch(url,{headers})).json()
  assert.deepEqual(saved.policy, restricted)
  assert.ok(saved.available.includes('read_file') && saved.available.includes('shell'))
  assert.equal((await save({...policy, tools:{enabled:true, allowed:['bad name']}})).status,400)
  assert.equal((await save({...policy, mcp:[{name:'both', command:'x', url:'https://example.test'}]})).status,400)
  assert.equal((await save({...policy, tools:{enabled:true, allowed:[]}})).status,200)
  assert.equal((await save({...policy,enabled:false})).status,200)
  assert.equal((await ask()).status,403)
})

test('Auto Compress settings save an exact threshold and reject invalid writes atomically', async t => {
  const rw = await boot({ route: { provider: 'openai-api', model: 'fixture' }, configure(cfg) {
    cfg.context_compaction = { enabled: true, threshold: 0.612345, windows: { 'openai-api': 2000 } }
  } })
  t.after(rw.stop)
  const url = rw.origin + '/api/config'
  const account = rw.session
  const read = async () => (await (await fetch(url, { headers: account })).json()).context_compaction
  const write = (context_compaction, headers = account) => fetch(url, {
    method: 'POST', headers: { ...headers, origin: rw.origin, 'content-type': 'application/json' },
    body: JSON.stringify({ context_compaction }),
  })
  assert.equal((await fetch(url)).status, 401)
  assert.equal((await write({ enabled: false }, {})).status, 401)
  assert.equal((await read()).threshold, 0.612345)
  assert.equal((await write({ summarizer: null })).status, 200)
  for (const summarizer of [{}, 'auto', {provider:'anthropic',model:'bad'}, {provider:'openai-codex',model:'missing'}]) {
    assert.equal((await write({ summarizer })).status, 400)
  }
  assert.equal((await write({ enabled: false, threshold: 0.537125 })).status, 200)
  const config = { enabled: false, threshold: 0.537125, windows: { 'openai-api': 2000 } }
  assert.deepEqual(await read(), config)
  for (const invalid of [0.05, 1, '0.6', null, true]) {
    assert.equal((await write({ enabled: true, threshold: invalid })).status, 400)
  }
  for (const invalid of [{ enabled: 1 }, { windows: {} }, null]) {
    assert.equal((await write(invalid)).status, 400)
  }
  assert.deepEqual(await read(), config)
  assert.deepEqual(JSON.parse(readFileSync(join(rw.env.ROUTEWISE_VAR_DIR, 'routes.json'), 'utf8')).context_compaction, config)
})

test('Auto Compress records only new and rolling reductions and respects live settings', async t => {
  const mock = await startMock()
  t.after(() => mock.server.close())
  const rw = await boot({ route: { provider: 'openai-api', model: 'fixture' }, env: {
    ROUTEWISE_OPENAI_API_KEY: 'fixture', ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${mock.port}/v1`,
  }, configure(cfg) {
    cfg.context_compaction = { windows: { 'openai-api': 2000 } }
  } })
  t.after(rw.stop)
  const message = (role, content) => ({ role, content })
  const exchange = () => [message('user', 'private-synthetic-transcript '.repeat(120)), message('assistant', 'A'.repeat(1900))]
  const messages = [...exchange(), ...exchange(), message('user', 'Continue')]
  const ask = async (messages, sid = 'private-synthetic-session') => {
    const response = await rw.ask({ messages }, sid)
    assert.equal(response.status, 200, await response.text())
    return mock.seen.at(-1).body.messages
  }
  assert.notDeepEqual(await ask(messages), messages)
  const first = await rw.activity()
  const firstRow = first.events.find(row => row.kind === 'compaction')
  assert.equal(firstRow?.reason, 'initial')
  assert.equal(firstRow.model, 'fixture')
  assert.equal(firstRow.compaction_threshold, 0.6)
  assert.equal(firstRow.compaction_method, 'extractive_fallback')
  assert.ok(firstRow.compaction_before_tokens > firstRow.compaction_after_tokens)
  assert.equal(firstRow.session, '')
  assert.equal(firstRow.cost_usd, null)
  assert.equal(firstRow.input_tokens, null)
  assert.doesNotMatch(JSON.stringify(firstRow), /private-synthetic|Context compaction:/)
  assert.notDeepEqual(await ask(messages), messages) // cached summary
  await ask([message('user', 'A'.repeat(6500))], 'no-removable-prefix')
  const rolling = [...messages, ...exchange(), ...exchange(), message('user', 'Continue again')]
  await ask(rolling)
  const second = await rw.activity()
  assert.deepEqual(second.events.filter(row => row.kind === 'compaction').map(row => row.reason), ['rolling', 'initial'])
  assert.equal(second.clients.reduce((count, row) => count + row.calls, 0), second.events.filter(row => row.kind === 'inference').length)
  const account = await rw.account()
  const set = async (enabled, threshold) => {
    const response = await fetch(rw.origin + '/api/config', {
      method: 'POST', headers: { ...account, origin: rw.origin, 'content-type': 'application/json' },
      body: JSON.stringify({ context_compaction: { enabled, threshold } }),
    })
    assert.equal(response.status, 200, await response.text())
  }
  await set(false, 0.537125)
  assert.deepEqual(await ask(rolling), rolling) // existing cache must be bypassed
  assert.deepEqual(await ask(messages, 'fresh-disabled'), messages)
  assert.equal((await rw.activity()).events.filter(row => row.kind === 'compaction').length, 2)
  await set(true, 0.537125)
  assert.notDeepEqual(await ask(messages, 'fresh-disabled'), messages)
  const rows = (await rw.activity()).events.filter(row => row.kind === 'compaction')
  assert.deepEqual(rows.map(row => row.compaction_threshold), [0.537125, 0.6, 0.6])
  const publicSummary = await (await fetch(rw.origin + '/api/activity/summary')).json()
  assert.equal(publicSummary.total, (await rw.activity()).events.filter(row => row.kind !== 'compaction').length)
})

test('shared admission survives disconnect, enforces budget and ranks seven profiles', async t => {
  const mock = await startMock()
  t.after(() => mock.server.close())
  const profiles = ['fast','quality','economy','coding','reasoning','worker','orchestrator']
  const rw = await boot({route:{provider:'openai-api',model:'fast'},env:{ROUTEWISE_OPENAI_API_KEY:'fixture',
    ROUTEWISE_OPENAI_BASE_URL:`http://127.0.0.1:${mock.port}/v1`}, configure(cfg,vars){
    cfg.matrix_refresh = {max_age_seconds:0}
    cfg.swarm = {scheduler:{max_concurrent:1,root_reserve:0,max_queue:0,agent:{max_tokens:6000,max_cost_microusd:15000}},
      profiles:Object.fromEntries(profiles.map(p=>['auto-'+p,{enabled:true}])),catalog:{allow:profiles.map(p=>'openai-api/'+p)}}
    const models = profiles.map(model=>({provider:'openai-api',model,max_usd_per_m:2,latency_ms:model==='fast'?10:2000,
      quota_cost:model==='economy'?0.01:0.5, tools:model==='orchestrator',
      quality:model==='orchestrator'?{reasoning:0.9,general:0.9,agentic:0.65}:
        {[({worker:'agentic',quality:'general'})[model]||model]:1,general:model==='quality'?1:0}}))
    writeFileSync(join(vars,'capability_matrix.json'),JSON.stringify({models}))
  }})
  t.after(rw.stop)
  const model='openai-api/fast'
  assert.equal((await rw.ask({model,max_tokens:7000})).status,429)
  const controller=new AbortController()
  const blocked=rw.ask({model,seed:555},'fixture',controller.signal).catch(e=>e.name)
  for(let i=0;!mock.seen.length && i<100;i++) await sleep(10)
  assert.equal(mock.seen.length,1)
  controller.abort()
  assert.equal(await blocked,'AbortError')
  assert.equal((await rw.ask({model})).status,429)
  await sleep(850)
  for (const name of profiles) {
    const alias='auto-'+name
    const response=await rw.ask({model:alias,stream:true})
    assert.equal(response.status,200)
    assert.match(await response.text(),new RegExp(`"model":"${alias}"`))
  }
  assert.deepEqual(mock.seen.slice(1).map(x=>x.body.model),profiles)
})

test('runtime profiles, scoped grants and actual reviewer linkage', async t => {
  const mock = await startMock()
  t.after(() => mock.server.close())
  const owner = dashboardEnv.ROUTEWISE_DASHBOARD_EMAIL
  const legacy = crypto.randomUUID()
  const digest = createHash('sha256').update(legacy).digest('hex')
  const agent = role => ({ owner, role, model: 'auto-quality', rules: [{ version: 1, content: `private-${role}` }] })
  const rw = await boot({route:{provider:'openai-api',model:'a'}, env:{ROUTEWISE_OPENAI_API_KEY:'fixture',
    ROUTEWISE_OPENAI_BASE_URL:`http://127.0.0.1:${mock.port}/v1`, ROUTEWISE_SWARM_BINDINGS:JSON.stringify({[digest]:{owner,client:'local'}})},
    configure(cfg, vars) {
      cfg.matrix_refresh = { max_age_seconds: 0 }
      cfg.swarm = {catalog:{allow:['openai-api/a','openai-api/b']},profiles:{'auto-quality':{enabled:true},'auto-fast':{enabled:true}},
        agents:{lead:agent('orchestrator'),check:agent('reviewer')}, clients:{local:{owner,enabled:true,agents:['lead','check']}}}
      writeFileSync(join(vars,'capability_matrix.json'),JSON.stringify({models:['a','b'].map((model,i)=>({provider:'openai-api',model,quality:{general:i},latency_ms:10+i*100,quota_cost:1, max_usd_per_m:2}))}))
    }})
  t.after(rw.stop)
  for (const model of ['auto-fast','auto-quality']) {
    const r = await rw.ask({model})
    assert.equal(r.status,200)
    assert.equal((await r.json()).model,model)
  }
  assert.deepEqual(mock.seen.map(x=>x.body.model),['a','b'])
  assert.equal((await rw.ask({model:'auto-quality',metadata:{agent_id:'lead'}})).status,403)
  const old = { authorization: 'Bearer ' + legacy }
  assert.equal((await fetch(rw.origin + '/v1/chat/completions', { method: 'POST', headers: old, body: '{}' })).status, 401)
  assert.equal((await fetch(rw.origin + '/v1/worker/live', { headers: old })).status, 401)
  const secret = await managedKey(rw.origin, rw.session, { agents: ['lead', 'check'] })
  const headers={authorization:`Bearer ${secret}`,'content-type':'application/json'}
  const call = metadata => fetch(rw.origin+'/v1/chat/completions',{method:'POST',headers,body:JSON.stringify({model:'auto-quality',messages:[{role:'user',content:'hello'}],metadata})})
  const { stdout, stderr } = await runClient(rw.origin, secret, ['chat', '--show-swarm-id'], {
    model: 'auto-quality', messages: [{ role: 'user', content: 'hello' }], metadata: { agent_id: 'lead' },
  })
  assert.equal(JSON.parse(stdout).model, 'auto-quality')
  assert.match(stderr, /^X-Routewise-Swarm: [0-9a-f]{32}\n$/)
  const swarm_id = stderr.trim().split(': ')[1]
  const child = {agent_id:'check',swarm_id,parent_agent_id:'lead'}
  for (const bad of [{depth:0},{priority:1},{role:'orchestrator'},{parent_agent_id:'unknown'},{rule_version:2},{swarm_id:'fake'},{subscription_only:true}]) assert.ok(!(await call({...child,...bad})).ok)
  const response = await call(child)
  assert.equal(response.status, 200)
  assert.equal(response.headers.get('x-routewise-orchestration'), swarm_id)
  assert.equal(response.headers.get('x-routewise-swarm'), swarm_id)
  await response.json()
  assert.deepEqual(mock.seen.slice(2).map(x=>[x.body.model,x.body.messages[0].content]),[['b','private-orchestrator'],['a','private-reviewer']])
  const url=rw.origin+'/api/swarm/monitor'
  assert.equal((await fetch(url,{headers})).status,401)
  const session = rw.session
  const monitor=await (await fetch(url,{headers:session})).json()
  assert.equal(monitor.scheduler.active,0)
  assert.equal(monitor.runs.length,2)
  assert.equal(monitor.runs[0].parent_event_id,monitor.runs[1].event_id)
  const canonical = await (await fetch(rw.origin + '/api/orchestration/monitor', { headers: session })).json()
  assert.deepEqual(canonical.runs, monitor.runs.map(({ swarm_id, ...row }) => ({ ...row, orchestration_id: swarm_id })))
  assert.doesNotMatch(await (await fetch(rw.origin+'/api/stats')).text(),/private-|swarm_id|orchestration_id|agent_id/)
})

test('switching active profile pools changes the actual JSON and SSE upstream', async t => {
  const mock = await startMock({ failModel: 'b', failSeed: 31 })
  t.after(() => mock.server.close())
  const model = 'auto-fast'
  const owner = dashboardEnv.ROUTEWISE_DASHBOARD_EMAIL
  const legacy = crypto.randomUUID()
  const digest = createHash('sha256').update(legacy).digest('hex')
  const pools = {
    first: { name: 'Private primary pool', models: ['openai-api/a'] },
    second: { name: 'Private alternate pool', models: ['openai-api/b'] },
    missing: { name: 'Private stale pool', models: ['openai-api/z'] },
  }
  const rw = await boot({ route: { provider: 'openai-api', model: 'a' }, env: {
    ROUTEWISE_OPENAI_API_KEY: 'fixture', ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${mock.port}/v1`,
    ROUTEWISE_ORCHESTRATION_BINDINGS: JSON.stringify({ [digest]: { owner, client: 'local' } }),
  }, configure(cfg, vars) {
    cfg.matrix_refresh = { max_age_seconds: 0 }
    cfg.swarm = { catalog: { allow: ['openai-api/a', 'openai-api/b', 'openai-api/c'] },
      profiles: { [model]: { enabled: true }, 'auto-quality': { enabled: true } },
      agents: { helper: { owner, model, role: 'orchestrator', rules: [{ version: 1, content: 'Private fixture rule' }] } },
      clients: { local: { owner, enabled: true, agents: ['helper'] } },
    }
    writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: ['a', 'b', 'c'].map((id, i) => ({
      provider: 'openai-api', model: id, latency_ms: 100 - i * 40, quality: { general: i },
      quota_cost: 1, max_usd_per_m: 1, tools: id === 'c',
    })) }))
  } })
  t.after(rw.stop)
  const session = rw.session
  const old = { authorization: 'Bearer ' + legacy }
  assert.equal((await fetch(rw.origin + '/v1/chat/completions', { method: 'POST', headers: old, body: '{}' })).status, 401)
  assert.equal((await fetch(rw.origin + '/v1/worker/live', { headers: old })).status, 401)
  const grant = await managedKey(rw.origin, rw.session, { agents: ['helper'] })
  const select = async active_pool => {
    const saved = await fetch(rw.origin + '/api/swarm/profiles', { method: 'PUT',
      headers: { ...session, origin: rw.origin, 'content-type': 'application/json' },
      body: JSON.stringify({ [model]: { enabled: true, pools, active_pool }, 'auto-quality': { enabled: true } }),
    })
    assert.equal(saved.status, 200)
  }
  await select('first')
  const json = await rw.ask({ model })
  assert.equal(json.status, 200)
  assert.equal((await json.json()).model, model)
  const sse = await rw.ask({ model, stream: true })
  assert.match(await sse.text(), /"model":"auto-fast"[\s\S]*data: \[DONE\]/)
  assert.equal((await rw.ask({ model, metadata: { subscription_only: true } })).status, 404)
  await select('second')
  for (const stream of [false, true]) {
    const scoped = await fetch(rw.origin + '/v1/chat/completions', { method: 'POST',
      headers: { authorization: `Bearer ${grant}`, 'content-type': 'application/json' },
      body: JSON.stringify({ model, stream, messages: [{ role: 'user', content: 'Fixture' }], metadata: { agent_id: 'helper' } }),
    })
    assert.equal(scoped.status, 200)
    assert.match(await scoped.text(), /"model":"auto-fast"/)
  }
  for (const stream of [false, true]) {
    const rejected = await rw.ask({ model, stream, seed: 31, models: ['openai-api/c'], provider: { allow_fallbacks: true } })
    assert.equal(rejected.status, 429)
    await rejected.text()
  }
  await select('missing')
  const empty = await rw.ask({ model })
  assert.equal(empty.status, 404)
  assert.match(await empty.text(), /No eligible models in active profile pool/)
  assert.equal((await rw.ask({ model: 'auto-quality' })).status, 200)
  assert.equal((await rw.ask({ model: 'openai-api/c' })).status, 200)
  assert.deepEqual(mock.seen.map(({ body }) => [body.model, !!body.stream]), [
    ['a', false], ['a', true], ['b', false], ['b', true], ['b', false], ['b', true], ['c', false], ['c', false],
  ])
  assert(mock.seen.slice(2, 4).every(({ body }) => body.messages[0].content === 'Private fixture rule'))
  assert(mock.seen.every(({ body }) => !('provider' in body) && !('models' in body) && !('metadata' in body)))
})

test('profile discovery reflects eligible pool members without publishing pool configuration', async t => {
  const model = 'auto-fast'
  const rw = await boot({ route: { provider: 'openai-api', model: 'a' }, env: { ROUTEWISE_OPENAI_API_KEY: 'fixture' },
    configure(cfg, vars) {
      cfg.matrix_refresh = { max_age_seconds: 0 }
      cfg.swarm = { catalog: { allow: ['openai-api/a', 'openai-api/b'], deny: ['openai-api/b'] }, profiles: {
        [model]: { enabled: true, active_pool: 'private-pool-id', pools: {
          'private-pool-id': { name: 'Private pool title', models: ['openai-api/a'] },
        } },
        'auto-quality': { enabled: true, active_pool: 'unavailable', pools: {
          unavailable: { name: 'Unavailable', models: ['openai-api/b'] },
        } },
      } }
      writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: [
        { provider: 'openai-api', model: 'a', tools: false, vision: false },
        { provider: 'openai-api', model: 'b', tools: true, vision: true },
      ] }))
    } })
  t.after(rw.stop)
  const list = async (query = '') => (await (await rw.models(query)).json()).data
  const entries = await list('?provider=routewise')
  assert.deepEqual(entries.map(m => m.id), ['auto', model])
  assert.equal(entries[1].supports_tools, false)
  assert.deepEqual(entries[1].input_modalities, ['text'])
  assert.doesNotMatch(JSON.stringify(entries), /private-pool-id|Private pool title|openai-api/)
  assert.deepEqual((await list('?tools=true')).map(m => m.id), ['auto'])
  assert.deepEqual((await list('?input_modality=image')).map(m => m.id), ['auto'])
  assert.deepEqual((await list('?tools=false')).map(m => m.id), [model, 'openai-api/a'])
})

test('authenticated Matrix discovery, strict direct calls and unchanged Auto', async (t) => {
  const mock = await startMock({ failModel: 'org/fail' })
  t.after(() => mock.server.close())
  const id = 'openai-api/org/nested/model-v1'
  const denied = 'openai-api/org/denied'
  const failed = 'openai-api/org/fail'
  let replaceMatrix
  const rw = await boot({
    route: { provider: 'openai-api', model: 'org/nested/model-v1' },
    env: { ROUTEWISE_OPENAI_API_KEY: 'fixture-key', ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${mock.port}/v1` },
    configure(cfg, vars) {
      cfg.matrix_refresh = { max_age_seconds: 0 }
      cfg.decision_backends = [{ provider: 'openai-api', model: 'fixture-decider' }]
      cfg.swarm = { catalog: { allow: [id, denied, failed], deny: [denied] }, profiles: {
        'auto-fast': { enabled: true }, 'auto-quality': { enabled: false },
      } }
      const row = { provider: 'openai-api', model: 'org/nested/model-v1', vision: false, tools: false, probe_error: 'probe-private' }
      replaceMatrix = (available) => writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: [
        { ...row, available }, { ...row, model: 'org/denied' }, { ...row, model: 'org/fail' },
        { provider: 'anthropic-api', model: 'claude-no-key' },
      ] }))
      replaceMatrix(true)
    },
  })
  t.after(rw.stop)
  assert.equal((await rw.models('', false)).status, 401)
  const found = await rw.models()
  assert.equal(found.status, 200)
  assert.equal(found.headers.get('cache-control'), 'no-store')
  const raw = await found.text()
  assert.doesNotMatch(raw, /probe-private|profile-private|fixture-key/)
  const listing = JSON.parse(raw)
  assert.equal(listing.object, 'list')
  assert.deepEqual(listing.data.map(m => m.id), ['auto', 'auto-fast', failed, id])
  assert.deepEqual(JSON.parse((await rw.client(['models'])).stdout), listing)
  assert.deepEqual((await (await rw.models('?provider=openai-api&tools=true')).json()).data, [])
  for (const model of [denied, 'unknown', 'openai-api/org/not-in-matrix']) assert.equal((await rw.ask({ model })).status, 404)
  assert.equal((await rw.ask({ model: id, modalities: ['audio'] })).status, 400)
  assert.equal((await rw.ask({ model: id, messages: [{ role: 'user', content: [
    { type: 'image_url', image_url: { url: 'https://example.invalid/image.png' } },
  ] }] })).status, 400)
  assert.equal((await rw.ask({ model: id, tools: [{ type: 'function', function: { name: 'x' } }] })).status, 400)
  assert.equal(mock.seen.length, 0)

  assert.equal((await rw.ask({model:id,swarm_id:'untrusted'})).status,403)
  assert.equal((await rw.ask({model:id,metadata:{subscription_only:true}})).status,404)
  const direct = await rw.ask({ model: id, models: ['substitute'], metadata: { priority: 999 } })
  assert.equal(direct.status, 200)
  assert.equal((await direct.json()).model, id)
  assert.equal(mock.seen[0].body.model, 'org/nested/model-v1')
  for (const field of ['models', 'swarm_id', 'metadata']) assert.equal(field in mock.seen[0].body, false)
  const streaming = await rw.client(['chat'], { model: id, messages: [{ role: 'user', content: 'Say hi' }], stream: true })
  const frames = streaming.stdout.trim().split('\n\n').map(s => s.slice(6))
  assert.equal(frames.pop(), '[DONE]')
  assert.equal(JSON.parse(frames[0]).model, id)
  assert.equal(mock.seen[1].body.stream, true)
  assert.equal((await rw.ask({ model: failed })).status, 429)
  assert.deepEqual(mock.seen.map(r => r.body.model), ['org/nested/model-v1', 'org/nested/model-v1', 'org/fail'])
  let events = (await rw.activity()).events.filter(e => e.kind === 'inference')
  assert.equal(events.length, 3)
  assert(events.every(e => e.provider === 'openai-api' && e.route === 'direct'))
  assert(events.some(e => e.model === 'org/nested/model-v1' && e.model_reason === id))
  assert(events.some(e => e.model === 'org/fail' && e.status === 'error'))

  for (const seed of [123, 124]) {
    const response = await rw.ask({ model: id, stream: true, seed })
    const errored = await response.text()
    // Reject a substituted model before opening SSE. Once valid output has
    // been exposed, report a terminal stream error rather than restarting.
    assert.equal(response.status, seed === 123 ? 502 : 200)
    assert.match(errored, seed === 123 ? /Direct upstream request failed/ : /Direct upstream stream interrupted/)
    assert.doesNotMatch(errored, /fixture\/substitution/)
  }
  events = (await rw.activity()).events.filter(e => e.kind === 'inference')
  assert.equal(events.length, 5)
  assert(events.some(e => e.model === 'fixture/substitution' && e.model_reason === id && e.status === 'error'))

  replaceMatrix(false)
  assert(!(await (await rw.models('?refresh=1')).json()).data.some(m => m.id === id))
  assert.equal((await rw.ask({ model: id })).status, 404)
  assert.equal(mock.seen.length, 5)
  const auto = await rw.ask()
  assert.equal(auto.status, 200)
  assert.equal((await auto.json()).model, 'auto')
  events = (await rw.activity()).events.filter(e => e.kind === 'inference')
  assert.equal(events.length, 6)
})

test('shared inference deadline stops a slow OpenAI completion', async t => {
  const mock = await startMock()
  t.after(() => { mock.server.closeAllConnections(); mock.server.close() })
  const route = { provider: 'openai-api', model: 'a' }
  const rw = await boot({ route, env: { ROUTEWISE_OPENAI_API_KEY: 'fixture-only',
    ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${mock.port}/v1` }, configure(cfg, vars) {
    cfg.codex_first_seconds = 7
    cfg.codex_idle_seconds = 9
    cfg.matrix_refresh = { max_age_seconds: 0 }
    cfg.orchestration = { catalog: { allow: ['openai-api/a'] } }
    writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: [route] }))
  } })
  t.after(rw.stop)
  const url = `${rw.origin}/api/config`
  assert.equal((await fetch(url)).status, 401)
  const headers = { ...rw.session, origin: rw.origin, 'content-type': 'application/json' }
  const policy = async () => (await fetch(url, { headers })).json()
  assert.equal((await policy()).inference_timeout_seconds, 7)
  const save = v => fetch(url, { method: 'POST', headers, body: JSON.stringify({ inference_timeout_seconds: v }) })
  assert.equal((await save(1.5)).status, 400)
  assert.equal((await policy()).inference_timeout_seconds, 7)
  assert.equal((await save(1)).status, 200)
  assert.equal((await policy()).inference_timeout_seconds, 1)
  const persisted = JSON.parse(readFileSync(join(rw.env.ROUTEWISE_VAR_DIR, 'routes.json'), 'utf8'))
  assert.equal(persisted.inference_timeout_seconds, 1)
  assert.equal(persisted.codex_first_seconds, undefined)
  assert.equal(persisted.codex_idle_seconds, undefined)
  const res = await rw.ask({ model: 'openai-api/a', seed: 931 }, 'slow-first', AbortSignal.timeout(5000))
  const body = await res.text()
  assert.equal(mock.seen.filter(r => r.body?.seed === 931).length, 1)
  assert.equal(res.status, 504, body)
  assert.doesNotMatch(body, /too late/)
  const activity = await fetch(`${rw.origin}/api/activity`, { headers })
  assert.equal(activity.status, 200)
  const attempts = (await activity.json()).events.filter(e => e.kind === 'inference')
  assert.equal(attempts.length, 1)
  assert.equal(attempts[0].status, 'error')
  assert.equal(attempts[0].error_class, 'timeout')
  assert.equal(attempts[0].error_detail, 'first_response 1s')
})

test('priced legacy Auto and direct admit the same model under a small budget', async t => {
  const mock = await startMock()
  t.after(() => mock.server.close())
  const route = { provider: 'openai-api', model: 'a' }
  const rw = await boot({ route, env: { ROUTEWISE_OPENAI_API_KEY: 'fixture-only',
    ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${mock.port}/v1` }, configure(cfg, vars) {
    cfg.matrix_refresh = { max_age_seconds: 0 }
    cfg.decision_backends = [{ provider: 'openrouter', model: 'unused' }]
    cfg.swarm = { catalog: { allow: ['openai-api/a'] }, scheduler: { agent: { max_cost_microusd: 3000 } } }
    writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: [
      { ...route, max_usd_per_m: 2 },
    ] }))
  } })
  t.after(rw.stop)
  for (const model of ['openai-api/a', 'auto']) {
    const before = mock.seen.length
    const response = await rw.ask({ model, max_tokens: 32 })
    const data = await response.json()
    assert.equal(response.status, 200, `${model}: ${JSON.stringify(data)}`)
    assert.equal(data.model, model)
    assert.deepEqual(mock.seen.slice(before).map(r => r.body.model), ['a'])
  }
})

test('profile discovery refreshes the stale default matrix with Direct Catalog OFF', async t => {
  const model = 'fixture/refresh:free'
  const id = `openrouter/${model}`
  const row = { id: model, architecture: { input_modalities: ['text'], output_modalities: ['text'] },
    supported_parameters: ['tools'], pricing: { prompt: '0', completion: '0', request: '0' } }
  let entitled = [row]
  const mock = await startMock({ catalogModels: () => [row], accountModels: () => entitled })
  t.after(() => mock.server.close())
  const rw = await boot({ route: { provider: 'openai-codex', model: 'unused' },
    env: { ROUTEWISE_OPENROUTER_API_KEY: 'fixture-only', ROUTEWISE_OPENROUTER_BASE_URL: `http://127.0.0.1:${mock.port}/v1` },
    configure(cfg, vars) {
      cfg.matrix_refresh = { max_age_seconds: 3600 }
      cfg.fallback_free_only = true
      cfg.orchestration = { catalog: { enabled: false, allow: [id] }, profiles: {
        'auto-fast': { enabled: true, active_pool: 'free', pools: { free: { name: 'Free', models: [id] } } },
      } }
      writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: [] }))
    },
  })
  t.after(rw.stop)
  const status = async () => (await fetch(rw.origin + '/health', { signal: AbortSignal.timeout(5000) })).json()
  assert.equal((await status()).matrix_stale, true)
  assert.equal((await rw.models('', false)).status, 401)
  assert.equal(mock.seen.length, 0)
  assert.equal((await rw.models('?provider=routewise')).status, 200)
  const deadline = Date.now() + 5000
  let state
  do {
    state = await status()
    if (!state.matrix_stale) break
    await sleep(25)
  } while (Date.now() < deadline)
  assert.equal(state.matrix_stale, false, 'profile discovery must refresh the stale matrix')
  assert.ok(state.matrix_last_build_at > 0)
  assert.deepEqual((await (await rw.models()).json()).data.map(m => m.id), ['auto', 'auto-fast'])
  assert.equal((await rw.ask({ model: 'auto-fast' })).status, 200)
  for (const account of [[], [{ ...row, pricing: { ...row.pricing, completion: '0.001' } }]]) {
    entitled = account
    assert.deepEqual((await (await rw.models('?refresh=1')).json()).data.map(m => m.id), ['auto'])
    assert.equal((await rw.ask({ model: 'auto-fast' })).status, 404)
  }
  assert.deepEqual(mock.seen.filter(r => r.url === '/v1/chat/completions').map(r => r.body.model), [model])
  assert.equal(mock.seen.filter(r => r.url === '/v1/models').length, 1)
})

test('OpenRouter direct honors live entitlement and free-only pricing', async (t) => {
  const model = 'fixture/nested/free:free'
  const id = `openrouter/${model}`
  let paid = false
  const mock = await startMock({ accountModels: () => [{ id: model,
    architecture: { input_modalities: ['text'], output_modalities: ['text'] },
    supported_parameters: ['tools'], context_length: 8192,
    pricing: { prompt: paid ? '0.001' : '0', completion: '0', request: '0' },
  }] })
  t.after(() => mock.server.close())
  const rw = await boot({
    route: { provider: 'openai-codex', model: 'gpt-test' },
    env: { ROUTEWISE_OPENROUTER_API_KEY: 'fixture-only', ROUTEWISE_OPENROUTER_BASE_URL: `http://127.0.0.1:${mock.port}/v1` },
    configure(cfg, vars) {
      cfg.matrix_refresh = { max_age_seconds: 0 }
      cfg.fallback_free_only = true
      writeFileSync(join(vars, 'capability_matrix.json'), JSON.stringify({ models: [
        { provider: 'openrouter', model, free: true, tools: true },
        { provider: 'openrouter', model: 'fixture/not-entitled:free', free: true },
      ] }))
    },
  })
  t.after(rw.stop)
  const found = await rw.models('?provider=openrouter')
  assert.deepEqual((await found.json()).data.map(m => [m.id, m.context_length, m.supports_tools]), [[id, 8192, true]])
  const response = await rw.ask({ model: id, provider: { allow_fallbacks: true }, plugins: [{ id: 'web' }] })
  assert.equal(response.status, 200)
  assert.equal((await response.json()).model, id)
  const calls = () => mock.seen.filter(r => r.method === 'POST')
  assert.deepEqual(calls()[0].body.provider, { allow_fallbacks: false, require_parameters: true,
    max_price: { prompt: 0, completion: 0, request: 0 } })
  assert.equal(calls()[0].body.plugins, undefined)
  paid = true
  assert.deepEqual((await (await rw.models('?provider=openrouter&refresh=1')).json()).data, [])
  assert.equal((await rw.ask({ model: id, stream: true })).status, 404)
  assert.equal(calls().length, 1)
})

test('worker-only seat refuses client capabilities before execution, even for SSE', async () => {
  const rw = await boot({ route: { provider: 'anthropic', model: 'claude-test' }, worker: true })
  try {
    const name = 'mcp__client__marker'
    const tools = [{ type: 'function', function: { name, parameters: { type: 'object' } } }]
    for (const request of [
      { tools, tool_choice: { type: 'function', function: { name } } },
      { stream: true, messages: [{ role: 'user', content: 'Read /Users/example/private-marker' }] },
      { tools, tool_choice: 'required' },
      { tools, tool_choice: 'auto' },
      { tools, tool_choice: 'none' },
      { messages: [{ role: 'tool', tool_call_id: 'only', content: 'already read' }] },
      { tool_choice: 'required' },
      { tools, tool_choice: { type: 'function', function: { name: 'missing' } } },
    ]) {
      const res = await rw.ask(request)
      const text = await res.text()
      assert.equal(res.status, 400, text)
      assert.match(JSON.parse(text).error.message, /client tool/i)
      assert.doesNotMatch(text, /private-marker|mcp__client__marker/)
      assert.equal(rw.workerRuns(), '')
      assert.equal(rw.workerPreflights(), '')
    }
    assert.equal((await rw.activity()).events.filter(e => e.kind === 'inference').length, 0)
    const control = await rw.ask()
    assert.equal((await control.json()).choices[0].message.content, 'vm-report')
    assert.equal(rw.workerRuns(), 'run\n')
    assert.equal(rw.workerPreflights(), 'preflight\n')
  } finally { rw.stop() }
})

for (const pool of [false, true]) {
  test(`client-only tool reads a read-only marker once despite prior VM affinity (pool=${pool})`, async () => {
    const mock = await startMock()
    const rw = await boot({
      pool, worker: true, route: { provider: 'openai-codex', model: 'gpt-test' },
      env: { ROUTEWISE_OPENAI_API_KEY: 'test-client-key', ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${mock.port}/v1` },
    })
    try {
      const marker = join(rw.env.HOME, 'client-marker')
      writeFileSync(marker, 'client-ok', { mode: 0o444 })
      assert.equal(statSync(marker).mode & 0o222, 0)
      const session = 'same-text'
      const messages = [{ role: 'user', content: 'Read the marker' }]
      const control = await rw.ask({ messages }, session)
      assert.equal((await control.json()).choices[0].message.content, 'vm-report')
      assert.equal(rw.workerRuns(), 'run\n')
      assert.equal(rw.workerPreflights(), 'preflight\n')
      const name = 'mcp__client__marker'
      const tools = [{ type: 'function', function: { name, parameters: { type: 'object' } } }]
      const tool_choice = { type: 'function', function: { name } }
      const missing = await rw.ask({ messages, tool_choice, stream: true }, session)
      assert.equal(missing.status, 400)
      assert.match((await missing.json()).error.message, /client tool/i)
      assert.equal(mock.seen.length, 0)
      const res = await rw.ask({ messages, tools, tool_choice }, session)
      assert.equal(res.status, 200, await res.clone().text())
      const answer = (await res.json()).choices[0]
      assert.equal(answer.finish_reason, 'tool_calls')
      assert.equal(answer.message.tool_calls.length, 1)
      const [call] = answer.message.tool_calls
      assert.equal(call.function.name, name)
      const client = { [name]: () => readFileSync(marker, 'utf8') }
      const content = client[call.function.name]()
      assert.equal(content, 'client-ok')
      messages.push(answer.message, { role: 'tool', tool_call_id: call.id, content })
      const final = await rw.ask({ messages }, session)
      assert.equal((await final.json()).choices[0].finish_reason, 'stop')
      const requests = mock.seen.filter(r => r.body?.model === 'gpt-test')
      assert.equal(requests.length, 2)
      assert.deepEqual(requests[0].body.tool_choice, tool_choice)
      assert.equal(requests[1].body.messages.at(-1).content, 'client-ok')
      assert.equal(rw.workerRuns(), 'run\n', 'no worker run beyond the control')
      assert.equal(rw.workerPreflights(), 'preflight\n', 'no preflight beyond the control')
    } finally { rw.stop(); mock.server.close() }
  })
}

test('tool-free Codex streams only a fixed status before a single final answer', { timeout: 15000 }, async (t) => {
  const bin = mkdtempSync(join(tmpdir(), 'rw-codex-'))
  t.after(() => rmSync(bin, { recursive: true, force: true }))
  const release = join(bin, 'release')
  writeFileSync(join(bin, 'codex'), `#!${process.execPath}
    if (process.argv[2] === 'login') { console.log('Logged in'); process.exit(0) }
    const send = event => console.log(JSON.stringify(event))
    require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
      const { id, method } = JSON.parse(line)
      if (!id) return
      const results = {
        'account/read': { account: { type: 'chatgpt' } },
        'thread/start': { thread: { id: 'thread' }, model: 'gpt-test' },
        'turn/start': { turn: { id: 'turn' } },
      }
      send({ id, result: results[method] || {} })
      if (method !== 'turn/start') return
      const note = { type: 'agentMessage', phase: 'commentary', text: 'PRIVATE-NOTE' }
      send({ method: 'turn/started', params: { turn: { id: 'turn' } } })
      send({ method: 'item/reasoning/textDelta', params: { delta: 'PRIVATE-THOUGHT' } })
      send({ method: 'item/agentMessage/delta', params: { delta: 'PRIVATE-DRAFT' } })
      send({ method: 'item/completed', params: { item: note } })
      // Never finish until the client has actually received progress.
      const timer = setInterval(() => {
        if (!require('node:fs').existsSync(process.env.RELEASE)) return
        clearInterval(timer)
        const answer = { type: 'agentMessage', phase: 'final_answer', text: 'FINAL-OK' }
        send({ method: 'item/completed', params: { item: answer } })
        send({ method: 'turn/completed', params: { turn: { id: 'turn', status: 'completed', items: [note, answer] } } })
      }, 20)
      setTimeout(() => process.exit(1), 6000).unref()
    })
  `, { mode: 0o700 })
  const rw = await boot({ route: { provider: 'openai-codex', model: 'gpt-test' }, env: { PATH: bin, RELEASE: release } })
  t.after(rw.stop)
  const res = await rw.ask({ stream: true })
  assert.equal(res.status, 200)
  const visible = []
  for await (const line of createInterface({ input: Readable.fromWeb(res.body) })) {
    assert.doesNotMatch(line, /PRIVATE-/)
    if (!line.startsWith('data: ')) continue
    if (line === 'data: [DONE]') { visible.push('done'); continue }
    const chunk = JSON.parse(line.slice(6))
    assert.ok(chunk.choices, 'stream failed before the fake worker was released')
    const { delta, finish_reason } = chunk.choices[0]
    assert.equal(delta.tool_calls, undefined)
    if (delta.reasoning_content) {
      assert.deepEqual(delta, { reasoning_content: 'Codex · working\n' })
      visible.push('working')
      writeFileSync(release, '', { flag: 'wx' })
    }
    if (delta.content) visible.push(delta.content)
    if (finish_reason) visible.push(finish_reason)
  }
  assert.deepEqual(visible, ['working', 'FINAL-OK', 'stop', 'done'])
  const vars = rw.env.ROUTEWISE_VAR_DIR
  const journals = readdirSync(vars).filter(name => name.startsWith('live_v2.'))
  assert.equal(journals.length, 1)
  const journal = readFileSync(join(vars, journals[0]), 'utf8')
  assert.doesNotMatch(journal, /PRIVATE-|FINAL-OK/)
  const events = journal.trim().split('\n').map(line => JSON.parse(line))
  assert.deepEqual(events.map(e => [e.source, e.kind, e.detail]), [
    ['codex', 'turn_start', {}], ['codex', 'done', {}],
  ])
})

for (const mode of ['recover', 'disconnect', 'partial', 'pre-ack', 'pre-ack-no-response', 'first', 'idle', 'network', 'quota', 'early-quota']) {
  test(`Codex transport: ${mode}`, async t => {
    const bin = mkdtempSync(join(tmpdir(), 'rw-timeout-'))
    t.after(() => rmSync(bin, { recursive: true, force: true }))
    const count = join(bin, 'attempts')
    writeFileSync(count, '')
    writeFileSync(join(bin, 'codex'), `#!${process.execPath}
      if (process.argv[2] === 'login') { console.log('Logged in'); process.exit(0) }
      const fs = require('node:fs')
      const send = event => console.log(JSON.stringify(event))
      require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
        const { id, method } = JSON.parse(line)
        if (!id) return
        const results = {
          'account/read': { account: { type: 'chatgpt' } },
          'thread/start': { thread: { id: 'thread' }, model: 'gpt-test' },
          'turn/start': { turn: { id: 'turn' } },
        }
        if (method !== 'turn/start') return send({ id, result: results[method] || {} })
        if (process.env.MODE === 'early-quota') {
          fs.appendFileSync(process.env.COUNT, 'x')
          const error = { codexErrorInfo: { responseStreamDisconnected: { httpStatusCode: 429 } } }
          send({ method: 'error', params: { error, willRetry: false } })
          return setTimeout(() => process.exit(1), 50)
        }
        if (process.env.MODE.startsWith('pre-ack')) {
          send({ method: 'item/agentMessage/delta', params: { turnId: 'turn', delta: 'draft' } })
        }
        if (process.env.MODE !== 'pre-ack-no-response') send({ id, result: results[method] })
        console.error('bubblewrap PRIVATE-WARNING')
        fs.appendFileSync(process.env.COUNT, 'x')
        const mode = process.env.MODE
        if (mode === 'recover' && fs.statSync(process.env.COUNT).size === 2) {
          const items = [{ type: 'agentMessage', text: 'RECOVERED' }]
          return send({ method: 'turn/completed', params: { turn: { id: 'turn', status: 'completed', items } } })
        }
        if (['network','quota'].includes(mode)) {
          const codexErrorInfo = { responseStreamDisconnected: { httpStatusCode: mode === 'quota' ? 429 : null } }
          const error = { message: 'interrupted', codexErrorInfo }
          send({ method: 'error', params: { error, willRetry: false } })
          return send({ method: 'turn/completed', params: { turn: { id: 'turn', status: 'failed', error, items: [] } } })
        }
        if (['partial','idle'].includes(mode)) send({ method: 'item/agentMessage/delta', params: { delta: 'draft' } })
        if (['idle','first'].includes(mode)) {
          setInterval(() => send({ method: 'turn/moderationMetadata' }), 100)
          setTimeout(() => process.exit(1), 3000)
        } else setTimeout(() => process.exit(1), 50)
      })
    `, { mode: 0o700 })
    const rw = await boot({ route: { provider: 'openai-codex', model: 'gpt-test' },
      env: { PATH: bin, MODE: mode, COUNT: count }, configure(cfg) {
        cfg.inference_timeout_seconds = 1
      } })
    t.after(rw.stop)
    const response = await rw.ask({})
    const body = await response.text()
    assert.equal(readFileSync(count, 'utf8'), ['recover','disconnect','network'].includes(mode) ? 'xx' : 'x')
    assert.doesNotMatch(body + rw.logs(), /PRIVATE-WARNING/)
    if (mode === 'recover') assert.match(body, /RECOVERED/)
    else assert.ok(!response.ok, body)
    if (mode === 'first' || mode === 'idle') {
      assert.match(rw.logs(), new RegExp((mode === 'first' ? 'first_response' : 'stream_idle') + ' 1s'))
    }
  })
}

for (const model of ['gpt-6.1-terra', 'gpt-6.2-sol', 'gpt-6.1-sol', 'gpt-6-luna', 'gpt-future-client-tools']) test(`Codex client tools: ${model} uses direct calls without changing text-only turns`, async t => {
  const bin = mkdtempSync(join(tmpdir(), 'rw-codex-tools-'))
  t.after(() => rmSync(bin, { recursive: true, force: true }))
  const requests = join(bin, 'requests')

  writeFileSync(join(bin, 'codex'), `#!${process.execPath}
    if (process.argv[2] === 'login') { console.log('Logged in'); process.exit(0) }
    const send = event => console.log(JSON.stringify(event))
    require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
      const { id, method, params } = JSON.parse(line)
      if (!id) return
      if (method === 'thread/start') require('node:fs').appendFileSync(process.env.REQUESTS, JSON.stringify(params) + '\\n')
      const results = {
        'account/read': { account: { type: 'chatgpt' } },
        'thread/start': { thread: { id: 'thread' }, model: '${model}' },
        'turn/start': { turn: { id: 'turn' } },
      }
      send({ id, result: results[method] || {} })
      if (method === 'turn/start') {
        const items = [{ type: 'agentMessage', text: 'OK' }]
        send({ method: 'turn/completed', params: { turn: { id: 'turn', status: 'completed', items } } })
      }
    })
  `, { mode: 0o700 })
  const rw = await boot({ route: { provider: 'openai-codex', model }, env: { PATH: bin, REQUESTS: requests } })
  t.after(rw.stop)
  const tools = [{ type: 'function', function: { name: 'probe_echo' } }]
  for (const input of [{}, { tools }]) {
    const response = await rw.ask(input)
    assert.equal(response.status, 200, await response.clone().text())
  }
  const [text, tooled] = readFileSync(requests, 'utf8').trim().split('\n').map(line => JSON.parse(line))
  assert.equal(text.config['features.code_mode'], undefined)
  assert.deepEqual(tooled.dynamicTools.map(tool => tool.name), ['probe_echo'])
  assert.deepEqual(tooled.config['features.code_mode'], { enabled: false, direct_only_tool_namespaces: ['functions'] })
})

test('Codex client tools replay across fresh threads without entering Code Mode or duplicating calls', async t => {
  const bin = mkdtempSync(join(tmpdir(), 'rw-codex-replay-'))
  t.after(() => rmSync(bin, {recursive:true,force:true}))
  const audit = join(bin,'audit')
  writeFileSync(join(bin,'codex'), `#!${process.execPath}
    if (process.argv[2] === 'login') { console.log('Logged in'); process.exit(0) }
    const fs = require('node:fs')
    const send = event => console.log(JSON.stringify(event))
    let config, outputs = []
    require('node:readline').createInterface({input:process.stdin}).on('line', line => {
      const {id,method,params} = JSON.parse(line)
      if (!id) return
      if (method === 'thread/start') config = params.config
      if (method === 'thread/inject_items') outputs = params.items.filter(i => i.type === 'function_call_output')
      fs.appendFileSync(process.env.AUDIT, JSON.stringify({method,params})+'\\n')
      const results = {
        'account/read':{account:{type:'chatgpt'}},
        'thread/start':{thread:{id:'thread'},model:'gpt-6.1-sol'},
        'turn/start':{turn:{id:'turn'}},
      }
      send({id,result:results[method] || {}})
      if (method !== 'turn/start') return
      if (config['features.code_mode']?.enabled !== false) {
        return send({method:'item/started',params:{turnId:'turn',item:{type:'customToolCall',name:'exec'}}})
      }
      const step = outputs.length
      if (step < 3) return send({id:'dynamic',method:'item/tool/call',params:{turnId:'turn',callId:'probe-'+step,tool:'probe_echo',arguments:{step}}})
      send({method:'turn/completed',params:{turn:{id:'turn',status:'completed',items:[{type:'agentMessage',phase:'final_answer',text:'REPLAY-OK'}]}}})
    })
  `, {mode:0o700})
  const rw = await boot({route:{provider:'openai-codex',model:'gpt-6.1-sol'},env:{PATH:bin,AUDIT:audit},configure(cfg) { cfg.inference_timeout_seconds = 2 }})
  t.after(rw.stop)
  const tools = [{type:'function',function:{name:'probe_echo',parameters:{type:'object',properties:{step:{type:'integer'}},required:['step']}}}]
  const messages = [{role:'user',content:'Use the three client probes once each, then finish'}]
  const executed = []
  for (let step=0;step<4;step++) {
    const response = await rw.ask({tools,messages},'replay-session')
    assert.equal(response.status,200,await response.clone().text())
    const message = (await response.json()).choices[0].message
    if (step === 3) { assert.equal(message.content,'REPLAY-OK'); assert.ok(!message.tool_calls?.length); break }
    assert.equal(message.tool_calls.length,1)
    const call = message.tool_calls[0]
    assert.equal(call.function.name,'probe_echo')
    assert.equal(JSON.parse(call.function.arguments).step,step)
    assert.equal(call.id,'probe-'+step)
    assert.ok(!executed.includes(call.id),'a client tool was replayed')
    executed.push(call.id)
    messages.push(message,{role:'tool',tool_call_id:call.id,content:'result-'+step})
  }
  assert.deepEqual(executed,['probe-0','probe-1','probe-2'])
  const requests = readFileSync(audit,'utf8').trim().split('\n').map(JSON.parse)
  assert.equal(requests.filter(r=>r.method==='turn/start').length,4,'unexpected hidden retry')
  const histories = requests.filter(r=>r.method==='thread/inject_items')
  assert.deepEqual(histories.map(r=>r.params.items.filter(i=>i.type==='function_call_output').length),[1,2,3])
})

for (const mode of ['empty', 'partial', 'tool-activity', 'late-tool', 'late-text', 'unclean-exit']) test(`Codex completed without a final answer: ${mode}`, async t => {
  const bin = mkdtempSync(join(tmpdir(), 'rw-empty-codex-'))
  t.after(() => rmSync(bin, { recursive: true, force: true }))
  const count = join(bin, 'attempts')
  const release = join(bin, 'release')
  writeFileSync(count, '')
  writeFileSync(join(bin, 'codex'), `#!${process.execPath}
    if (process.argv[2] === 'login') { console.log('Logged in'); process.exit(0) }
    const send = event => console.log(JSON.stringify(event))
    const note = (method, params) => send({method, params})
    require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
      const { id, method } = JSON.parse(line)
      if (!id) return
      const result = {
        'account/read': {account:{type:'chatgpt'}},
        'thread/start': {thread:{id:'thread'}, model:'gpt-6.2-sol'},
        'turn/start': {turn:{id:'turn'}},
      }[method] || {}
      send({ id, result })
      if (method !== 'turn/start') return
      require('node:fs').appendFileSync(process.env.COUNT, 'x')
      const turnId = 'turn'
      const wait = setInterval(() => {
        if (!require('node:fs').existsSync(process.env.RELEASE)) return
        clearInterval(wait)
        if (process.env.MODE === 'partial') note('item/agentMessage/delta', {turnId, delta:'incomplete'})
        if (process.env.MODE === 'tool-activity') note('item/started', {turnId,item:{type:'commandExecution'}})
        note('thread/tokenUsage/updated', {turnId,tokenUsage:{total:{inputTokens:45583,outputTokens:4,cachedInputTokens:0}}})
        note('turn/completed', {turn:{id:turnId,status:'completed',items:[]}})
        if (process.env.MODE === 'late-tool') setTimeout(() => send({id:42,method:'item/tool/call',params:{turnId,tool:'probe_echo'}}), 50)
        if (process.env.MODE === 'late-text') setTimeout(() => note('item/completed', {turnId,item:{type:'agentMessage',phase:'final_answer',text:'LATE-FINAL'}}), 50)
        if (process.env.MODE === 'unclean-exit') process.exitCode = 1
      }, 5)
    })
  `, { mode: 0o700 })
  const model = 'fixture/recovery:free'
  const row = { id:model, context_length:65536, supported_parameters:['tools'],
    architecture:{input_modalities:['text'],output_modalities:['text']},
    pricing:{prompt:'0',completion:'0',request:'0'} }
  const mock = await startMock({catalogModels: () => [row]})
  t.after(() => mock.server.close())
  const rw = await boot({pool:true,route:{provider:'openai-codex',model:'gpt-6.2-sol',tools:true},
    env:{PATH:bin,MODE:mode,COUNT:count,RELEASE:release,ROUTEWISE_OPENROUTER_API_KEY:'fixture-only',
      ROUTEWISE_OPENROUTER_BASE_URL:`http://127.0.0.1:${mock.port}/v1`},
    configure(cfg) {cfg.matrix_refresh = {max_age_seconds:0}; cfg.fallback_free_only = true; cfg.decision_backends = cfg.decision_backends.slice(0, 1)},
  })
  t.after(rw.stop)
  const tools = [{type:'function',function:{name:'probe_echo',parameters:{type:'object'}}}]
  const response = await rw.ask({stream:true,tools}, undefined, AbortSignal.timeout(10000))
  let body = ''
  for await (const chunk of response.body.pipeThrough(new TextDecoderStream())) {
    body += chunk
    if (body.includes('Codex · working') && !statSync(release,{throwIfNoEntry:false})) writeFileSync(release,'')
  }
  assert.match(body,/Codex · working/)
  assert.equal(body.match(/data: \[DONE\]/g)?.length, 1)
  const calls = mock.seen.filter(r => r.url === '/v1/chat/completions')
  assert.equal(readFileSync(count,'utf8'), 'x', body + rw.logs())
  if (mode === 'empty') {
    assert.deepEqual(calls.map(r => r.body.model), [model], body + rw.logs())
    assert.match(body, /"content":"live"/)
  } else {
    assert.equal(calls.length, 0)
    assert.doesNotMatch(body, /"content":"live"/)
    if (mode === 'late-text') assert.equal(body.match(/LATE-FINAL/g)?.length,1)
    else if (mode !== 'partial') {
      assert.match(body,/"code":"worker_outcome_unknown"/)
      assert.match(body,/"retryable":false/)
      assert.doesNotMatch(body,/"tool_calls":\[/)
    }
  }
})

test('Codex seat is served by an OpenAI API key when no codex CLI exists', async () => {
  const mock = await startMock()
  const rw = await boot({
    route: { provider: 'openai-codex', model: 'gpt-test' },
    env: { ROUTEWISE_OPENAI_API_KEY: 'sk-test-openai-aaaaaaaaaaaaaaaa', ROUTEWISE_OPENAI_BASE_URL: `http://127.0.0.1:${mock.port}/v1` },
  })
  try {
    const res = await rw.ask()
    assert.equal(res.status, 200)
    const out = await res.json()
    assert.equal(out.choices[0].message.content, 'openai-mock-ok')
    const call = mock.seen.find((r) => r.url === '/v1/chat/completions')
    assert.ok(call, 'mock OpenAI was called')
    assert.equal(call.headers.authorization, 'Bearer sk-test-openai-aaaaaaaaaaaaaaaa')
    assert.equal(call.body.model, 'gpt-test')
    assert.equal(call.body.stream, false)
    const event = (await rw.activity()).events.find((e) => e.kind === 'inference' && e.status === 'complete')
    assert.equal(event.provider, 'openai-api')
    assert.equal(event.cost_basis, 'api', 'metered API inference must not be labeled as subscription')
  } finally { rw.stop(); mock.server.close() }
})

test('Claude seat is served by an Anthropic API key, including tool calls and streaming', async () => {
  const mock = await startMock()
  const rw = await boot({
    route: { provider: 'anthropic', model: 'claude-test' },
    env: { ANTHROPIC_API_KEY: 'sk-ant-test-aaaaaaaaaaaaaaaa', ROUTEWISE_ANTHROPIC_BASE_URL: `http://127.0.0.1:${mock.port}` },
  })
  try {
    const plain = await (await rw.ask()).json()
    assert.equal(plain.choices[0].message.content, 'anthropic-mock-ok')
    // Without an OpenRouter key the routing decision itself goes through `decision_backends`
    // (here the Anthropic API), so pick the call that carries the routed model.
    const first = mock.seen.find((r) => r.url === '/v1/messages' && r.body.model === 'claude-test')
    assert.ok(first, 'routed completion reached the Anthropic API')
    assert.ok(mock.seen.some((r) => r.url === '/v1/messages' && r.body.model !== 'claude-test'), 'decision used the API-key backend')
    const decisions = (await rw.activity()).events.filter((e) => e.kind === 'decision')
    assert.ok(decisions.length > 0)
    assert.ok(decisions.every((e) => e.provider === 'anthropic-api'), 'decision ledger must identify the actual paid provider')
    assert.ok(decisions.every((e) => e.model === 'claude-sonnet-5-5'))
    assert.equal(first.headers['x-api-key'], 'sk-ant-test-aaaaaaaaaaaaaaaa')
    assert.equal(first.headers['anthropic-version'], '2023-06-01')
    assert.equal(first.body.model, 'claude-test')
    assert.equal(first.body.messages[0].role, 'user')

    const tools = [{ type: 'function', function: { name: 'get_weather', parameters: { type: 'object', properties: { city: { type: 'string' } } } } }]
    const tooled = await (await rw.ask({ tools })).json()
    const call = tooled.choices[0].message.tool_calls[0]
    assert.equal(call.function.name, 'get_weather')
    assert.deepEqual(JSON.parse(call.function.arguments), { city: 'Rome' })
    assert.equal(tooled.choices[0].finish_reason, 'tool_calls')

    const stream = await rw.ask({ stream: true })
    const text = await stream.text()
    assert.match(text, /anthropic-mock-ok/)
    assert.match(text, /\[DONE\]/)
  } finally { rw.stop(); mock.server.close() }
})

test('pool serves an Anthropic API-only seat without a worker', async () => {
  const mock = await startMock()
  const rw = await boot({
    pool: true,
    route: { provider: 'anthropic', model: 'claude-test' },
    env: { ROUTEWISE_ANTHROPIC_API_KEY: 'test-anthropic-key', ROUTEWISE_ANTHROPIC_BASE_URL: `http://127.0.0.1:${mock.port}` },
  })
  try {
    const res = await rw.ask()
    assert.equal(res.status, 200, await res.clone().text())
    assert.equal((await res.json()).choices[0].message.content, 'anthropic-mock-ok')
    const event = (await rw.activity()).events.find((e) => e.kind === 'inference' && e.status === 'complete')
    assert.equal(event.provider, 'anthropic-api')
    assert.equal(event.cost_basis, 'api')
  } finally { rw.stop(); mock.server.close() }
})

test('pool honors the API stand-in cooldown on the next request', async () => {
  const mock = await startMock({ failModel: 'claude-test' })
  const rw = await boot({
    pool: true,
    route: { provider: 'anthropic', model: 'claude-test' },
    env: { ROUTEWISE_ANTHROPIC_API_KEY: 'test-anthropic-key', ROUTEWISE_ANTHROPIC_BASE_URL: `http://127.0.0.1:${mock.port}` },
  })
  try {
    await (await rw.ask()).text()
    await (await rw.ask()).text()
    assert.equal(mock.seen.filter((r) => r.body?.model === 'claude-test').length, 1,
      'a cooling-down API key must not be retried under its subscription seat')
  } finally { rw.stop(); mock.server.close() }
})

test('doctor reports API-key stand-ins and never prints a key', () => {
  const secret = 'sk-test-doctor-aaaaaaaaaaaaaaaa'
  const out = spawnSync(BIN, ['doctor', '--json'], {
    env: { HOME: tmpdir(), PATH: '/nonexistent', OPENAI_API_KEY: secret },
  })
  assert.equal(out.status, 0)
  const text = String(out.stdout)
  assert.ok(!text.includes(secret))
  const rows = Object.fromEntries(JSON.parse(text).providers.map((p) => [p.provider, p]))
  assert.equal(rows['openai-codex'].ready, true)
  assert.equal(rows['openai-codex'].fallback, 'openai-api')
  assert.equal(rows['anthropic-api'].ready, false)
})
