import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { createServer } from 'node:http'
import { createInterface } from 'node:readline'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { test } from 'node:test'

const direct = 'custom/vendor/chat/model'
const profile = 'auto-research'

test('long ACP retries denied admission without replaying the shell', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  Object.assign(state,{failChatAt:2, failChatStatus:429, admission:true, deadline:10000})
  state.respond = (_,n) => ({choices:[{message:n===1 ? {tool_calls:[{id:'one',type:'function',function:{name:'shell',arguments:'{"command":"printf x >> counter"}'}}]} : {content:'done'}}]})
  assert.equal((await prompt(sessionId,'record')).result?.stopReason,'end_turn')
  assert.equal(state.chats.length,3)
  assert.deepEqual(state.chats[1],state.chats[2])
  assert.equal(await readFile(join(dir,'counter'),'utf8'),'x')
})

test('long ACP stages 64 ordered pieces across a 502 and limits wire history', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  const part = 'abcdef'.repeat(3000)
  const pieces = Array.from({length:64},(_,i)=>`${i}:${part}`)
  state.deadline = 15000
  state.failChatAt = 5
  let i=0
  state.respond = () => {
    if (i===pieces.length) return {choices:[{message:{content:'finished'}}]}
    const args={path:'big.txt',part:i,more:i<63,content:pieces[i]}
    return {choices:[{message:{tool_calls:[{id:`p${i++}`,type:'function',function:{name:'write_file',arguments:JSON.stringify(args)}}]}}]}
  }
  assert.match((await prompt(sessionId,'build large file')).error.message,/502/)
  assert.match(state.chats[1].messages.at(-1).content,/ACP checkpoint: next part 1/)
  await assert.rejects(readFile(join(dir,'big.txt')),{code:'ENOENT'})
  const r = await prompt(sessionId,'continue')
  assert.equal(r.result?.stopReason,'end_turn')
  assert.equal(i,64)
  assert.ok(Math.max(...state.chats.map(c=>Buffer.byteLength(JSON.stringify(c))))<200000)
  assert.equal((await readFile(join(dir,'big.txt'),'utf8'))===pieces.join(''),true)
})

test('long ACP shrinks bulk on admission refusal without losing call IDs', async t => {
  const {state,start,prompt} = await fixture(t)
  const {sessionId} = (await start()).result
  Object.assign(state,{failChatAt:4,failChatStatus:429,admission:true,deadline:10000})
  state.respond = (_,n) => ({choices:[{message:n<=3 ? {tool_calls:[{id:`w${n}`,type:'function',function:{name:'write_file',arguments:JSON.stringify({path:`file${n}`,content:'a'.repeat(14000)})}}]} : {content:'done'}}]})
  assert.equal((await prompt(sessionId,'build')).result.stopReason,'end_turn')
  const [before,after] = state.chats.slice(-2)
  assert.ok(JSON.stringify(after).length < JSON.stringify(before).length-25000)
  assert.deepEqual(after.messages.filter(m=>m.role==='tool').map(m=>m.tool_call_id),['w1','w2','w3'])
})

test('progress guard continues past 512 distinct rounds with bounded paired history', async t => {
  const {state,start,prompt} = await fixture(t)
  const {sessionId} = (await start()).result
  state.deadline=60000
  await writeFile(join(state.dir,'many.txt'),Array.from({length:520},(_,i)=>String(i)).join('\n'))
  state.respond = (_,n) => ({choices:[{message:n>520 ? {content:'finished'} : {tool_calls:[{id:`l${n}`,type:'function',function:{name:'read_file',arguments:JSON.stringify({path:'many.txt',offset:n,limit:1})}}]}}]})
  const reply=await prompt(sessionId,'inspect paths')
  assert.equal(reply.updates.at(-1).update.content.text,'finished')
  assert.equal(reply.updates.filter(x=>x.update.status==='completed').length,520)
  assert.equal(state.chats.length,521)
  const m=state.chats.at(-1).messages
  assert.ok(m.length<180)
  assert.equal(m.find(x=>x.role==='user').content,'inspect paths')
  assert.equal(m.at(-1).tool_call_id,'l520')
  assert.deepEqual(m.flatMap(x=>x.tool_calls?.map(c=>c.id)??[]),m.filter(x=>x.role==='tool').map(x=>x.tool_call_id))
})

test('progress guard pauses repeated identical calls without reporting completion', async t => {
  const {state,start,prompt} = await fixture(t)
  const {sessionId} = (await start()).result
  state.respond=(_,n)=>({choices:[{message:n>10?{content:'not expected'}:{tool_calls:[{id:`r${n}`,type:'function',function:{name:'list',arguments:'{}'}}]}}]})
  const r=await prompt(sessionId,'inspect')
  assert.equal(r.result?.stopReason,'max_turn_requests')
  assert.ok(state.chats.length<10)
  state.respond=null
  assert.equal((await prompt(sessionId,'resume')).result.stopReason,'end_turn')
})

async function fixture(t, env = {}, tokenFile = false) {
  const dir = await mkdtemp(fileURLToPath(new URL('.stdio-', import.meta.url)))
  t.after(() => rm(dir, {recursive:true, force:true}))
  const file = join(dir, 'bearer')
  const initial = randomUUID()
  const state = {dir,ids:['auto', direct, profile], bearer:initial, calls:[], chats:[],
    policy:{enabled:true,tools:{enabled:true,allowed:[],blocked:[]}}, respond:null}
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
    if (req.method === 'GET' && req.url === '/v1/acp/policy') {
      if (!state.policy) { res.statusCode = 404; return res.end('{}') }
      return res.end(JSON.stringify(state.policy))
    }
    if (req.method === 'POST' && req.url === '/v1/chat/completions') {
      let body = ''
      for await (const chunk of req) body += chunk
      const chat = JSON.parse(body)
      state.chats.push({...chat, sessionId:req.headers['x-routewise-session']})
      if (state.failChatAt === state.chats.length) {
        res.statusCode = state.failChatStatus ?? 502
        if (state.admission) return res.end(JSON.stringify({error:{message:'Inference admission denied'}}))
        return res.end(JSON.stringify({error:'fixture upstream detail must stay private'}))
      }
      const reply = state.respond ? state.respond(chat, state.chats.length) : {choices:[{message:{content:'fixture reply'}}]}
      return res.end(JSON.stringify(reply))
    }
    res.writeHead(404).end()
  })
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  t.after(() => { server.closeAllConnections(); server.close() })
  if (tokenFile) await writeFile(file, `${initial}\n`, {mode:0o600})
  const child = spawn(process.execPath, [fileURLToPath(new URL('routewise-acp.mjs',import.meta.url))], {
    env:{HOME:dir, PATH:process.env.PATH, ROUTEWISE_URL:`http://127.0.0.1:${server.address().port}`, ROUTEWISE_TOKEN:tokenFile?'unused':initial,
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
      const deadline = new Promise((_, reject) => { timer = setTimeout(() => reject(Error(`ACP response timed out: ${method}`)), state.deadline ?? 3000) })
      for (;;) {
        const {value,done} = await Promise.race([lines.next(), deadline])
        assert.equal(done,false,`adapter exited before ${method} response`)
        const response = JSON.parse(value)
        assert.equal(response.jsonrpc,'2.0')
        if (response.method === 'session/update') { updates.push(response.params); continue }
        if (response.method === 'session/request_permission' && response.id !== undefined) {
          state.permissionRequests = [...(state.permissionRequests ?? []), response.params]
          const options = response.params?.options ?? []
          const pick = options.find(o => o.optionId === 'choice-1') ?? options[0]
          child.stdin.write(JSON.stringify({jsonrpc:'2.0', id:response.id,
            result:{outcome:{outcome:'selected', optionId:pick?.optionId ?? 'skip'}}})+'\n')
          continue
        }
        assert.equal(response.id,id)
        return {...response,updates}
      }
    } finally { clearTimeout(timer) }
  }
  assert.equal((await rpc('initialize',{protocolVersion:1,clientCapabilities:{}})).result.protocolVersion,1)
  assert.deepEqual(state.calls,[])
  return {state, file, dir, rpc, start:(mcpServers=[])=>rpc('session/new',{cwd:dir,mcpServers}),
    prompt:(sessionId,text)=>rpc('session/prompt',{sessionId,prompt:[{type:'text',text}]})}
}

test('ACP supplies the local session environment on every turn without leaking another session', async t => {
  const {state,start,rpc,prompt,dir} = await fixture(t)
  const {sessionId:a} = (await start()).result
  const other = join(dir, 'other-project')
  await mkdir(other)
  const {sessionId:b} = (await rpc('session/new', {cwd:other,mcpServers:[]})).result
  await prompt(a, 'Inspect the current project')
  await prompt(b, 'Inspect this project instead')
  await prompt(a, 'Continue')
  for (const [index,cwd] of [[0,dir],[1,other],[2,dir]]) {
    const message = state.chats[index].messages[0]
    assert.equal(message.role, 'system')
    assert.match(message.content, /Routewise ACP/)
    assert.ok(message.content.includes(`Working directory: ${cwd}`))
    assert.ok(message.content.includes(`Home directory: ${dir}`))
    assert.ok(message.content.includes(`Platform: ${process.platform}`))
    assert.match(message.content, /tools execute.*adapter.*not.*inference server/i)
    assert.match(message.content, /skills_list.*skill_view/)
    assert.match(message.content, /small, independent edits.*one tool call at a time/i)
    assert.equal(state.chats[index].messages.filter(m => m.role === 'system').length, 1)
  }
})

test('a 502 after a side effect preserves the prompt and completed tool result without replay', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  state.failChatAt = 2
  state.respond = (_chat, n) => n === 1
    ? {choices:[{message:{role:'assistant',content:'Recording progress',tool_calls:[
        {id:'once',type:'function',function:{name:'shell',arguments:JSON.stringify({command:'printf x >> counter.txt'})}}
      ]}}]}
    : {choices:[{message:{role:'assistant',content:'Resumed'}}]}
  const failed = await prompt(sessionId, 'Implement the original project task')
  assert.match(failed.error.message, /502/)
  assert.equal(failed.error.code, -32603, 'an upstream outage is not ACP authentication-required (-32000)')
  assert.equal(await readFile(join(dir, 'counter.txt'), 'utf8'), 'x')
  assert.equal((await prompt(sessionId, 'Try again')).result.stopReason, 'end_turn')
  const messages = state.chats.at(-1).messages.filter(m => m.role !== 'system')
  assert.deepEqual(messages.map(m => m.role), ['user','assistant','tool','user'])
  assert.equal(messages[0].content, 'Implement the original project task')
  assert.equal(messages[1].tool_calls[0].id, 'once')
  assert.equal(messages[2].tool_call_id, 'once')
  assert.match(messages[2].content, /Exit code: 0/)
  assert.equal(messages[3].content, 'Try again')
  assert.equal(await readFile(join(dir, 'counter.txt'), 'utf8'), 'x')
})

test('missing session and terminal working directories report the directory instead of a missing shell', async t => {
  const {state,start,rpc,prompt,dir} = await fixture(t)
  const missing = join(dir, 'missing-project')
  const invalid = await rpc('session/new', {cwd:missing,mcpServers:[]})
  assert.match(invalid.error?.message ?? '', /working directory.*does not exist/i)
  assert.ok(invalid.error.message.includes(missing))
  const {sessionId} = (await start()).result
  state.respond = (_chat,n) => n === 1 ? {choices:[{message:{role:'assistant',tool_calls:[
    {id:'fg',type:'function',function:{name:'terminal',arguments:JSON.stringify({command:'pwd',workdir:missing})}},
    {id:'bg',type:'function',function:{name:'shell',arguments:JSON.stringify({command:'pwd',workdir:missing,background:true})}},
    {id:'good',type:'function',function:{name:'terminal',arguments:JSON.stringify({command:'pwd'})}}
  ]}}]} : {choices:[{message:{content:'Checked'}}]}
  const result = await prompt(sessionId, 'Check working directories')
  const outputs = result.updates.filter(u => u.update.sessionUpdate === 'tool_call_update').map(u => u.update)
  assert.deepEqual(outputs.map(u => u.status), ['failed','failed','completed'])
  for (const output of outputs.slice(0,2)) {
    assert.match(output.content[0].content.text, /working directory.*does not exist/i)
    assert.ok(output.content[0].content.text.includes(missing))
    assert.doesNotMatch(output.content[0].content.text, /spawn .*ENOENT/)
  }
  assert.ok(outputs[2].content[0].content.text.includes(dir))
})

test('only HTTP 401 requests ACP authentication, not forbidden, quota or upstream failures', async t => {
  const {state,start,prompt} = await fixture(t)
  for (const status of [401,403,429,502,503]) {
    const {sessionId} = (await start()).result
    state.failChatAt = state.chats.length + 1
    state.failChatStatus = status
    const response = await prompt(sessionId, `Read-only error classification ${status}`)
    assert.equal(response.error.code, status === 401 ? -32000 : -32603)
    assert.match(response.error.message, new RegExp(`HTTP ${status}`))
    assert.doesNotMatch(response.error.message, /fixture upstream detail/)
    if (status >= 500) assert.doesNotMatch(response.error.message, /check access/i)
  }
})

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
  assert.deepEqual(state.chats.map(({model,messages,sessionId,stream})=>[model,messages.filter(m=>m.role!=='system').map(m=>m.content),sessionId,stream]),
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
  assert.deepEqual(state.chats.map(chat=>[chat.model,chat.messages.filter(m=>m.role!=='system').map(m=>m.content)]),[[direct,['restored']]])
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

test('the bridge offers every ACP tool, executes a read_file loop and reports ACP tool updates', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  await writeFile(join(dir,'note.txt'), 'hello\nworld\n')
  let turn = 0
  state.respond = () => {
    turn++
    if (turn === 1) return {choices:[{message:{role:'assistant',content:null,tool_calls:[
      {id:'call_1',type:'function',function:{name:'read_file',arguments:JSON.stringify({path:'note.txt'})}}]}}]}
    return {choices:[{message:{role:'assistant',content:'done'}}]}
  }
  const res = await prompt(sessionId,'read note')
  assert.equal(res.result.stopReason,'end_turn')
  assert.deepEqual(state.chats[0].tools.map(t=>t.function.name),
    ['read_file','write_file','patch','search_files','terminal','execute_code','web_search','web_extract','todo_list',
      'delegate_task','clarify','skills_list','skill_view','read','write','edit','grep','glob','list','shell','bash',
      'webfetch','websearch','todowrite','todoread','question','subagent','task','skill'])
  const updates = res.updates.map(u=>u.update)
  const started = updates.find(u=>u.sessionUpdate==='tool_call')
  assert.equal(started.toolCallId,'call_1')
  assert.equal(started.kind,'read')
  assert.equal(started.title,'read_file: note.txt')
  assert.equal(started.locations[0].path, join(dir,'note.txt'))
  const finished = updates.find(u=>u.sessionUpdate==='tool_call_update')
  assert.equal(finished.toolCallId,'call_1')
  assert.equal(finished.status,'completed')
  assert.match(finished.content[0].content.text,/1\|hello\n2\|world/)
  assert.equal(state.chats[1].messages.at(-1).role,'tool')
  assert.equal(state.chats[1].messages.at(-1).tool_call_id,'call_1')
  assert.match(state.chats[1].messages.at(-1).content,/1\|hello/)
  assert.deepEqual(updates.filter(u=>u.sessionUpdate==='agent_message_chunk').map(u=>u.content.text), ['done'])
})

test('dashboard policy filters offered tools and an unavailable policy fails closed', async t => {
  const {state,start,prompt} = await fixture(t)
  const {sessionId} = (await start()).result
  state.policy = {enabled:true,tools:{enabled:true,allowed:['read_file','terminal','write_file'],blocked:['terminal']}}
  await prompt(sessionId,'one')
  assert.deepEqual(state.chats[0].tools.map(t=>t.function.name), ['read_file','write_file'])
  state.policy = {enabled:true,tools:{enabled:false,allowed:[],blocked:[]}}
  await prompt(sessionId,'two')
  assert.equal(state.chats[1].tools, undefined)
  state.policy = null
  await prompt(sessionId,'three')
  assert.equal(state.chats[2].tools, undefined)
})

test('a tool outside the allowed policy is refused without running', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  state.policy = {enabled:true,tools:{enabled:true,allowed:['read_file'],blocked:[]}}
  let turn = 0
  state.respond = () => {
    turn++
    if (turn === 1) return {choices:[{message:{role:'assistant',content:null,tool_calls:[
      {id:'bad',type:'function',function:{name:'terminal',arguments:JSON.stringify({command:'touch nope.txt'})}}]}}]}
    return {choices:[{message:{role:'assistant',content:'refused'}}]}
  }
  const res = await prompt(sessionId,'try terminal')
  assert.equal(res.result.stopReason,'end_turn')
  const finished = res.updates.map(u=>u.update).find(u=>u.sessionUpdate==='tool_call_update')
  assert.equal(finished.status,'failed')
  assert.match(finished.content[0].content.text,/not available/)
  assert.match(state.chats[1].messages.at(-1).content,/not available/)
  await assert.rejects(readFile(join(dir,'nope.txt')))
})

test('edits require read_file first, patch and write land on disk, terminal runs in the session folder', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  await writeFile(join(dir,'target.txt'), 'alpha\nbeta\n')
  const steps = [
    {name:'patch', args:{path:'target.txt', old_string:'beta', new_string:'gamma'}},
    {name:'read_file', args:{path:'target.txt'}},
    {name:'patch', args:{path:'target.txt', old_string:'beta', new_string:'gamma'}},
    {name:'write_file', args:{path:'new/created.txt', content:'fresh'}},
    {name:'terminal', args:{command:'pwd && cat target.txt'}},
  ]
  let turn = 0
  state.respond = () => {
    const index = turn++
    if (index < steps.length) return {choices:[{message:{role:'assistant',content:null,tool_calls:[
      {id:`c${index}`,type:'function',function:{name:steps[index].name,arguments:JSON.stringify(steps[index].args)}}]}}]}
    return {choices:[{message:{role:'assistant',content:'all done'}}]}
  }
  const res = await prompt(sessionId,'edit')
  assert.equal(res.result.stopReason,'end_turn')
  const toolMessages = state.chats.at(-1).messages.filter(m=>m.role==='tool').map(m=>m.content)
  assert.match(toolMessages[0], /Refusing to change/)
  assert.match(toolMessages[2], /Patched target\.txt/)
  assert.equal(await readFile(join(dir,'target.txt'),'utf8'), 'alpha\ngamma\n')
  assert.equal(await readFile(join(dir,'new/created.txt'),'utf8'), 'fresh')
  assert.ok(toolMessages[4].includes(`${dir}\nalpha\ngamma`), toolMessages[4])
  const statuses = res.updates.map(u=>u.update).filter(u=>u.sessionUpdate==='tool_call_update').map(u=>u.status)
  assert.deepEqual(statuses, ['failed','completed','completed','completed','completed'])
  assert.deepEqual(res.updates.map(u=>u.update).filter(u=>u.sessionUpdate==='agent_message_chunk').map(u=>u.content.text), ['all done'])
})

test('search_files finds content and file names and execute_code runs a script', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  await writeFile(join(dir,'a.txt'), 'hello foo\nworld\n')
  await writeFile(join(dir,'b.md'), 'foo baz\n')
  const steps = [
    {name:'search_files', args:{pattern:'foo', file_glob:'*.txt'}},
    {name:'search_files', args:{pattern:'*.md', target:'files'}},
    {name:'execute_code', args:{code:'print(6*7)'}},
    {name:'todo_list', args:{todos:[{id:'1',content:'check',status:'completed'}]}},
  ]
  let turn = 0
  state.respond = () => {
    const index = turn++
    if (index < steps.length) return {choices:[{message:{role:'assistant',content:null,tool_calls:[
      {id:`s${index}`,type:'function',function:{name:steps[index].name,arguments:JSON.stringify(steps[index].args)}}]}}]}
    return {choices:[{message:{role:'assistant',content:'searched'}}]}
  }
  const res = await prompt(sessionId,'search')
  assert.equal(res.result.stopReason,'end_turn')
  const toolMessages = state.chats.at(-1).messages.filter(m=>m.role==='tool').map(m=>m.content)
  assert.match(toolMessages[0], /"path":"a\.txt"/)
  assert.ok(!toolMessages[0].includes('b.md'), toolMessages[0])
  assert.match(toolMessages[1], /"files":\["b\.md"\]/)
  assert.match(toolMessages[2], /Exit code: 0\n42/)
  assert.match(toolMessages[3], /"status": "completed"/)
})

test('OpenCode-style aliases read, edit, grep, glob, list and shell work on the session folder', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  await writeFile(join(dir,'a.txt'), 'one two\n')
  await writeFile(join(dir,'b.py'), 'print(1)\n')
  const steps = [
    {name:'read', args:{path:'a.txt'}},
    {name:'edit', args:{path:'a.txt', oldString:'two', newString:'three'}},
    {name:'grep', args:{pattern:'three', include:'*.txt'}},
    {name:'glob', args:{pattern:'**/*.py'}},
    {name:'list', args:{path:'.'}},
    {name:'bash', args:{command:'pwd', timeout:5000}},
    {name:'todowrite', args:{todos:[{content:'step', status:'in_progress'}]}},
    {name:'todoread', args:{}},
  ]
  let turn = 0
  state.respond = () => {
    const index = turn++
    if (index < steps.length) return {choices:[{message:{role:'assistant',content:null,tool_calls:[
      {id:`o${index}`,type:'function',function:{name:steps[index].name,arguments:JSON.stringify(steps[index].args)}}]}}]}
    return {choices:[{message:{role:'assistant',content:'aliases done'}}]}
  }
  const res = await prompt(sessionId,'use opencode tools')
  assert.equal(res.result.stopReason,'end_turn')
  const toolMessages = state.chats.at(-1).messages.filter(m=>m.role==='tool').map(m=>m.content)
  assert.match(toolMessages[0], /1\|one two/)
  assert.match(toolMessages[1], /Patched a\.txt/)
  assert.equal(await readFile(join(dir,'a.txt'),'utf8'), 'one three\n')
  assert.match(toolMessages[2], /"path":"a\.txt"/)
  assert.match(toolMessages[2], /one three/)
  assert.match(toolMessages[3], /"files":\["b\.py"\]/)
  assert.match(toolMessages[4], /"entries":\["a\.txt","b\.py"\]/)
  assert.ok(toolMessages[5].includes(`Exit code: 0\n${dir}`), toolMessages[5])
  assert.match(toolMessages[6], /"status": "in_progress"/)
  assert.match(toolMessages[7], /"total": 1/)
})

test('patch applies a multi-file V4A patch with update, add and delete', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  await writeFile(join(dir,'target.txt'), 'alpha\nbeta\n')
  await writeFile(join(dir,'old.txt'), 'remove me\n')
  const patchText = [
    '*** Begin Patch',
    '*** Update File: target.txt',
    '@@',
    ' alpha',
    '-beta',
    '+gamma',
    '*** Add File: added/created.txt',
    '+fresh',
    '*** Delete File: old.txt',
    '*** End Patch',
  ].join('\n')
  const steps = [
    {name:'read_file', args:{path:'target.txt'}},
    {name:'read_file', args:{path:'old.txt'}},
    {name:'patch', args:{mode:'patch', patch:patchText}},
  ]
  let turn = 0
  state.respond = () => {
    const index = turn++
    if (index < steps.length) return {choices:[{message:{role:'assistant',content:null,tool_calls:[
      {id:`p${index}`,type:'function',function:{name:steps[index].name,arguments:JSON.stringify(steps[index].args)}}]}}]}
    return {choices:[{message:{role:'assistant',content:'patched'}}]}
  }
  const res = await prompt(sessionId,'apply patch')
  assert.equal(res.result.stopReason,'end_turn')
  const toolMessages = state.chats.at(-1).messages.filter(m=>m.role==='tool').map(m=>m.content)
  assert.match(toolMessages[2], /Applied patch: updated target\.txt; added added\/created\.txt; deleted old\.txt/)
  assert.equal(await readFile(join(dir,'target.txt'),'utf8'), 'alpha\ngamma\n')
  assert.equal(await readFile(join(dir,'added/created.txt'),'utf8'), 'fresh\n')
  await assert.rejects(readFile(join(dir,'old.txt')))
})

test('skills_list and skill load a local SKILL.md, question asks the editor, and subagent runs a nested loop', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  await mkdir(join(dir,'.opencode','skills','demo'), {recursive:true})
  await writeFile(join(dir,'.opencode','skills','demo','SKILL.md'), '---\nname: demo\ndescription: Demo skill\n---\n# Demo\nFollow the steps.\n')
  const steps = [
    {name:'skills_list', args:{}},
    {name:'skill', args:{name:'demo'}},
    {name:'question', args:{question:'Pick one', choices:['A','B']}},
    {name:'subagent', args:{prompt:'say hi'}},
  ]
  let parentTurn = 0
  state.respond = chat => {
    if (chat.messages[0]?.content?.includes('You are a focused subagent')) return {choices:[{message:{role:'assistant',content:'sub result'}}]}
    const index = parentTurn++
    if (index < steps.length) return {choices:[{message:{role:'assistant',content:null,tool_calls:[
      {id:`q${index}`,type:'function',function:{name:steps[index].name,arguments:JSON.stringify(steps[index].args)}}]}}]}
    return {choices:[{message:{role:'assistant',content:'all tools done'}}]}
  }
  const res = await prompt(sessionId,'skills question subagent')
  assert.equal(res.result.stopReason,'end_turn')
  const toolMessages = state.chats.at(-1).messages.filter(m=>m.role==='tool').map(m=>m.content)
  assert.match(toolMessages[0], /"name":"demo"/)
  assert.match(toolMessages[1], /Follow the steps\./)
  assert.equal(toolMessages[2], 'B')
  assert.equal(toolMessages[3], 'sub result')
  assert.equal(state.permissionRequests.length, 1)
  assert.equal(state.permissionRequests[0].toolCall.title, 'Pick one')
  const childChat = state.chats.find(c => c.messages[0]?.content?.includes('You are a focused subagent'))
  assert.ok(childChat)
  assert.ok(childChat.messages[0].content.includes(`Working directory: ${dir}`))
  assert.ok(childChat.messages[0].content.includes(`Home directory: ${dir}`))
  assert.ok(!childChat.tools.some(t => ['subagent','task','delegate_task'].includes(t.function.name)))
})

const mcpStdioFixture = `import { createInterface } from 'node:readline'
const lines = createInterface({input:process.stdin})
lines.on('line', line => {
  const msg = JSON.parse(line)
  if (msg.method === 'initialize') return process.stdout.write(JSON.stringify({jsonrpc:'2.0', id:msg.id, result:{protocolVersion:'2025-06-18', capabilities:{tools:{}}, serverInfo:{name:'fixture', version:'1'}}})+'\\n')
  if (msg.method === 'tools/list') return process.stdout.write(JSON.stringify({jsonrpc:'2.0', id:msg.id, result:{tools:[{name:'echo', description:'Echo text', inputSchema:{type:'object', properties:{text:{type:'string'}}, required:['text']}}]}})+'\\n')
  if (msg.method === 'tools/call') return process.stdout.write(JSON.stringify({jsonrpc:'2.0', id:msg.id, result:{content:[{type:'text', text:'echo: '+String(msg.params.arguments?.text ?? '')}]}})+'\\n')
})
`

test('ACP connects to MCP servers from session/new and the dashboard policy, exposes and calls their tools', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const script = join(dir,'mcp-fixture.mjs')
  await writeFile(script, mcpStdioFixture)
  state.policy = {enabled:true, tools:{enabled:true,allowed:[],blocked:[]},
    mcp:[{name:'policy_srv', command:process.execPath, args:[script]}]}
  const {sessionId} = (await start([{name:'session_srv', command:process.execPath, args:[script]}])).result
  const steps = [
    {id:'m1', name:'acp__session_srv__echo', args:{text:'hi'}},
    {id:'m2', name:'acp__policy_srv__echo', args:{text:'yo'}},
  ]
  let turn = 0
  state.respond = () => {
    if (turn < steps.length) {
      const step = steps[turn++]
      return {choices:[{message:{role:'assistant',content:null,tool_calls:[
        {id:step.id,type:'function',function:{name:step.name,arguments:JSON.stringify(step.args)}}]}}]}
    }
    return {choices:[{message:{role:'assistant',content:'mcp done'}}]}
  }
  const res = await prompt(sessionId,'use mcp')
  assert.equal(res.result.stopReason,'end_turn')
  const offered = state.chats[0].tools.map(t => t.function.name)
  assert.ok(!offered.some(name => name.startsWith('mcp__')), 'Codex reserves mcp__')
  assert.ok(offered.includes('acp__session_srv__echo'), offered.join(','))
  assert.ok(offered.includes('acp__policy_srv__echo'))
  const toolMessages = state.chats.at(-1).messages.filter(m => m.role === 'tool').map(m => m.content)
  assert.equal(toolMessages[0], 'echo: hi')
  assert.equal(toolMessages[1], 'echo: yo')
  const update = res.updates.map(u => u.update).find(u => u.sessionUpdate === 'tool_call' && u.toolCallId === 'm1')
  assert.equal(update.title, 'mcp__session_srv__echo')
})

test('MCP tools honor the allowed and blocked lists, including a server name pattern', async t => {
  const {state,start,prompt,dir} = await fixture(t)
  const script = join(dir,'mcp-fixture.mjs')
  await writeFile(script, mcpStdioFixture)
  state.policy = {enabled:true, tools:{enabled:true,allowed:[],blocked:['policy_srv']},
    mcp:[{name:'policy_srv', command:process.execPath, args:[script]}]}
  const {sessionId} = (await start([{name:'session_srv', command:process.execPath, args:[script]}])).result
  await prompt(sessionId,'blocked server')
  const offered = state.chats[0].tools.map(t => t.function.name)
  assert.ok(offered.includes('acp__session_srv__echo'))
  assert.ok(!offered.includes('acp__policy_srv__echo'))
  state.policy = {enabled:true, tools:{enabled:true,allowed:['mcp__session_srv__echo'],blocked:[]},
    mcp:[{name:'policy_srv', command:process.execPath, args:[script]}]}
  await prompt(sessionId,'allowed one')
  assert.deepEqual(state.chats[1].tools.map(t => t.function.name), ['acp__session_srv__echo'])
})

test('ACP connects to a streamable HTTP MCP server and calls its tools', async t => {
  const {state,start,prompt} = await fixture(t)
  const calls = []
  const server = createServer(async (req, res) => {
    let body = ''
    for await (const chunk of req) body += chunk
    const msg = JSON.parse(body)
    calls.push(msg.method)
    if (msg.method === 'initialize') {
      res.setHeader('Mcp-Session-Id', 'http-session')
      res.setHeader('Content-Type', 'application/json')
      return res.end(JSON.stringify({jsonrpc:'2.0', id:msg.id, result:{protocolVersion:'2025-06-18', capabilities:{tools:{}}, serverInfo:{name:'http', version:'1'}}}))
    }
    if (msg.id === undefined) { res.statusCode = 202; return res.end() }
    res.setHeader('Content-Type', 'text/event-stream')
    let result
    if (msg.method === 'tools/list') result = {tools:[{name:'shout', description:'Upper case', inputSchema:{type:'object', properties:{text:{type:'string'}}}}]}
    if (msg.method === 'tools/call') result = {content:[{type:'text', text:String(msg.params.arguments?.text ?? '').toUpperCase()}]}
    res.end(`event: message\ndata: ${JSON.stringify({jsonrpc:'2.0', id:msg.id, result})}\n\n`)
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => { server.closeAllConnections(); server.close() })
  const url = `http://127.0.0.1:${server.address().port}/mcp`
  state.policy = {enabled:true, tools:{enabled:true,allowed:[],blocked:[]}, mcp:[{name:'http_srv', url}]}
  const {sessionId} = (await start()).result
  let turn = 0
  state.respond = () => {
    if (turn++ === 0) return {choices:[{message:{role:'assistant',content:null,tool_calls:[
      {id:'h1',type:'function',function:{name:'acp__http_srv__shout',arguments:JSON.stringify({text:'hello'})}}]}}]}
    return {choices:[{message:{role:'assistant',content:'http mcp done'}}]}
  }
  const res = await prompt(sessionId,'use http mcp')
  assert.equal(res.result.stopReason,'end_turn')
  assert.ok(state.chats[0].tools.some(t => t.function.name === 'acp__http_srv__shout'))
  assert.equal(state.chats.at(-1).messages.filter(m => m.role === 'tool').at(-1).content, 'HELLO')
  assert.deepEqual(calls.filter(m => m !== 'notifications/initialized'), ['initialize', 'tools/list', 'tools/call'])
})

test('prompt content blocks accept file attachments and images from the IDE', async t => {
  const {state,start,rpc,dir} = await fixture(t)
  const {sessionId} = (await start()).result
  await writeFile(join(dir,'attached.txt'), 'attachment body\n')
  const withFile = await rpc('session/prompt',{sessionId,prompt:[
    {type:'text', text:'summarize the attachment'},
    {type:'resource_link', uri:`file://${join(dir,'attached.txt')}`, name:'attached.txt', mimeType:'text/plain'},
  ]})
  assert.equal(withFile.result.stopReason,'end_turn')
  assert.equal(state.chats[0].messages[0].role, 'system')
  assert.match(state.chats[0].messages[1].content, /Attached file: attached\.txt/)
  assert.match(state.chats[0].messages[1].content, /attachment body/)
  assert.equal(state.chats[0].messages[2].content, 'summarize the attachment')
  const withImage = await rpc('session/prompt',{sessionId,prompt:[
    {type:'text', text:'look at this'},
    {type:'image', mimeType:'image/png', data:'AAAA'},
  ]})
  assert.equal(withImage.result.stopReason,'end_turn')
  const content = state.chats[1].messages.at(-1).content
  assert.ok(Array.isArray(content))
  assert.equal(content[0].text, 'look at this')
  assert.equal(content[1].image_url.url, 'data:image/png;base64,AAAA')
  const bad = await rpc('session/prompt',{sessionId,prompt:[{type:'mystery'}]})
  assert.equal(bad.error.code, -32602)
})
