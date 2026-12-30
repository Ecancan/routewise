#!/usr/bin/env node
// ACP v1 stdio agent. stdout is reserved for JSON-RPC.
import { createInterface } from 'node:readline'
import { randomUUID } from 'node:crypto'
const { ROUTEWISE_URL, ROUTEWISE_TOKEN, ROUTEWISE_MODEL='auto' } = process.env
let endpoint
try {
  endpoint = new URL('/v1/chat/completions', ROUTEWISE_URL)
  if (!ROUTEWISE_TOKEN || endpoint.username || endpoint.password || !(endpoint.protocol === 'https:' ||
    (endpoint.protocol === 'http:' && endpoint.hostname === '127.0.0.1'))) throw Error()
} catch { console.error('Set ROUTEWISE_URL (HTTPS or local loopback) and ROUTEWISE_TOKEN'); process.exit(1) }
const sessions = new Map()
let ready = false
const send = obj => process.stdout.write(JSON.stringify({jsonrpc:'2.0', ...obj})+'\n')
async function handle(line) {
  let req
  try { req = JSON.parse(line) } catch { return send({id:null,error:{code:-32700,message:'Parse error'}}) }
  const {id,method,params} = req ?? {}
  const ok = result => send({id,result})
  const fail = (code,message) => send({id:id??null,error:{code,message}})
  if (req?.jsonrpc !== '2.0' || typeof method !== 'string') return fail(-32600,'Invalid request')
  const sessionId = params?.sessionId
  const session = sessions.get(sessionId)
  if (id === undefined) {
    if (method === 'session/cancel') session?.active?.abort()
    return
  }
  if (method === 'initialize') {
    ready = true
    return ok({protocolVersion:1,agentInfo:{name:'routewise',version:'0.1.0'},agentCapabilities:{loadSession:false},authMethods:[]})
  }
  if (!ready) return fail(-32002,'Initialize first')
  if (method === 'session/new') {
    const key = randomUUID()
    sessions.set(key,{messages:[]})
    return ok({sessionId:key})
  }
  if (method !== 'session/prompt') return fail(-32601,'Method not found')
  if (!session || !Array.isArray(params.prompt) || !params.prompt.length ||
    !params.prompt.every(p=>p?.type==='text' && typeof p.text==='string')) return fail(-32602,'Expected a valid session and text blocks')
  if (session.active) return fail(-32000,'Session busy')
  const active = session.active = new AbortController()
  const messages = [...session.messages,{role:'user',content:params.prompt.map(p=>p.text).join('\n')}]
  try {
    const response = await fetch(endpoint,{method:'POST',redirect:'error',signal:AbortSignal.any([active.signal,AbortSignal.timeout(240000)]),
      headers:{'Content-Type':'application/json',Authorization:`Bearer ${ROUTEWISE_TOKEN}`,'X-Routewise-Client':'routewise-acp','X-Routewise-Bridge':'acp','X-Routewise-Session':sessionId},
      body:JSON.stringify({model:ROUTEWISE_MODEL,stream:false,messages})})
    if (!response.ok) return fail(-32000,`Routewise HTTP ${response.status}; check access and ACP settings`)
    const text = (await response.json()).choices?.[0]?.message?.content
    if (typeof text !== 'string') throw Error()
    session.messages = [...messages,{role:'assistant',content:text}]
    send({method:'session/update',params:{sessionId,update:{sessionUpdate:'agent_message_chunk',content:{type:'text',text}}}})
    ok({stopReason:'end_turn'})
  } catch {
    if (active.signal.aborted) ok({stopReason:'cancelled'})
    else fail(-32000,'Routewise request failed')
  } finally {session.active = null}
}
const input = createInterface({input:process.stdin})
input.on('line',handle)
input.on('close',()=>{ for (const session of sessions.values()) session.active?.abort() })
