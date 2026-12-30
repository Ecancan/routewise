import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { createServer } from 'node:http'
import { createInterface } from 'node:readline'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { test } from 'node:test'

const direct = 'custom/vendor/chat/model'
const profile = 'auto-research'

async function fixture(t, env = {}, tokenFile = false) {
  const dir = await mkdtemp(fileURLToPath(new URL('.stdio-', import.meta.url)))
  t.after(() => rm(dir, {recursive:true, force:true}))
  const file = join(dir, 'bearer')
  const initial = randomUUID()
  const state = {ids:['auto', direct, profile], bearer:initial, calls:[], chats:[]}
  const server = createServer(async (req,res) => {
    state.calls.push(req.url)
    res.setHeader('Content-Type','application/json')
    if (req.headers.authorization !== `Bearer ${state.bearer}`) {
      res.statusCode = 401
      return res.end(JSON.stringify({error:'fixture upstream detail'}))
    }
    assert.equal(req.headers['x-routewise-bridge'], 'acp')
    if (req.method === 'GET' && req.url === '/v1/models') {
      return res.end(JSON.stringify({data:state.ids.map(id=>({id}))}))
    }
    if (req.method === 'POST' && req.url === '/v1/chat/completions') {
      let body = ''
      for await (const chunk of req) body += chunk
      const chat = JSON.parse(body)
      state.chats.push({...chat, sessionId:req.headers['x-routewise-session']})
      return res.end(JSON.stringify({choices:[{message:{content:'fixture reply'}}]}))
    }
    res.writeHead(404).end()
  })
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  t.after(() => { server.closeAllConnections(); server.close() })
  if (tokenFile) await writeFile(file, `${initial}\n`, {mode:0o600})
  const child = spawn(process.execPath, [fileURLToPath(new URL('routewise-acp.mjs',import.meta.url))], {
    env:{HOME:dir, ROUTEWISE_URL:`http://127.0.0.1:${server.address().port}`, ROUTEWISE_TOKEN:tokenFile?'unused':initial,
      ...(tokenFile ? {ROUTEWISE_TOKEN_FILE:file} : {}), ...env}, stdio:['pipe','pipe','pipe']
  })
  const closed = once(child,'close')
  child.stdin.on('error',()=>{})
  child.stderr.resume()
  const lines = createInterface({input:child.stdout})[Symbol.asyncIterator]()
  t.after(async () => { child.kill('SIGKILL'); await closed })
  let sequence = 0
  async function rpc(method,params) {
    const id = ++sequence
    child.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params})+'\n')
    const updates = []
    let timer
    try {
      const deadline = new Promise((_, reject) => { timer = setTimeout(() => reject(Error(`ACP response timed out: ${method}`)), 3000) })
      for (;;) {
        const {value,done} = await Promise.race([lines.next(), deadline])
        assert.equal(done,false,`adapter exited before ${method} response`)
        const response = JSON.parse(value)
        assert.equal(response.jsonrpc,'2.0')
        if (response.method === 'session/update') { updates.push(response.params); continue }
        assert.equal(response.id,id)
        return {...response,updates}
      }
    } finally { clearTimeout(timer) }
  }
  assert.equal((await rpc('initialize',{protocolVersion:1,clientCapabilities:{}})).result.protocolVersion,1)
  assert.deepEqual(state.calls,[])
  return {state, file, rpc, start:()=>rpc('session/new',{cwd:dir,mcpServers:[]}),
    prompt:(sessionId,text)=>rpc('session/prompt',{sessionId,prompt:[{type:'text',text}]})}
}

function choice(ids, currentValue) {
  return [{id:'model',name:'Model',category:'model',type:'select',currentValue,
    options:ids.map(value=>({value,name:value}))}]
}

test('authenticated discovery exposes exact IDs in both ACP selectors', async t => {
  const {state,start} = await fixture(t)
  const {result} = await start()
  assert.deepEqual(state.calls,['/v1/models'])
  assert.deepEqual(result.configOptions,choice(state.ids,'auto'))
  assert.deepEqual(result.models,{currentModelId:'auto',availableModels:state.ids.map(modelId=>({modelId,name:modelId}))})
})

test('both selection methods affect only their session and keep its history', async t => {
  const {state,start,rpc,prompt} = await fixture(t)
  const {sessionId:a} = (await start()).result
  const {sessionId:b} = (await start()).result
  assert.notEqual(a,b)
  assert.deepEqual((await rpc('session/set_config_option',{sessionId:a,configId:'model',value:direct})).result,
    {configOptions:choice(state.ids,direct)})
  const first = await prompt(a,'first')
  assert.deepEqual(first.updates,[{sessionId:a,update:{sessionUpdate:'agent_message_chunk',
    content:{type:'text',text:'fixture reply'}}}])
  assert.equal(first.result.stopReason,'end_turn')
  assert.deepEqual((await rpc('session/set_model',{sessionId:a,modelId:profile})).result,{})
  assert.equal((await rpc('session/set_model',{sessionId:a,modelId:'not-advertised'})).error.code,-32602)
  assert.equal((await rpc('session/set_config_option',{sessionId:a,configId:'other',value:'auto'})).error.code,-32602)
  assert.equal((await rpc('session/prompt',{sessionId:a,prompt:[{type:'image'}]})).error.code,-32602)
  assert.equal((await prompt(b,'other session')).result.stopReason,'end_turn')
  assert.equal((await prompt(a,'continuation')).result.stopReason,'end_turn')
  assert.deepEqual(state.chats.map(({model,messages,sessionId,stream})=>[model,messages.map(m=>m.content),sessionId,stream]),
    [[direct,['first'],a,false],['auto',['other session'],b,false],[profile,['first','fixture reply','continuation'],a,false]])
})

test('token file wins over legacy env, reloads on rotation and fails closed', async t => {
  const {state,file,start,rpc,prompt} = await fixture(t,{},true)
  const {sessionId} = (await start()).result
  state.bearer = randomUUID()
  const revoked = await prompt(sessionId,'revoked')
  assert.match(revoked.error.message,/^Routewise HTTP 401;/)
  assert.deepEqual(revoked.updates,[])
  assert.deepEqual(state.calls,['/v1/models','/v1/models'])
  await writeFile(file,state.bearer)
  assert.deepEqual((await rpc('session/set_model',{sessionId,modelId:direct})).result,{})
  assert.equal((await prompt(sessionId,'restored')).result.stopReason,'end_turn')
  assert.deepEqual(state.chats.map(chat=>[chat.model,chat.messages.map(m=>m.content)]),[[direct,['restored']]])
  await rm(file)
  const requestCount = state.calls.length
  assert.match((await start()).error.message,/ROUTEWISE_TOKEN_FILE/)
  assert.equal(state.calls.length,requestCount)
})

test('live model removal and deny-all do not silently reroute', async t => {
  const {state,start,rpc,prompt} = await fixture(t,{ROUTEWISE_MODEL:direct})
  const {sessionId,models} = (await start()).result
  assert.equal(models.currentModelId,direct)
  state.ids = [profile]
  const removed = await prompt(sessionId,'do not forward')
  assert.match(removed.error.message,/model is no longer available/i)
  assert.deepEqual(removed.updates,[])
  assert.deepEqual(state.chats,[])
  assert.match((await start()).error.message,/ROUTEWISE_MODEL/)
  assert.deepEqual((await rpc('session/set_config_option',{sessionId,configId:'model',value:profile})).result,
    {configOptions:choice([profile],profile)})
  assert.equal((await prompt(sessionId,'accepted')).result.stopReason,'end_turn')
  assert.equal(state.chats[0].model,profile)
  state.ids = []
  assert.match((await start()).error.message,/No Routewise models/)
})

test('an empty configured token file path does not use the legacy bearer', async t => {
  const {state,start} = await fixture(t,{ROUTEWISE_TOKEN_FILE:''})
  assert.match((await start()).error?.message ?? '',/ROUTEWISE_TOKEN_FILE/)
  assert.deepEqual(state.calls,[])
})

test('a scoped catalog without auto defaults to its first advertised ID', async t => {
  const {state,start,prompt} = await fixture(t,{ROUTEWISE_TOKEN:undefined},true)
  state.ids = [direct,profile]
  const {sessionId,configOptions} = (await start()).result
  assert.deepEqual(configOptions,choice(state.ids,direct))
  assert.equal((await prompt(sessionId,'scoped')).result.stopReason,'end_turn')
  assert.equal(state.chats[0].model,direct)
})
