#!/usr/bin/env node
// ACP v1 stdio agent. stdout is reserved for JSON-RPC.
import { createInterface } from 'node:readline'
import { randomUUID } from 'node:crypto'
import { readFile } from 'node:fs/promises'
const { ROUTEWISE_URL, ROUTEWISE_TOKEN_FILE, ROUTEWISE_TOKEN, ROUTEWISE_MODEL } = process.env
const useTokenFile = ROUTEWISE_TOKEN_FILE !== undefined
let endpoint, modelsEndpoint
try {
  endpoint = new URL('/v1/chat/completions', ROUTEWISE_URL)
  modelsEndpoint = new URL('/v1/models', endpoint)
  if ((!useTokenFile && !ROUTEWISE_TOKEN) || endpoint.username || endpoint.password || !(endpoint.protocol === 'https:' ||
    (endpoint.protocol === 'http:' && ['127.0.0.1','[::1]','localhost'].includes(endpoint.hostname)))) throw Error()
} catch { console.error('Set ROUTEWISE_URL (HTTPS or local loopback) and ROUTEWISE_TOKEN_FILE or ROUTEWISE_TOKEN'); process.exit(1) }
const sessions = new Map()
let ready = false
const send = obj => process.stdout.write(JSON.stringify({jsonrpc:'2.0', ...obj})+'\n')

class RoutewiseError extends Error {}

async function headers(sessionId) {
  let token
  try {
    token = (useTokenFile ? await readFile(ROUTEWISE_TOKEN_FILE,'utf8') : ROUTEWISE_TOKEN).trim()
    if (!token || /[^\x21-\x7e]/.test(token)) throw Error()
  } catch {
    throw new RoutewiseError(useTokenFile ? 'Cannot read a valid bearer from ROUTEWISE_TOKEN_FILE' : 'Invalid ROUTEWISE_TOKEN')
  }
  return {Authorization:`Bearer ${token}`, 'X-Routewise-Client':'routewise-acp',
    'X-Routewise-Bridge':'acp', ...(sessionId ? {'X-Routewise-Session':sessionId} : {})}
}

async function request(url, options) {
  const response = await fetch(url, {...options, redirect:'error'})
  if (!response.ok) {
    await response.body?.cancel().catch(() => {})
    throw new RoutewiseError(`Routewise HTTP ${response.status}; check access and ACP settings`)
  }
  return response.json()
}

async function discover(auth, signal = AbortSignal.timeout(10000)) {
  const {data} = (await request(modelsEndpoint, {headers:auth, signal})) ?? {}
  if (!Array.isArray(data) || !data.every(row => typeof row?.id === 'string' && row.id.length > 0)) {
    throw new RoutewiseError('Routewise returned an invalid model catalog')
  }
  return [...new Set(data.map(row => row.id))]
}

function normalizeAcpModel(model) {
  if (model === 'fast') return 'auto-fast'
  return model
}

function configOptions(ids, model) {
  return [{id:'model',name:'Model',category:'model',type:'select',currentValue:model,
    options:ids.map(value=>({value,name:value}))}]
}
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
    try {
      const ids = await discover(await headers())
      if (!ids.length) return fail(-32000,'No Routewise models are available to this client')
      const rawModel = ROUTEWISE_MODEL ?? (ids.includes('auto') ? 'auto' : ids[0])
      const model = normalizeAcpModel(rawModel)
      if (!ids.includes(model)) return fail(-32000,'ROUTEWISE_MODEL is not available to this client')
      const key = randomUUID()
      sessions.set(key,{messages:[],model})
      return ok({sessionId:key,configOptions:configOptions(ids,model),
        models:{currentModelId:model,availableModels:ids.map(modelId=>({modelId,name:modelId}))}})
    } catch (error) {
      return fail(-32000,error instanceof RoutewiseError ? error.message : 'Routewise model discovery failed')
    }
  }
  const selection = method === 'session/set_model' || method === 'session/set_config_option'
  if (!selection && method !== 'session/prompt') return fail(-32601,'Method not found')
  if (!session) return fail(-32602,'Unknown session')
  const selectedModel = selection ? (method === 'session/set_model' ? params.modelId : params.value) : session.model
  const model = normalizeAcpModel(selectedModel)
  if (selection && (typeof model !== 'string' || !model || (method === 'session/set_config_option' && params.configId !== 'model'))) {
    return fail(-32602,'Invalid model selection')
  }
  if (!selection && (!Array.isArray(params.prompt) || !params.prompt.length ||
    !params.prompt.every(p=>p?.type==='text' && typeof p.text==='string'))) return fail(-32602,'Expected text blocks')
  if (session.active) return fail(-32000,'Session busy')
  const active = session.active = new AbortController()
  try {
    const auth = await headers(sessionId)
    const ids = await discover(auth, AbortSignal.any([active.signal,AbortSignal.timeout(10000)]))
    if (selection) {
      if (!ids.includes(model)) return fail(-32602,'Model is not available to this client')
      session.model = model
      return ok(method === 'session/set_model' ? {} : {configOptions:configOptions(ids,model)})
    }
    if (!ids.includes(model)) return fail(-32000,'Selected model is no longer available; select another model or start a new session')
    const messages = [...session.messages,{role:'user',content:params.prompt.map(p=>p.text).join('\n')}]
    const response = await request(endpoint,{method:'POST',signal:AbortSignal.any([active.signal,AbortSignal.timeout(240000)]),
      headers:{...auth,'Content-Type':'application/json'},body:JSON.stringify({model,stream:false,messages})})
    const text = response.choices?.[0]?.message?.content
    if (typeof text !== 'string') throw Error()
    session.messages = [...messages,{role:'assistant',content:text}]
    send({method:'session/update',params:{sessionId,update:{sessionUpdate:'agent_message_chunk',content:{type:'text',text}}}})
    ok({stopReason:'end_turn'})
  } catch (error) {
    if (!selection && active.signal.aborted) ok({stopReason:'cancelled'})
    else fail(-32000,error instanceof RoutewiseError ? error.message : 'Routewise request failed')
  } finally {session.active = null}
}
const input = createInterface({input:process.stdin})
input.on('line',handle)
input.on('close',()=>{ for (const session of sessions.values()) session.active?.abort() })
