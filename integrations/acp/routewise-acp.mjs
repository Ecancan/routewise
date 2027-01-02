#!/usr/bin/env node
// ACP v1 stdio agent. stdout is reserved for JSON-RPC.
import { setTimeout as delay } from 'node:timers/promises'
import { createInterface } from 'node:readline'
import { randomUUID, createHash } from 'node:crypto'
import { closeSync, existsSync, openSync } from 'node:fs'
import { mkdir, readFile, readdir, rename, rm, stat, writeFile as writeTextFile } from 'node:fs/promises'
import { spawn, spawnSync } from 'node:child_process'
import { homedir, tmpdir } from 'node:os'
import { basename, dirname, isAbsolute, join, relative, resolve } from 'node:path'
const { ROUTEWISE_URL, ROUTEWISE_TOKEN_FILE, ROUTEWISE_TOKEN, ROUTEWISE_MODEL } = process.env
const useTokenFile = ROUTEWISE_TOKEN_FILE !== undefined
let endpoint, modelsEndpoint, policyEndpoint
try {
  endpoint = new URL('/v1/chat/completions', ROUTEWISE_URL)
  modelsEndpoint = new URL('/v1/models', endpoint)
  policyEndpoint = new URL('/v1/acp/policy', endpoint)
  if ((!useTokenFile && !ROUTEWISE_TOKEN) || endpoint.username || endpoint.password || !(endpoint.protocol === 'https:' ||
    (endpoint.protocol === 'http:' && ['127.0.0.1','[::1]','localhost'].includes(endpoint.hostname)))) throw Error()
} catch { console.error('Set ROUTEWISE_URL (HTTPS or local loopback) and ROUTEWISE_TOKEN_FILE or ROUTEWISE_TOKEN'); process.exit(1) }
const sessions = new Map()
let ready = false
let clientFormElicitation = false
const pendingClientRequests = new Map()
let nextClientRequestId = 0
const send = obj => process.stdout.write(JSON.stringify({jsonrpc:'2.0', ...obj})+'\n')

function clientRequest(method, params, timeoutMs = 120000) {
  return new Promise(resolve => {
    const id = `acp-req-${++nextClientRequestId}`
    const timer = setTimeout(() => { pendingClientRequests.delete(id); resolve({timeout:true}) }, timeoutMs)
    pendingClientRequests.set(id, message => { clearTimeout(timer); resolve(message) })
    send({id, method, params})
  })
}

class RoutewiseError extends Error {
  constructor(message, code = -32603) { super(message); this.code = code }
}

async function headers(sessionId) {
  let token
  try {
    token = (useTokenFile ? await readFile(ROUTEWISE_TOKEN_FILE,'utf8') : ROUTEWISE_TOKEN).trim()
    if (!token || /[^\x21-\x7e]/.test(token)) throw Error()
  } catch {
    throw new RoutewiseError(useTokenFile ? 'Cannot read a valid bearer from ROUTEWISE_TOKEN_FILE' : 'Invalid ROUTEWISE_TOKEN', -32000)
  }
  return {Authorization:`Bearer ${token}`, 'X-Routewise-Client':'routewise-acp',
    'X-Routewise-Bridge':'acp', ...(sessionId ? {'X-Routewise-Session':sessionId} : {})}
}

async function request(url, options) {
  let response
  for (let attempt = 0; ; attempt++) {
    response = await fetch(url, {...options, redirect:'error'})
    if (response.status !== 429 || url !== endpoint) break
    const hint = response.headers.get('retry-after')
    const data = await response.json().catch(() => null)
    // Only the router's explicit pre-dispatch rejection is replayable.
    const denied = data?.error?.message === 'Inference admission denied'
    const wait = hint === null ? 1000 * 2 ** attempt : /^\d+$/.test(hint) ? Number(hint)*1000 : Date.parse(hint)-Date.now()
    if (!denied || attempt >= 6 || !Number.isFinite(wait) || wait > 60000)
      throw new RoutewiseError('Routewise HTTP 429; capacity or quota limit. Resume in this session when capacity returns.')
    if (attempt === 0) {
      // Admission accounts for serialized bytes; waiting cannot fix an oversized transcript.
      const body = JSON.parse(options.body)
      body.messages = wireHistory(body.messages, 18000)
      options = {...options,body:JSON.stringify(body)}
    }
    await delay(Math.max(1000,wait), undefined, {signal:options.signal})
  }
  if (!response.ok) {
    await response.body?.cancel().catch(() => {})
    if (response.status >= 500) throw new RoutewiseError(`Routewise HTTP ${response.status}; server or upstream failure. Check completed actions before resuming; do not repeat them blindly.`)
    throw new RoutewiseError(`Routewise HTTP ${response.status}; check access and ACP settings`, response.status === 401 ? -32000 : -32603)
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

// ---------------------------------------------------------------- ACP tools

// Bound runaway work without confusing a long chain of distinct calls with a loop.
function progressGuard() {
  const started = performance.now()
  const recent = []
  return (calls, messages) => {
    if (performance.now()-started >= 16*3600000 || recent.length >= 4096) return 'safety budget reached'
    const results = []
    for (let i=messages.length-1; i>=0 && messages[i].role==='tool'; i--) results.push(messages[i].content)
    const key = createHash('sha256').update(JSON.stringify([calls.map(c=>c.function),results])).digest('hex')
    recent.push(key)
    for (let width=1; width<=4; width++) {
      if (recent.length>=4*width && recent.slice(-3*width).every((v,i)=>v===recent[recent.length-4*width+i]))
        return 'repeated tool cycle with unchanged results'
    }
    return null
  }
}
const MODEL_WAIT_MS = 30 * 60 * 1000

// Retain full results locally; omit historical bulk from the inference copy only.
function wireHistory(messages, remaining = 48000) {
  // Drop whole older exchanges only, never orphan tool results or remove user instructions.
  let groups = 0, omit = false
  const selected = []
  for (let i=messages.length-1; i>=0; i--) {
    const m = messages[i]
    if (m.role==='tool') {
      if (messages[i+1]?.role!=='tool') omit = ++groups > 64
      if (omit) continue
    } else if (m.tool_calls && omit) {
      omit = false
      continue
    }
    selected.push(m)
  }
  if (groups>64) {
    const i=selected.findLastIndex(m=>m.role==='system')
    if (i>=0) selected[i]={...selected[i],content:selected[i].content+`\n${groups-64} earlier tool exchanges omitted. Inspect current state before editing; do not replay completed work.`}
  }
  return selected.map(m => {
    const keep = text => {
      remaining -= Buffer.byteLength(text)
      return remaining >= 0
    }
    if (m.role === 'tool' && !keep(m.content) && m.content.length > 512)
      return {...m,content:m.content.slice(0,256)+' … [older result abbreviated] … '+m.content.slice(-256)}
    if (!m.tool_calls) return m
    const calls = m.tool_calls.slice().reverse().map(call => {
      const raw = call.function?.arguments
      if (typeof raw !== 'string' || keep(raw) || raw.length <= 512) return call
      let path,part,more
      try { ({path,part,more}=JSON.parse(raw)) } catch {}
      const args = JSON.stringify({path:typeof path==='string'?path.slice(0,512):undefined,
        part:Number.isInteger(part)?part:undefined,more:typeof more==='boolean'?more:undefined,
        _history:'Earlier arguments omitted; inspect local state before further edits. Do not replay.'})
      return {...call,function:{...call.function,arguments:args}}
    }).reverse()
    return {...m,tool_calls:calls}
  }).reverse()
}
const MAX_TOOL_RESULT = 60000
const MAX_UI_RESULT = 6000

const str = v => typeof v === 'string' ? v : ''
const ok = (output, extra = {}) => ({output, error:false, ...extra})
const err = output => ({output, error:true})
const clampInt = (v, fallback, min, max) => {
  const n = typeof v === 'number' && Number.isFinite(v) ? Math.floor(v) : fallback
  return Math.min(max, Math.max(min, n))
}
const truncate = (text, limit) => text.length <= limit ? text : `${text.slice(0, limit - 60)}\n...[${text.length} chars total, truncated]`

function expandHome(p) {
  return p === '~' ? homedir() : p.startsWith('~/') ? join(homedir(), p.slice(1)) : p
}
function resolvePath(p, cwd) {
  const expanded = expandHome(p)
  return isAbsolute(expanded) ? resolve(expanded) : resolve(cwd, expanded)
}
function displayPath(abs, cwd) {
  const rel = relative(cwd, abs)
  return rel && !rel.startsWith('..') ? rel : abs
}
function readSignature(st) {
  return `${st.mtimeMs}:${st.size}`
}
async function unreadGuard(session, abs) {
  let st
  try { st = await stat(abs) } catch (e) {
    if (e.code === 'ENOENT') return null
    throw e
  }
  if (!st.isFile()) return `${displayPath(abs, session.cwd)} is not a regular file`
  if (session.readFiles.get(abs) !== readSignature(st)) {
    return `Refusing to change ${displayPath(abs, session.cwd)} before reading it. Call read_file first, then retry.`
  }
  return null
}

async function toolReadFile(session, a) {
  if (typeof a.path !== 'string' || !a.path) return err('read_file: missing required field \'path\'')
  const abs = resolvePath(a.path, session.cwd)
  let content
  try { content = await readFile(abs, 'utf8') } catch (e) {
    return err(`read_file: cannot read ${displayPath(abs, session.cwd)}: ${e.code === 'ENOENT' ? 'file not found' : e.message}`)
  }
  if (content.slice(0, 8192).includes('\0')) return err(`read_file: ${displayPath(abs, session.cwd)} is a binary file; only text files can be read`)
  const st = await stat(abs).catch(() => null)
  if (st) session.readFiles.set(abs, readSignature(st))
  const lines = content.split('\n')
  if (lines.length > 1 && lines[lines.length - 1] === '') lines.pop()
  const total = lines.length
  const offset = clampInt(a.offset, 1, 1, total + 1)
  const limit = clampInt(a.limit, 2000, 1, 2000)
  const out = []
  let chars = 0
  let last = offset - 1
  for (let i = offset - 1; i < lines.length && i < offset - 1 + limit; i++) {
    const line = `${i + 1}|${lines[i]}`
    if (chars + line.length + 1 > 100000) break
    out.push(line)
    chars += line.length + 1
    last = i + 1
  }
  const next = last < total ? last + 1 : null
  const footer = `[${displayPath(abs, session.cwd)}: lines ${offset}-${last} of ${total}${next ? `; next_offset ${next}` : ''}]`
  return ok(`${out.join('\n')}${out.length ? '\n' : ''}${footer}`)
}

async function listEntries(session, dirPath) {
  const abs = resolvePath(dirPath || '.', session.cwd)
  let entries
  try { entries = await readdir(abs, {withFileTypes:true}) } catch (e) {
    return {error:e.code === 'ENOENT' ? `Directory not found: ${displayPath(abs, session.cwd)}` : e.message}
  }
  entries.sort((a, b) => a.name.localeCompare(b.name))
  return {abs, entries}
}

async function toolRead(session, a) {
  if (typeof a.path !== 'string' || !a.path) return err('read: missing required field \'path\'')
  const abs = resolvePath(a.path, session.cwd)
  let st
  try { st = await stat(abs) } catch (e) {
    return err(`read: cannot read ${displayPath(abs, session.cwd)}: ${e.code === 'ENOENT' ? 'file not found' : e.message}`)
  }
  if (st.isDirectory()) {
    const listing = await listEntries(session, a.path)
    if (listing.error) return err(`read: ${listing.error}`)
    const lines = listing.entries.map(e => e.isDirectory() ? `${e.name}/` : e.name)
    return ok(JSON.stringify({path:displayPath(listing.abs, session.cwd), entries:lines, total:lines.length}))
  }
  return await toolReadFile(session, a)
}

async function toolList(session, a) {
  const listing = await listEntries(session, typeof a.path === 'string' ? a.path : '.')
  if (listing.error) return err(`list: ${listing.error}`)
  const lines = listing.entries.map(e => e.isDirectory() ? `${e.name}/` : e.name)
  return ok(JSON.stringify({path:displayPath(listing.abs, session.cwd), entries:lines, total:lines.length}))
}

async function toolWriteFile(session, a) {
  if (typeof a.path !== 'string' || !a.path) return err('write_file: missing required field \'path\'')
  if (typeof a.content !== 'string') return err('write_file: missing required field \'content\'')
  const abs = resolvePath(a.path, session.cwd)
  const guard = await unreadGuard(session, abs)
  if (guard) return err(`write_file: ${guard}`)
  await mkdir(dirname(abs), {recursive:true})
  const drafts = session.drafts ??= new Map()
  const draft = drafts.get(abs)
  let content = a.content
  if (draft || a.part !== undefined || a.more !== undefined) {
    const next = draft?.parts.length ?? 0
    if (a.part !== next || typeof a.more !== 'boolean')
      return err(`write_file: expected part ${next} and boolean more; nothing written`)
    const signature = await stat(abs).then(readSignature, e=>{if(e.code!=='ENOENT') throw e; return null})
    if (draft && draft.signature !== signature) return err('write_file: target changed during multipart write; stopped')
    const bytes = Buffer.byteLength(content)
    if (bytes + [...drafts.values()].reduce((n,d)=>n+d.bytes,0) > 32*1024*1024)
      return err('write_file: session draft limit 32 MiB exceeded')
    if (a.more) {
      const record = draft ?? {parts:[],bytes:0,signature}
      record.parts.push(content)
      record.bytes += bytes
      drafts.set(abs,record)
      return ok(`Staged ${record.bytes} bytes for ${displayPath(abs,session.cwd)}; next part ${next+1}. Not committed yet.`)
    }
    content = [...(draft?.parts ?? []),content].join('')
  }
  await writeTextFile(abs, content)
  drafts.delete(abs)
  const st = await stat(abs)
  session.readFiles.set(abs, readSignature(st))
  return ok(`Wrote ${content.length} characters to ${displayPath(abs, session.cwd)}`)
}

function parseV4APatch(text) {
  const lines = text.replace(/\r\n/g, '\n').split('\n')
  if (!/^\*\*\* Begin Patch\s*$/.test(lines[0]?.trim() ?? '')) throw Error("patch must start with '*** Begin Patch'")
  const ops = []
  let current = null
  const finish = () => { if (current) { ops.push(current); current = null } }
  for (let i = 1; i < lines.length; i++) {
    const line = lines[i]
    if (line.trim() === '*** End Patch') { finish(); break }
    const add = /^\*\*\* Add File:\s*(.+)$/.exec(line)
    const upd = /^\*\*\* Update File:\s*(.+)$/.exec(line)
    const del = /^\*\*\* Delete File:\s*(.+)$/.exec(line)
    const mov = /^\*\*\* Move to:\s*(.+)$/.exec(line)
    if (add) { finish(); current = {type:'add', path:add[1].trim(), lines:[]}; continue }
    if (upd) { finish(); current = {type:'update', path:upd[1].trim(), hunks:[]}; continue }
    if (del) { finish(); current = {type:'delete', path:del[1].trim()}; continue }
    if (mov) {
      if (!current || current.type !== 'update') throw Error('Move to without Update File')
      current.moveTo = mov[1].trim()
      continue
    }
    if (!current) { if (!line.trim()) continue; throw Error(`unexpected line in patch: ${line.slice(0, 80)}`) }
    if (current.type === 'add') {
      if (line.startsWith('+')) current.lines.push(line.slice(1))
      else if (!line) current.lines.push('')
      else throw Error(`Add File lines must start with '+': ${line.slice(0, 80)}`)
    } else if (current.type === 'update') {
      if (line.startsWith('@@')) { current.hunks.push([]); continue }
      if (!current.hunks.length) current.hunks.push([])
      current.hunks[current.hunks.length - 1].push(line)
    } else if (line.trim()) {
      throw Error('Delete File has no body')
    }
  }
  finish()
  if (!ops.length) throw Error('patch has no file operations')
  return ops
}

function applyHunks(text, hunks) {
  const fileLines = text.split('\n')
  for (const hunk of hunks) {
    const oldLines = []
    const newLines = []
    for (const raw of hunk) {
      const prefix = raw[0]
      if (prefix === '+') newLines.push(raw.slice(1))
      else if (prefix === '-') oldLines.push(raw.slice(1))
      else if (prefix === ' ') { oldLines.push(raw.slice(1)); newLines.push(raw.slice(1)) }
      else if (!raw) continue
      else throw Error(`invalid hunk line: ${raw.slice(0, 80)}`)
    }
    if (!oldLines.length && !newLines.length) continue
    if (!oldLines.length) throw Error('hunk needs context or removed lines')
    const matches = []
    for (let start = 0; start + oldLines.length <= fileLines.length; start++) {
      let equal = true
      for (let k = 0; k < oldLines.length; k++) if (fileLines[start + k] !== oldLines[k]) { equal = false; break }
      if (equal) matches.push(start)
    }
    if (!matches.length) throw Error('hunk context does not match the file')
    if (matches.length > 1) throw Error('hunk context matches multiple places; add surrounding context lines')
    fileLines.splice(matches[0], oldLines.length, ...newLines)
  }
  return fileLines.join('\n')
}

async function applyV4APatch(session, text) {
  let ops
  try { ops = parseV4APatch(text) } catch (e) { return err(`patch: ${e.message}`) }
  if (ops.length > 50) return err('patch: too many file operations (max 50)')
  const changed = []
  for (const op of ops) {
    const abs = resolvePath(op.path, session.cwd)
    const shown = displayPath(abs, session.cwd)
    if (op.type === 'add') {
      if (existsSync(abs)) return err(`patch: Add File target already exists: ${shown}`)
      await mkdir(dirname(abs), {recursive:true})
      await writeTextFile(abs, op.lines.join('\n') + (op.lines.length ? '\n' : ''))
      session.readFiles.set(abs, readSignature(await stat(abs)))
      changed.push(`added ${shown}`)
    } else if (op.type === 'delete') {
      const guard = await unreadGuard(session, abs)
      if (guard) return err(`patch: ${guard}`)
      try { await stat(abs) } catch { return err(`patch: Delete File target missing: ${shown}`) }
      await rm(abs, {force:true})
      session.readFiles.delete(abs)
      changed.push(`deleted ${shown}`)
    } else if (op.type === 'update') {
      const guard = await unreadGuard(session, abs)
      if (guard) return err(`patch: ${guard}`)
      let original
      try { original = await readFile(abs, 'utf8') } catch (e) {
        return err(`patch: cannot read ${shown}: ${e.code === 'ENOENT' ? 'file not found' : e.message}`)
      }
      let updated
      try { updated = applyHunks(original, op.hunks) } catch (e) { return err(`patch: ${shown}: ${e.message}`) }
      await writeTextFile(abs, updated)
      session.readFiles.set(abs, readSignature(await stat(abs)))
      changed.push(`updated ${shown}`)
      if (op.moveTo) {
        const dest = resolvePath(op.moveTo, session.cwd)
        await mkdir(dirname(dest), {recursive:true})
        await rename(abs, dest)
        session.readFiles.delete(abs)
        session.readFiles.set(dest, readSignature(await stat(dest)))
        changed.push(`moved to ${displayPath(dest, session.cwd)}`)
      }
    }
  }
  return ok(`Applied patch: ${changed.join('; ')}`)
}

async function toolPatch(session, a) {
  if (a.mode === 'patch' || typeof a.patch === 'string' || typeof a.patchText === 'string') {
    const text = typeof a.patch === 'string' ? a.patch : a.patchText
    if (typeof text !== 'string' || !text.trim()) return err('patch: patch content is required')
    return await applyV4APatch(session, text)
  }
  const oldString = typeof a.old_string === 'string' ? a.old_string : typeof a.oldString === 'string' ? a.oldString : null
  const newString = typeof a.new_string === 'string' ? a.new_string : typeof a.newString === 'string' ? a.newString : null
  const replaceAll = a.replace_all === true || a.replaceAll === true
  if (typeof a.path !== 'string' || !a.path) return err('patch: missing required field \'path\'')
  if (oldString === null || newString === null) return err('patch: old_string and new_string are required')
  if (!oldString) return err('patch: old_string must not be empty')
  if (oldString === newString) return err('patch: old_string and new_string must differ')
  const abs = resolvePath(a.path, session.cwd)
  const guard = await unreadGuard(session, abs)
  if (guard) return err(`patch: ${guard}`)
  let text
  try { text = await readFile(abs, 'utf8') } catch (e) {
    return err(`patch: cannot read ${displayPath(abs, session.cwd)}: ${e.code === 'ENOENT' ? 'file not found' : e.message}`)
  }
  const count = text.split(oldString).length - 1
  if (!count) return err(`patch: old_string was not found in ${displayPath(abs, session.cwd)}; read the file and copy the exact text`)
  if (count > 1 && !replaceAll) return err(`patch: old_string appears ${count} times in ${displayPath(abs, session.cwd)}; add surrounding context or set replace_all=true`)
  const updated = replaceAll ? text.split(oldString).join(newString) : text.replace(oldString, () => newString)
  await writeTextFile(abs, updated)
  const st = await stat(abs)
  session.readFiles.set(abs, readSignature(st))
  return ok(`Patched ${displayPath(abs, session.cwd)}: replaced ${replaceAll ? count : 1} occurrence(s)`)
}

function globToRegExp(glob) {
  let src = glob
  let prefix = ''
  if (src.startsWith('**/')) { prefix = '(?:.*/)?'; src = src.slice(3) }
  src = src.replace(/[.+^${}()|[\]\\]/g, '\\$&')
  src = src.replace(/\*\*/g, '.*').replace(/\*/g, '[^/]*').replace(/\?/g, '[^/]')
  return new RegExp(`^${prefix}${src}$`)
}
function runCapture(cmd, args, {cwd, signal, maxBytes = 4 * 1024 * 1024}) {
  return new Promise(done => {
    let child
    try {
      child = spawn(cmd, args, {cwd, stdio:['ignore','pipe','pipe'], env:{...process.env, PAGER:'cat', GIT_PAGER:'cat'}})
    } catch (e) { return done({stdout:'', stderr:e.message, code:null}) }
    const chunks = []
    let size = 0
    const add = chunk => {
      if (size >= maxBytes) return
      const room = maxBytes - size
      const buf = chunk.length > room ? chunk.subarray(0, room) : chunk
      chunks.push(buf)
      size += buf.length
    }
    child.stdout.on('data', add)
    child.stderr.on('data', add)
    const onAbort = () => { try { child.kill('SIGKILL') } catch {} }
    signal?.addEventListener('abort', onAbort, {once:true})
    child.on('error', e => { signal?.removeEventListener('abort', onAbort); done({stdout:'', stderr:e.message, code:null}) })
    child.on('close', code => {
      signal?.removeEventListener('abort', onAbort)
      done({stdout:Buffer.concat(chunks).toString('utf8'), stderr:'', code})
    })
  })
}

let rgAvailable
function hasRg() {
  if (rgAvailable === undefined) {
    try { rgAvailable = spawnSync('rg', ['--version'], {stdio:'ignore'}).status === 0 } catch { rgAvailable = false }
  }
  return rgAvailable
}

async function walkFiles(root, limit = 20000) {
  const out = []
  const skip = new Set(['.git', 'node_modules', '.hg', '.svn', '__pycache__', 'dist', 'build', 'target', '.venv', 'venv'])
  const pending = [root]
  while (pending.length && out.length < limit) {
    const dir = pending.pop()
    let entries
    try { entries = await readdir(dir, {withFileTypes:true}) } catch { continue }
    for (const entry of entries) {
      if (out.length >= limit) break
      if (entry.name.startsWith('.') && skip.has(entry.name)) continue
      const path = join(dir, entry.name)
      if (entry.isDirectory()) { if (!skip.has(entry.name)) pending.push(path) }
      else if (entry.isFile()) out.push(path)
    }
  }
  return out
}

function rgContentMatches(stdout) {
  const matches = []
  for (const line of stdout.split('\n')) {
    if (!line.trim()) continue
    let row
    try { row = JSON.parse(line) } catch { continue }
    if (row.type !== 'match' && row.type !== 'context') continue
    const data = row.data ?? {}
    const path = data.path?.text
    const lineNumber = data.line_number
    const text = (data.lines?.text ?? '').replace(/\r?\n$/, '')
    if (typeof path !== 'string' || typeof lineNumber !== 'number') continue
    matches.push({path, line:lineNumber, content:text, context:row.type === 'context'})
  }
  return matches
}

async function toolSearchFiles(session, a) {
  if (typeof a.pattern !== 'string' || !a.pattern) return err('search_files: missing required field \'pattern\'')
  const target = a.target === 'files' ? 'files' : 'content'
  const root = resolvePath(typeof a.path === 'string' && a.path ? a.path : '.', session.cwd)
  const limit = clampInt(a.limit, 50, 1, 500)
  const offset = clampInt(a.offset, 0, 0, 1000000)
  const outputMode = ['content','files_only','count'].includes(a.output_mode) ? a.output_mode : 'content'
  const context = clampInt(a.context, 0, 0, 10)
  const rel = p => displayPath(p, session.cwd)
  if (target === 'files') {
    const glob = typeof a.file_glob === 'string' && a.file_glob ? a.file_glob : a.pattern
    const matcher = /[*?]/.test(glob) ? globToRegExp(glob) : null
    const matchesGlob = p => matcher
      ? matcher.test(relative(root, p)) || matcher.test(basename(p)) || matcher.test(relative(session.cwd, p))
      : relative(root, p) === glob || basename(p) === glob
    let files = []
    if (hasRg()) {
      const args = ['--files', '--color', 'never']
      if (a.hidden) args.push('--hidden', '--glob', '!.git')
      if (/[*?]/.test(glob)) args.push('--glob', glob)
      args.push('--', root)
      const {stdout} = await runCapture('rg', args, {cwd:session.cwd, signal:session.signal})
      const found = stdout.split('\n').filter(Boolean).map(p => resolve(session.cwd, p))
      files = matcher ? found : found.filter(matchesGlob)
    } else {
      files = (await walkFiles(root)).filter(matchesGlob)
    }
    files = files.map(rel).sort()
    const page = files.slice(offset, offset + limit)
    return ok(JSON.stringify({files:page, total_count:files.length, truncated:offset + limit < files.length}))
  }
  const glob = typeof a.file_glob === 'string' && a.file_glob ? a.file_glob : null
  if (hasRg()) {
    const base = ['--color', 'never', '--max-filesize', '2M']
    if (glob) base.push('--glob', glob)
    if (outputMode === 'files_only') {
      const {stdout, stderr, code} = await runCapture('rg', ['--files-with-matches', ...base, '-e', a.pattern, '--', root], {cwd:session.cwd, signal:session.signal})
      if (code === 2 && !stdout) return err(`search_files: ${stderr.trim() || 'invalid search pattern'}`)
      const files = [...new Set(stdout.split('\n').filter(Boolean).map(p => rel(resolve(session.cwd, p))))]
      const page = files.slice(offset, offset + limit)
      return ok(JSON.stringify({files:page, total_count:files.length, truncated:offset + limit < files.length}))
    }
    if (outputMode === 'count') {
      const {stdout, stderr, code} = await runCapture('rg', ['--count', ...base, '-e', a.pattern, '--', root], {cwd:session.cwd, signal:session.signal})
      if (code === 2 && !stdout) return err(`search_files: ${stderr.trim() || 'invalid search pattern'}`)
      const counts = stdout.split('\n').filter(Boolean).map(line => {
        const i = line.lastIndexOf(':')
        return i > 0 ? {path:rel(resolve(session.cwd, line.slice(0, i))), count:Number(line.slice(i + 1))} : null
      }).filter(Boolean)
      const page = counts.slice(offset, offset + limit)
      return ok(JSON.stringify({counts:page, total_count:counts.length, truncated:offset + limit < counts.length}))
    }
    const args = ['--json', ...base]
    if (context) args.push('--context', String(context))
    args.push('-e', a.pattern, '--', root)
    const {stdout, stderr, code} = await runCapture('rg', args, {cwd:session.cwd, signal:session.signal})
    if (code === 2 && !stdout) return err(`search_files: ${stderr.trim() || 'invalid search pattern'}`)
    const raw = rgContentMatches(stdout)
    const matches = raw.slice(offset, offset + limit).map(m => ({path:rel(resolve(session.cwd, m.path)), line:m.line, content:m.content.slice(0, 500)}))
    return ok(JSON.stringify({matches, total_count:raw.length, truncated:offset + limit < raw.length}))
  }
  // No ripgrep: plain Node fallback for content search.
  let re
  let reSource = a.pattern
  let reFlags = ''
  if (reSource.startsWith('(?i)')) { reFlags = 'i'; reSource = reSource.slice(4) }
  try { re = new RegExp(reSource, reFlags) } catch (e) { return err(`search_files: invalid regex: ${e.message}`) }
  const all = await walkFiles(root)
  const globTest = glob ? globToRegExp(glob) : null
  const matches = []
  for (const file of all) {
    if (globTest && !globTest.test(relative(root, file))) continue
    let text
    try {
      const st = await stat(file)
      if (st.size > 2 * 1024 * 1024) continue
      text = await readFile(file, 'utf8')
    } catch { continue }
    if (text.slice(0, 4096).includes('\0')) continue
    const lines = text.split('\n')
    for (let i = 0; i < lines.length; i++) {
      if (re.test(lines[i])) {
        matches.push({path:rel(file), line:i + 1, content:lines[i].slice(0, 500)})
        if (matches.length >= offset + limit + 1) break
      }
    }
    if (matches.length >= offset + limit + 1) break
  }
  if (outputMode === 'files_only') {
    const files = [...new Set(matches.map(m => m.path))]
    return ok(JSON.stringify({files:files.slice(offset, offset + limit), total_count:files.length, truncated:files.length > offset + limit}))
  }
  const page = matches.slice(offset, offset + limit)
  return ok(JSON.stringify({matches:page, total_count:matches.length + (matches.length > offset + limit ? 1 : 0), truncated:matches.length > offset + limit}))
}

async function toolGrep(session, a) {
  if (typeof a.pattern !== 'string' || !a.pattern) return err('grep: missing required field \'pattern\'')
  let pattern = a.pattern
  if (a.literal) pattern = pattern.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  if (a.caseSensitive === false) pattern = `(?i)${pattern}`
  return await toolSearchFiles(session, {pattern, path:a.path, file_glob:a.include, limit:a.limit, output_mode:'content', target:'content'})
}

async function toolGlob(session, a) {
  if (typeof a.pattern !== 'string' || !a.pattern) return err('glob: missing required field \'pattern\'')
  return await toolSearchFiles(session, {pattern:a.pattern, target:'files', path:a.path, limit:a.limit, hidden:a.hidden})
}

async function workingDirectoryError(path) {
  try {
    if (!(await stat(path)).isDirectory()) return `Working directory is not a directory: ${path}`
    return null
  } catch (error) {
    return error.code === 'ENOENT' || error.code === 'ENOTDIR'
      ? `Working directory does not exist: ${path}`
      : `Working directory is not accessible (${error.code ?? 'unknown'}): ${path}`
  }
}

async function toolTerminal(session, a, signal) {
  const command = str(a.command)
  if (!command.trim()) return err('terminal: missing required field \'command\'')
  const timeout = clampInt(a.timeout, 180, 1, 600)
  const workdir = a.workdir ? resolvePath(str(a.workdir), session.cwd) : session.cwd
  const cwdError = await workingDirectoryError(workdir)
  if (cwdError) return err(`terminal: ${cwdError}. Session project: ${session.cwd}`)
  return await new Promise(done => {
    const shell = existsSync('/bin/bash') ? '/bin/bash' : '/bin/sh'
    let child
    try {
      child = spawn(shell, ['-c', command], {cwd:workdir, env:{...process.env, PAGER:'cat', GIT_PAGER:'cat', TERM:'dumb'},
        detached:process.platform !== 'win32', stdio:['ignore','pipe','pipe']})
    } catch (e) { return done(err(`terminal: failed to start: ${e.message}`)) }
    const cap = 200000
    let output = ''
    let truncated = false
    let timedOut = false
    let finished = false
    const append = chunk => {
      if (output.length >= cap) { truncated = true; return }
      output += chunk.toString('utf8')
      if (output.length > cap) { output = output.slice(0, cap); truncated = true }
    }
    child.stdout.on('data', append)
    child.stderr.on('data', append)
    const kill = () => {
      try { if (process.platform !== 'win32') process.kill(-child.pid, 'SIGKILL') } catch {}
      try { child.kill('SIGKILL') } catch {}
    }
    const timer = setTimeout(() => { timedOut = true; kill() }, timeout * 1000)
    const onAbort = () => { kill() }
    signal?.addEventListener('abort', onAbort, {once:true})
    const finish = (code, sig, failure) => {
      if (finished) return
      finished = true
      clearTimeout(timer)
      signal?.removeEventListener('abort', onAbort)
      if (failure) return done(err(`terminal: ${failure}`))
      const header = timedOut ? `Timed out after ${timeout}s` : `Exit code: ${code ?? sig ?? 'unknown'}`
      const body = `${header}\n${output}${truncated ? '\n[output truncated]' : ''}`.trimEnd()
      done({output:body, error:timedOut || code !== 0})
    }
    child.on('error', e => finish(null, null, `failed to start: ${e.message}`))
    child.on('close', (code, sig) => finish(code, sig))
  })
}

async function startBackground(session, command, workdirArg, signal) {
  const workdir = workdirArg ? resolvePath(str(workdirArg), session.cwd) : session.cwd
  const cwdError = await workingDirectoryError(workdir)
  if (cwdError) return err(`shell: ${cwdError}. Session project: ${session.cwd}`)
  const logPath = join(tmpdir(), `routewise-acp-bg-${randomUUID()}.log`)
  const fd = openSync(logPath, 'a')
  const shell = existsSync('/bin/bash') ? '/bin/bash' : '/bin/sh'
  let child
  try {
    child = spawn(shell, ['-c', command], {cwd:workdir, env:{...process.env, PAGER:'cat', GIT_PAGER:'cat', TERM:'dumb'},
      detached:process.platform !== 'win32', stdio:['ignore', fd, fd]})
  } catch (e) {
    closeSync(fd)
    return err(`shell: failed to start: ${e.message}`)
  }
  closeSync(fd)
  if (process.platform !== 'win32') child.unref()
  const onAbort = () => { try { process.kill(-child.pid, 'SIGKILL') } catch {} }
  signal?.addEventListener('abort', onAbort, {once:true})
  child.on('error', () => {})
  return ok(JSON.stringify({background:true, pid:child.pid, log:logPath, note:'Output is appended to the log file; read it with read_file or terminal.'}))
}

async function toolShell(session, a, signal) {
  const command = str(a.command ?? a.cmd)
  if (!command.trim()) return err('shell: missing required field \'command\'')
  if (a.background === true) return startBackground(session, command, a.workdir, signal)
  const timeoutMs = typeof a.timeout === 'number' && Number.isFinite(a.timeout) ? a.timeout : 120000
  const seconds = clampInt(Math.ceil(timeoutMs / 1000), 120, 1, 600)
  return await toolTerminal(session, {command, workdir:a.workdir, timeout:seconds}, signal)
}

async function toolExecuteCode(session, a, signal) {
  const code = str(a.code)
  if (!code.trim()) return err('execute_code: missing required field \'code\'')
  const language = a.language === 'node' || a.language === 'javascript' ? 'node' : 'python'
  const file = join(tmpdir(), `routewise-acp-${randomUUID()}.${language === 'node' ? 'mjs' : 'py'}`)
  await writeTextFile(file, code, {mode:0o600})
  try {
    const bin = language === 'node' ? process.execPath : (existsSync('/usr/bin/python3') ? '/usr/bin/python3' : 'python3')
    const timeout = clampInt(a.timeout, 60, 1, 600)
    const result = await new Promise(done => {
      let child
      try { child = spawn(bin, [file], {cwd:session.cwd, stdio:['ignore','pipe','pipe']}) } catch (e) { return done({output:e.message, code:null}) }
      let output = ''
      const append = chunk => { if (output.length < 200000) output += chunk.toString('utf8') }
      child.stdout.on('data', append)
      child.stderr.on('data', append)
      const timer = setTimeout(() => { try { child.kill('SIGKILL') } catch {} }, timeout * 1000)
      const onAbort = () => { try { child.kill('SIGKILL') } catch {} }
      signal?.addEventListener('abort', onAbort, {once:true})
      child.on('error', e => { clearTimeout(timer); signal?.removeEventListener('abort', onAbort); done({output:e.message, code:null}) })
      child.on('close', code => { clearTimeout(timer); signal?.removeEventListener('abort', onAbort); done({output:output.slice(0, 200000), code}) })
    })
    const body = `Exit code: ${result.code ?? 'unknown'}\n${result.output}`.trimEnd()
    return {output:body, error:result.code !== 0}
  } finally {
    await rm(file, {force:true}).catch(() => {})
  }
}

function decodeEntities(text) {
  return text
    .replace(/&#x([0-9a-f]+);/gi, (_, hex) => String.fromCodePoint(parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (_, num) => String.fromCodePoint(Number(num)))
    .replace(/&nbsp;/g, ' ').replace(/&amp;/g, '&').replace(/&lt;/g, '<').replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"').replace(/&#39;|&apos;/g, "'")
}
function htmlToText(html) {
  const text = html
    .replace(/<(script|style|noscript|svg|template)\b[\s\S]*?<\/\1>/gi, ' ')
    .replace(/<!--[\s\S]*?-->/g, ' ')
    .replace(/<\s*br\s*\/?>/gi, '\n')
    .replace(/<\/(p|div|section|article|header|footer|li|ul|ol|tr|table|h[1-6]|pre|blockquote)>/gi, '\n')
    .replace(/<[^>]+>/g, ' ')
  return decodeEntities(text).split('\n').map(line => line.replace(/[ \t]+/g, ' ').trim()).filter(Boolean).join('\n')
}

async function toolWebSearch(session, a) {
  const query = str(a.query).trim()
  if (!query) return err('web_search: missing required field \'query\'')
  const limit = clampInt(a.limit, 5, 1, 20)
  try {
    const response = await fetch(`https://html.duckduckgo.com/html/?q=${encodeURIComponent(query)}`, {
      headers:{'User-Agent':'Mozilla/5.0 (compatible; RoutewiseACP/1.0)', 'Accept':'text/html'}, redirect:'follow',
      signal:AbortSignal.timeout(15000)})
    if (!response.ok) return err(`web_search: search backend returned HTTP ${response.status}`)
    const html = await response.text()
    const titles = [...html.matchAll(/<a[^>]*class="[^"]*result__a[^"]*"[^>]*href="([^"]+)"[^>]*>([\s\S]*?)<\/a>/gi)]
    const snippets = [...html.matchAll(/<a[^>]*class="[^"]*result__snippet[^"]*"[^>]*>([\s\S]*?)<\/a>/gi)].map(m => htmlToText(m[1]))
    const results = []
    for (let i = 0; i < titles.length && results.length < limit; i++) {
      let url = decodeEntities(titles[i][1])
      const redirect = url.match(/[?&]uddg=([^&]+)/)
      if (redirect) { try { url = decodeURIComponent(redirect[1]) } catch {} }
      const title = htmlToText(titles[i][2])
      if (!title || !/^https?:\/\//.test(url)) continue
      results.push({title, url, snippet:snippets[i] ?? ''})
    }
    return ok(JSON.stringify({results}))
  } catch (e) {
    return err(`web_search: ${e.name === 'TimeoutError' ? 'search timed out' : e.message}`)
  }
}

async function toolWebExtract(session, a) {
  const urls = Array.isArray(a.urls) ? a.urls.filter(u => typeof u === 'string').slice(0, 5) : []
  if (!urls.length) return err('web_extract: missing required field \'urls\'')
  const limit = clampInt(a.char_limit, 15000, 2000, 100000)
  const sections = []
  for (const raw of urls) {
    let url
    try { url = new URL(raw) } catch { sections.push(`[${raw}]\nError: invalid URL`); continue }
    if (!['http:','https:'].includes(url.protocol)) { sections.push(`[${raw}]\nError: only http and https URLs are supported`); continue }
    try {
      const response = await fetch(url, {headers:{'User-Agent':'Mozilla/5.0 (compatible; RoutewiseACP/1.0)'}, redirect:'follow',
        signal:AbortSignal.timeout(15000)})
      if (!response.ok) { await response.body?.cancel().catch(() => {}); sections.push(`[${raw}]\nError: HTTP ${response.status}`); continue }
      const type = response.headers.get('content-type') ?? ''
      const body = await response.text()
      let text = type.includes('html') ? htmlToText(body) : body.trim()
      if (text.length > limit) text = `${text.slice(0, Math.floor(limit * 0.7))}\n...[${text.length} chars total, truncated]\n${text.slice(-Math.floor(limit * 0.25))}`
      sections.push(`[${raw}]\n${text}`)
    } catch (e) {
      sections.push(`[${raw}]\nError: ${e.name === 'TimeoutError' ? 'request timed out' : e.message}`)
    }
  }
  return ok(sections.join('\n\n---\n\n'))
}

function todoSummary(todos) {
  const count = status => todos.filter(t => t.status === status).length
  return {total:todos.length, pending:count('pending'), in_progress:count('in_progress'), completed:count('completed'), cancelled:count('cancelled')}
}
function toolTodoList(session, a) {
  if (Array.isArray(a.todos)) {
    const allowed = new Set(['pending','in_progress','completed','cancelled'])
    session.todos = a.todos
      .filter(t => t && typeof t === 'object' && typeof t.id === 'string' && t.id)
      .map(t => ({id:t.id, content:str(t.content), status:allowed.has(t.status) ? t.status : 'pending',
        ...(typeof t.parent === 'string' && t.parent ? {parent:t.parent} : {})}))
  }
  return ok(JSON.stringify({todos:session.todos, summary:todoSummary(session.todos)}, null, 2))
}

function toolTodoWrite(session, a) {
  const raw = Array.isArray(a.todos) ? a.todos : Array.isArray(a.items) ? a.items : null
  if (!raw) return toolTodoList(session, {})
  const normalized = raw
    .filter(t => t && typeof t === 'object')
    .map((t, index) => ({id:typeof t.id === 'string' && t.id ? t.id : `t${index + 1}`,
      content:str(t.content ?? t.title ?? t.task),
      status:['pending','in_progress','completed','cancelled'].includes(t.status) ? t.status : 'pending',
      ...(typeof t.priority === 'string' ? {priority:t.priority} : {}),
      ...(typeof t.parent === 'string' && t.parent ? {parent:t.parent} : {})}))
  return toolTodoList(session, {todos:normalized})
}

async function toolQuestion(session, a, signal) {
  const questions = Array.isArray(a.questions) ? a.questions : []
  const first = questions[0] && typeof questions[0] === 'object' ? questions[0] : null
  const question = str(a.question ?? a.prompt ?? first?.question ?? a.message)
  if (!question.trim()) return err('question: missing required field \'question\'')
  const choices = []
  const collect = list => {
    if (!Array.isArray(list)) return
    for (const item of list) {
      const label = typeof item === 'string' ? item : str(item?.label ?? item?.description ?? item?.value ?? item?.text)
      if (label) choices.push(label)
    }
  }
  collect(a.choices)
  collect(a.options)
  collect(first?.options)
  const schemaFor = () => choices.length ? {type:'string', enum:choices} : {type:'string'}
  if (clientFormElicitation) {
    const response = await clientRequest('elicitation/create', {sessionId:session.id, mode:'form', message:question,
      requestedSchema:{type:'object', properties:{answer:schemaFor()}, required:['answer']}})
    if (signal?.aborted) return err('question: cancelled')
    if (response.timeout) return err('question: the editor did not answer in time')
    if (response.error) return err(`question: ${response.error.message ?? 'editor refused the question'}`)
    const result = response.result
    if (result?.action === 'accept') {
      const answer = result.content?.answer
      return ok(Array.isArray(answer) ? answer.join(', ') : String(answer ?? ''))
    }
    return ok('User skipped the question.')
  }
  const options = choices.map((name, index) => ({optionId:`choice-${index}`, kind:'allow_once', name}))
  options.push({optionId:'skip', kind:'reject_once', name:'Skip'})
  const toolCallId = `question-${randomUUID().slice(0, 8)}`
  const toolCall = {toolCallId, title:question, kind:'other', status:'pending',
    content:[{type:'content', content:{type:'text', text:question}}], rawInput:{question, choices}}
  const response = await clientRequest('session/request_permission', {sessionId:session.id, toolCall, options})
  if (signal?.aborted) return err('question: cancelled')
  if (response.timeout) return err('question: the editor did not answer in time')
  if (response.error) return err(`question: ${response.error.message ?? 'editor refused the question'}`)
  const outcome = response.result?.outcome
  const selected = outcome?.outcome === 'selected' ? outcome.optionId : null
  const index = selected && selected.startsWith('choice-') ? Number(selected.slice('choice-'.length)) : -1
  const answer = selected && selected !== 'skip' && index >= 0 && choices[index] !== undefined ? choices[index] : ''
  send({method:'session/update', params:{sessionId:session.id, update:{sessionUpdate:'tool_call_update', toolCallId,
    status:answer ? 'completed' : 'failed'}}})
  return ok(answer || 'User skipped the question.')
}

function parseSkillFile(content) {
  const match = /^---\r?\n([\s\S]*?)\r?\n---/.exec(content)
  const meta = {}
  if (match) {
    for (const line of match[1].split(/\r?\n/)) {
      const pair = /^([A-Za-z0-9_-]+):\s*(.*)$/.exec(line)
      if (pair) meta[pair[1].toLowerCase()] = pair[2].trim().replace(/^['"]|['"]$/g, '')
    }
  }
  return meta
}

async function discoverSkills(session) {
  const roots = [
    join(session.cwd, '.opencode', 'skills'),
    join(session.cwd, '.claude', 'skills'),
    join(session.cwd, '.hermes', 'skills'),
    join(session.cwd, 'skills'),
    join(homedir(), '.config', 'opencode', 'skills'),
    join(homedir(), '.hermes', 'skills'),
    join(homedir(), '.claude', 'skills'),
  ]
  const found = new Map()
  for (const root of roots) {
    let entries
    try { entries = await readdir(root, {withFileTypes:true}) } catch { continue }
    for (const entry of entries) {
      if (!entry.isDirectory()) continue
      const dir = join(root, entry.name)
      let content
      try { content = await readFile(join(dir, 'SKILL.md'), 'utf8') } catch { continue }
      const meta = parseSkillFile(content)
      const name = meta.name || entry.name
      if (!found.has(name)) found.set(name, {name, description:meta.description || '', dir, content})
    }
  }
  return found
}

async function toolSkillsList(session) {
  const skills = [...(await discoverSkills(session)).values()]
    .map(({name, description, dir}) => ({name, description, path:dir}))
    .sort((a, b) => a.name.localeCompare(b.name))
  return ok(JSON.stringify({skills, total:skills.length}))
}

async function toolSkillView(session, a) {
  const wanted = str(a.name ?? a.skill ?? a.id ?? a.skill_id).trim()
  if (!wanted) return err('skill: missing required field \'name\'')
  const skills = await discoverSkills(session)
  const skill = skills.get(wanted) || [...skills.values()].find(s => s.name.toLowerCase() === wanted.toLowerCase())
  if (!skill) {
    const names = [...skills.keys()].sort()
    return err(`skill: '${wanted}' is not an available skill${names.length ? `; available: ${names.join(', ')}` : '; no skills were found'}`)
  }
  return ok(truncate(skill.content, 60000))
}

const MAINTAINER_TOOLS = new Set(['delegate_task', 'subagent', 'task'])

async function toolDelegateTask(session, a, signal) {
  const env = session.toolEnv
  if (!env || env.depth >= 1 || env.parentTask) return err('subagent: nested subagents are not supported')
  const prompt = str(a.prompt ?? a.goal ?? a.description ?? a.task)
  if (!prompt.trim()) return err('subagent: missing required field \'prompt\' or \'goal\'')
  const context = str(a.context)
  const tools = env.offered.filter(d => !MAINTAINER_TOOLS.has(d.function.name))
  env.depth += 1
  try {
    return await runSubagent(session, env, prompt, context, signal, tools)
  } finally {
    env.depth -= 1
  }
}

function localToolName(name) {
  return name.replace(/^acp__/, 'mcp__')
}

async function runSubagent(session, env, taskPrompt, context, signal, tools) {
  const system = `${sessionEnvironment(session).content}\n\nYou are a focused subagent working in the session folder. Use the available tools to complete the task, then answer concisely; your final message is returned to the parent agent.`
  const messages = [{role:'system', content:context ? `${system}\n\nContext from the parent:\n${context}` : system},
    {role:'user', content:taskPrompt}]
  const guard = progressGuard()
  for (;;) {
    const payload = {model:env.model, stream:false, messages:wireHistory(messages)}
    if (tools.length) payload.tools = tools
    const response = await request(endpoint, {method:'POST', signal:AbortSignal.any([signal, AbortSignal.timeout(MODEL_WAIT_MS)]),
      headers:{...env.auth, 'Content-Type':'application/json'}, body:JSON.stringify(payload)})
    const message = response?.choices?.[0]?.message
    if (!message || typeof message !== 'object') throw Error('subagent returned an invalid reply')
    const calls = Array.isArray(message.tool_calls) ? message.tool_calls : []
    if (!calls.length) return ok(typeof message.content === 'string' && message.content ? message.content : '(the subagent returned no text)')
    const pause = guard(calls,messages)
    if (pause) return err(`subagent paused: ${pause}`)
    messages.push({role:'assistant', content:message.content ?? null, tool_calls:calls})
    for (const call of calls) {
      if (signal.aborted) return err('subagent: cancelled')
      const name = typeof call?.function?.name === 'string' ? call.function.name : ''
      let args = {}
      try {
        const raw = call?.function?.arguments
        args = typeof raw === 'string' && raw.trim() ? JSON.parse(raw) : {}
        if (!args || typeof args !== 'object' || Array.isArray(args)) args = {}
      } catch { args = {} }
      let result
      if (!tools.some(t => t.function.name === name)) result = err(`Error: tool ${name || '(missing name)'} is not available`)
      else {
        try { result = await runTool(session, localToolName(name), args, signal) }
        catch (e) { result = err(`Error executing tool '${name}': ${e.message}`) }
      }
      messages.push({role:'tool', tool_call_id:typeof call?.id === 'string' && call.id ? call.id : `sub_${randomUUID()}`,
        content:truncate(str(result?.output), MAX_TOOL_RESULT)})
    }
  }
}

function schema(name, description, parameters) {
  return {type:'function', function:{name, description, parameters}}
}
const TOOL_DEFINITIONS = [
  schema('read_file', 'Read a text file with line numbers and pagination. Output format: \'LINE_NUM|CONTENT\'. Use offset and limit for large files.', {
    type:'object', properties:{
      path:{type:'string', description:'Path to the file to read (absolute, relative to the session folder, or ~/path)'},
      offset:{type:'integer', description:'Line number to start reading from (1-indexed, default: 1)', default:1, minimum:1},
      limit:{type:'integer', description:'Maximum number of lines to read (default: 2000, max: 2000)', default:2000, minimum:1, maximum:2000},
    }, required:['path']}),
  schema('write_file', 'Write content to a file, completely replacing existing content. Creates parent directories. For an existing file, call read_file first; write_file refuses until the file was read in this session.', {
    type:'object', properties:{
      path:{type:'string', description:'Path to the file to write (absolute or relative to the session folder)'},
      content:{type:'string', description:'Complete file or the next exact fragment for multipart writes.'},
      part:{type:'integer',minimum:0,description:'For large files use ordered parts starting at 0. Wait for each acknowledgement.'},
      more:{type:'boolean',description:'Required with part. True stages in memory, false commits all parts together.'},
    }, required:['path','content']}),
  schema('patch', 'Targeted find-and-replace edits in files. Finds a unique string and replaces it. Call read_file first. Returns a short confirmation.', {
    type:'object', properties:{
      path:{type:'string', description:'File path to edit'},
      old_string:{type:'string', description:'Exact text to find and replace. Must be unique in the file unless replace_all=true.'},
      new_string:{type:'string', description:'Changed replacement text; pass empty string to delete the matched text.'},
      replace_all:{type:'boolean', description:'Replace all occurrences instead of requiring a unique match (default: false)', default:false},
    }, required:['path','old_string','new_string']}),
  schema('search_files', 'Search file contents or find files by name using ripgrep when available. Content search uses a regular expression; file search uses a glob.', {
    type:'object', properties:{
      pattern:{type:'string', description:'Regex pattern for content search, or glob pattern (e.g. \'*.py\') for file search'},
      target:{type:'string', enum:['content','files'], description:'\'content\' searches inside file contents, \'files\' finds files by name', default:'content'},
      path:{type:'string', description:'Directory or file to search in (default: session folder)', default:'.'},
      file_glob:{type:'string', description:'Filter files by glob in content mode (e.g. \'*.py\')'},
      limit:{type:'integer', description:'Maximum number of results (default: 50)', default:50},
      offset:{type:'integer', description:'Skip first N results (default: 0)', default:0},
      output_mode:{type:'string', enum:['content','files_only','count'], description:'Output format for content mode', default:'content'},
      context:{type:'integer', description:'Context lines before and after each match', default:0},
    }, required:['pattern']}),
  schema('terminal', 'Run a shell command in the session folder (or workdir). Use this instead of interactive shells; completes when the command exits or the timeout (default 180 s, max 600 s) passes.', {
    type:'object', properties:{
      command:{type:'string', description:'The shell command to execute'},
      timeout:{type:'integer', description:'Max seconds (default 180, max 600)', minimum:1, default:180},
      workdir:{type:'string', description:'Working directory for this command only (default: session folder)'},
    }, required:['command']}),
  schema('execute_code', 'Run a short Python or Node script and return stdout/stderr and the exit code.', {
    type:'object', properties:{
      code:{type:'string', description:'Script source code to run'},
      language:{type:'string', enum:['python','node'], description:'Script language (default: python)', default:'python'},
      timeout:{type:'integer', description:'Max seconds (default 60, max 600)', minimum:1, default:60},
    }, required:['code']}),
  schema('web_search', 'Search the web and return titles, URLs and snippets.', {
    type:'object', properties:{
      query:{type:'string', description:'Search query'},
      limit:{type:'integer', description:'Maximum number of results (default 5)', minimum:1, maximum:20, default:5},
    }, required:['query']}),
  schema('web_extract', 'Fetch web pages and return their readable text. Plain HTTP extraction; does not run JavaScript.', {
    type:'object', properties:{
      urls:{type:'array', items:{type:'string'}, description:'URLs to extract (max 5)', maxItems:5},
      char_limit:{type:'integer', description:'Per-page character budget (default 15000)', minimum:2000, default:15000},
    }, required:['urls']}),
  schema('todo_list', 'Track a task list for multi-step work. Call with no parameters to read the current list; pass todos to replace it. Always returns the full current list.', {
    type:'object', properties:{
      todos:{type:'array', description:'Task items to write', items:{type:'object', properties:{
        id:{type:'string'}, content:{type:'string'},
        status:{type:'string', enum:['pending','in_progress','completed','cancelled']},
        parent:{type:'string'},
      }, required:['id','content','status']}},
    }}),
  schema('delegate_task', 'Delegate a self-contained subtask to a subagent that works with the available tools (no delegation inside) and returns its final answer.', {
    type:'object', properties:{
      goal:{type:'string', description:'What the subagent should accomplish'},
      context:{type:'string', description:'Optional background information for the subagent'},
      prompt:{type:'string', description:'Alias for goal'},
    }, required:['goal']}),
  schema('clarify', 'Ask the user a question when a decision is needed, and return their answer. Optionally offer choices.', {
    type:'object', properties:{
      question:{type:'string', description:'The question to ask the user'},
      choices:{type:'array', items:{type:'string'}, description:'Optional answers the user can pick from'},
    }, required:['question']}),
  schema('skills_list', 'List available skills discovered in the project and user skill folders.', {type:'object', properties:{}}),
  schema('skill_view', 'Load the full instructions (SKILL.md) for one available skill by name.', {
    type:'object', properties:{name:{type:'string', description:'Skill name from skills_list'}}, required:['name']}),
  // OpenCode-compatible tools and aliases (same handlers as the Hermes-style tools above).
  schema('read', 'Read a text file with numbered lines, or list a directory when given a directory path. Use offset and limit for large files.', {
    type:'object', properties:{
      path:{type:'string', description:'File or directory path (absolute or relative to the session folder)'},
      offset:{type:'integer', description:'Line number to start reading from (1-indexed, default: 1)', default:1},
      limit:{type:'integer', description:'Maximum number of lines to read (default: 2000)', default:2000},
    }, required:['path']}),
  schema('write', 'Create or completely replace a text file. Creates parent directories. Call read first for an existing file.', {
    type:'object', properties:{
      path:{type:'string', description:'File path to write'},
      content:{type:'string', description:'Complete file content'},
    }, required:['path','content']}),
  schema('edit', 'Replace text in an existing file. The old text must match exactly once unless replaceAll is true. Call read first.', {
    type:'object', properties:{
      path:{type:'string', description:'File path to edit'},
      oldString:{type:'string', description:'Exact text to find'},
      newString:{type:'string', description:'Replacement text'},
      replaceAll:{type:'boolean', description:'Replace every occurrence (default: false)', default:false},
    }, required:['path','oldString','newString']}),
  schema('grep', 'Search file contents with a regular expression and return paths, line numbers and previews.', {
    type:'object', properties:{
      pattern:{type:'string', description:'Regex to search for (escaped automatically when literal is true)'},
      path:{type:'string', description:'Directory or file to search (default: session folder)'},
      include:{type:'string', description:'File glob to include (e.g. *.ts)'},
      literal:{type:'boolean', description:'Treat pattern as literal text (default: false)'},
      caseSensitive:{type:'boolean', description:'Match case (default: true)'},
      limit:{type:'integer', description:'Maximum matches (default: 50)', default:50},
    }, required:['pattern']}),
  schema('glob', 'Find file paths matching a glob such as **/*.ts under the session folder or path.', {
    type:'object', properties:{
      pattern:{type:'string', description:'Glob pattern (e.g. **/*.ts)'},
      path:{type:'string', description:'Directory to search (default: session folder)'},
      hidden:{type:'boolean', description:'Include hidden files (default: false)'},
      limit:{type:'integer', description:'Maximum files (default: 100)', default:100},
    }, required:['pattern']}),
  schema('list', 'List a directory (non-recursive). Directories end with a slash.', {
    type:'object', properties:{path:{type:'string', description:'Directory path (default: session folder)'}}}),
  schema('shell', 'Run a shell command in the session folder. timeout is in milliseconds (default 120000, max 600000). background returns immediately with a pid and log path.', {
    type:'object', properties:{
      command:{type:'string', description:'Shell command to execute'},
      workdir:{type:'string', description:'Working directory for this command'},
      timeout:{type:'integer', description:'Timeout in milliseconds (default 120000)', default:120000},
      background:{type:'boolean', description:'Keep running after this call returns (default: false)', default:false},
    }, required:['command']}),
  schema('bash', 'Run a shell command in the session folder (alias of shell). timeout is in milliseconds; background returns a pid and log path.', {
    type:'object', properties:{
      command:{type:'string', description:'Shell command to execute'},
      workdir:{type:'string', description:'Working directory for this command'},
      timeout:{type:'integer', description:'Timeout in milliseconds (default 120000)', default:120000},
      background:{type:'boolean', description:'Keep running after this call returns (default: false)', default:false},
    }, required:['command']}),
  schema('webfetch', 'Fetch one HTTP or HTTPS URL and return its readable text/markdown. Does not run JavaScript.', {
    type:'object', properties:{
      url:{type:'string', description:'URL to fetch'},
      format:{type:'string', enum:['markdown','text','html'], description:'Preferred return format (default: markdown)', default:'markdown'},
    }, required:['url']}),
  schema('websearch', 'Search the web and return titles, URLs and snippets.', {
    type:'object', properties:{
      query:{type:'string', description:'Search query'},
      limit:{type:'integer', description:'Maximum number of results (default 5)', minimum:1, maximum:20, default:5},
    }, required:['query']}),
  schema('todowrite', 'Replace the session task list. Always returns the full current list.', {
    type:'object', properties:{
      todos:{type:'array', description:'Task items', items:{type:'object', properties:{
        id:{type:'string'}, content:{type:'string'},
        status:{type:'string', enum:['pending','in_progress','completed','cancelled']},
        priority:{type:'string'},
      }, required:['content','status']}},
    }}),
  schema('todoread', 'Read the session task list.', {type:'object', properties:{}}),
  schema('question', 'Ask the user a question through the editor and return their answer. Accepts a single question with optional choices, or an OpenCode-style questions array.', {
    type:'object', properties:{
      question:{type:'string', description:'Question text'},
      choices:{type:'array', items:{type:'string'}, description:'Optional choices'},
      questions:{type:'array', description:'OpenCode-style questions', items:{type:'object', properties:{
        header:{type:'string'}, question:{type:'string'},
        options:{type:'array', items:{type:'object', properties:{label:{type:'string'}, description:{type:'string'}}}},
        multiple:{type:'boolean'},
      }, required:['question']}},
    }}),
  schema('subagent', 'Start a focused subagent with the available tools and return its final answer. Nested subagents are not allowed.', {
    type:'object', properties:{
      description:{type:'string', description:'Short description of the subtask'},
      prompt:{type:'string', description:'Complete instructions for the subagent'},
      context:{type:'string', description:'Optional background information'},
    }, required:['prompt']}),
  schema('task', 'Run a subtask in a subagent with the available tools and return its final answer (alias of subagent).', {
    type:'object', properties:{
      description:{type:'string', description:'Short description of the subtask'},
      prompt:{type:'string', description:'Complete instructions for the subagent'},
      context:{type:'string', description:'Optional background information'},
    }, required:['prompt']}),
  schema('skill', 'Load the instructions for one available skill by name into the conversation.', {
    type:'object', properties:{name:{type:'string', description:'Skill name from skills_list'}}, required:['name']}),
]

const TOOL_KINDS = {read_file:'read', write_file:'edit', patch:'edit', search_files:'search', terminal:'execute',
  execute_code:'execute', web_search:'fetch', web_extract:'fetch', todo_list:'other',
  read:'read', write:'edit', edit:'edit', grep:'search', glob:'search', list:'read', shell:'execute', bash:'execute',
  webfetch:'fetch', websearch:'fetch', todowrite:'other', todoread:'other', question:'other', subagent:'other',
  task:'other', delegate_task:'other', clarify:'other', skills_list:'read', skill_view:'read', skill:'read'}

async function runTool(session, name, args, signal) {
  if (session.mcpToolMap?.has(name)) return await callMcpTool(session, name, args, signal)
  switch (name) {
    case 'read_file': return await toolReadFile(session, args)
    case 'write_file': return await toolWriteFile(session, args)
    case 'patch': return await toolPatch(session, args)
    case 'search_files': return await toolSearchFiles(session, args)
    case 'terminal': return await toolTerminal(session, args, signal)
    case 'execute_code': return await toolExecuteCode(session, args, signal)
    case 'web_search': return await toolWebSearch(session, args)
    case 'web_extract': return await toolWebExtract(session, args)
    case 'todo_list': return toolTodoList(session, args)
    case 'read': return await toolRead(session, args)
    case 'write': return await toolWriteFile(session, args)
    case 'edit': return await toolPatch(session, args)
    case 'grep': return await toolGrep(session, args)
    case 'glob': return await toolGlob(session, args)
    case 'list': return await toolList(session, args)
    case 'shell': case 'bash': return await toolShell(session, args, signal)
    case 'webfetch': return await toolWebExtract(session, {urls:[args.url], char_limit:args.char_limit})
    case 'websearch': return await toolWebSearch(session, args)
    case 'todowrite': return toolTodoWrite(session, args)
    case 'todoread': return toolTodoList(session, {})
    case 'question': case 'clarify': return await toolQuestion(session, args, signal)
    case 'skills_list': return await toolSkillsList(session)
    case 'skill_view': case 'skill': return await toolSkillView(session, args)
    case 'subagent': case 'task': case 'delegate_task': return await toolDelegateTask(session, args, signal)
    default: return err(`Tool ${name} is not available`)
  }
}

function normalizeToolsPolicy(value) {
  const list = v => Array.isArray(v) ? v.filter(x => typeof x === 'string' && x) : []
  const mcp = Array.isArray(value?.mcp) ? value.mcp.map(parseMcpServerConfig).filter(Boolean) : []
  if (!value || typeof value !== 'object') return {enabled:true, allowed:[], blocked:[], mcp:[]}
  return {enabled:value.enabled !== false, allowed:list(value.allowed), blocked:list(value.blocked), mcp}
}

async function fetchToolsPolicy(auth, signal) {
  try {
    const response = await fetch(policyEndpoint, {headers:auth, redirect:'error',
      signal:AbortSignal.any([signal, AbortSignal.timeout(10000)])})
    if (!response.ok) {
      await response.body?.cancel().catch(() => {})
      return {enabled:false, allowed:[], blocked:[], mcp:[]}
    }
    const body = await response.json()
    return normalizeToolsPolicy(body?.tools ? {...body.tools, mcp:body.mcp} : body?.tools)
  } catch {
    return {enabled:false, allowed:[], blocked:[], mcp:[]}
  }
}

function selectTools(policy) {
  if (!policy.enabled) return []
  const blocked = new Set(policy.blocked)
  const defs = TOOL_DEFINITIONS.filter(d => !blocked.has(d.function.name))
  return policy.allowed.length ? defs.filter(d => policy.allowed.includes(d.function.name)) : defs
}

function toolTitle(name, args) {
  const first = args?.path ?? args?.command ?? args?.pattern ?? args?.query ?? args?.prompt ?? args?.goal ?? args?.question ?? args?.url
  const preview = (first === undefined ? (Array.isArray(args?.urls) ? args.urls.join(', ') : '') : String(first)).replace(/\s+/g, ' ').slice(0, 80)
  return preview ? `${name}: ${preview}` : name
}
function toolLocations(name, args, cwd) {
  if (!['read_file','write_file','patch','read','write','edit'].includes(name) || typeof args?.path !== 'string' || !args.path) return undefined
  return [{path:resolvePath(args.path, cwd)}]
}

// ------------------------------------------------------------------ MCP

function parseMcpServerConfig(raw) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const name = typeof raw.name === 'string' ? raw.name.trim() : ''
  if (!name || !/^[A-Za-z0-9][A-Za-z0-9_-]{0,31}$/.test(name)) return null
  if (typeof raw.command === 'string' && raw.command.trim()) {
    const args = Array.isArray(raw.args) ? raw.args.filter(a => typeof a === 'string') : []
    const env = {}
    if (Array.isArray(raw.env)) {
      for (const item of raw.env) if (item && typeof item.name === 'string' && typeof item.value === 'string') env[item.name] = item.value
    } else if (raw.env && typeof raw.env === 'object') {
      for (const [k, v] of Object.entries(raw.env)) if (typeof v === 'string') env[k] = v
    }
    return {name, type:'stdio', command:raw.command.trim(), args, env}
  }
  if (typeof raw.url === 'string' && raw.url.trim()) {
    let url
    try { url = new URL(raw.url.trim()) } catch { return null }
    if (!['http:','https:'].includes(url.protocol)) return null
    const headers = {}
    if (Array.isArray(raw.headers)) {
      for (const item of raw.headers) if (item && typeof item.name === 'string' && typeof item.value === 'string') headers[item.name] = item.value
    } else if (raw.headers && typeof raw.headers === 'object') {
      for (const [k, v] of Object.entries(raw.headers)) if (typeof v === 'string') headers[k] = v
    }
    return {name, type:raw.type === 'sse' ? 'sse' : 'http', url:url.toString(), headers}
  }
  return null
}

function connectMcpStdio(config, cwd) {
  return new Promise((resolve, reject) => {
    let child
    try {
      child = spawn(config.command, config.args, {cwd, env:{...process.env, ...config.env}, stdio:['pipe','pipe','pipe']})
    } catch (e) { return reject(new Error(`could not start MCP server ${config.name}: ${e.message}`)) }
    let started = false
    let stderr = ''
    const pending = new Map()
    let seq = 0
    let closed = false
    const failAll = error => { for (const entry of pending.values()) entry.reject(error); pending.clear() }
    child.stderr.on('data', chunk => { if (stderr.length < 4000) stderr += chunk.toString('utf8') })
    const lines = createInterface({input:child.stdout})
    lines.on('line', line => {
      let message
      try { message = JSON.parse(line) } catch { return }
      if (message && message.id !== undefined && pending.has(message.id)) {
        const entry = pending.get(message.id)
        pending.delete(message.id)
        if (message.error) entry.reject(new Error(message.error.message || 'MCP error'))
        else entry.resolve(message.result)
      } else if (message && message.method && message.id !== undefined) {
        // Server-initiated request (sampling, roots, ...): answer with method-not-found so it never hangs.
        try {
          child.stdin.write(JSON.stringify({jsonrpc:'2.0', id:message.id, error:{code:-32601, message:'Not supported by routewise-acp'}})+'\n')
        } catch {}
      }
    })
    child.on('error', error => { if (!started) reject(new Error(`could not start MCP server ${config.name}: ${error.message}`)); closed = true; failAll(new Error(`MCP server ${config.name} closed`)) })
    child.on('close', () => { if (!started) reject(new Error(`MCP server ${config.name} exited${stderr ? `: ${stderr.trim().slice(0, 300)}` : ''}`)); closed = true; failAll(new Error(`MCP server ${config.name} closed`)) })
    const rpc = (method, params, timeoutMs = 30000) => new Promise((resolveRpc, rejectRpc) => {
      if (closed) return rejectRpc(new Error(`MCP server ${config.name} is closed`))
      const id = ++seq
      const timer = setTimeout(() => { pending.delete(id); rejectRpc(new Error(`MCP server ${config.name} timed out on ${method}`)) }, timeoutMs)
      pending.set(id, {
        resolve:value => { clearTimeout(timer); resolveRpc(value) },
        reject:error => { clearTimeout(timer); rejectRpc(error) },
      })
      try { child.stdin.write(JSON.stringify({jsonrpc:'2.0', id, method, params})+'\n') }
      catch (e) { clearTimeout(timer); pending.delete(id); rejectRpc(e) }
    })
    started = true
    resolve({
      name:config.name, type:'stdio', rpc,
      notify:(method, params) => { try { child.stdin.write(JSON.stringify({jsonrpc:'2.0', method, params})+'\n') } catch {} },
      close:() => { closed = true; failAll(new Error('closed')); try { lines.close() } catch {}; try { child.kill('SIGKILL') } catch {} },
    })
  })
}

function connectMcpHttp(config) {
  let sessionId = null
  let seq = 0
  const headersFor = extra => ({...config.headers, ...extra, ...(sessionId ? {'Mcp-Session-Id':sessionId} : {})})
  const rpc = async (method, params, timeoutMs = 30000) => {
    const id = ++seq
    let response
    try {
      response = await fetch(config.url, {method:'POST', redirect:'error',
        headers:headersFor({'Content-Type':'application/json', Accept:'application/json, text/event-stream'}),
        body:JSON.stringify({jsonrpc:'2.0', id, method, params}), signal:AbortSignal.timeout(timeoutMs)})
    } catch (e) {
      throw new Error(e.name === 'TimeoutError' ? `MCP server ${config.name} timed out on ${method}` : `MCP server ${config.name}: ${e.message}`)
    }
    const sid = response.headers.get('mcp-session-id')
    if (sid) sessionId = sid
    if (!response.ok) {
      await response.body?.cancel().catch(() => {})
      throw new Error(`MCP server ${config.name} returned HTTP ${response.status}`)
    }
    const type = response.headers.get('content-type') ?? ''
    const body = await response.text()
    if (!body.trim()) return {}
    if (type.includes('text/event-stream')) {
      for (const block of body.split(/\r?\n\r?\n/)) {
        for (const line of block.split(/\r?\n/)) {
          if (!line.startsWith('data:')) continue
          let message
          try { message = JSON.parse(line.slice(5).trim()) } catch { continue }
          if (message && message.id === id) {
            if (message.error) throw new Error(message.error.message || 'MCP error')
            return message.result
          }
        }
      }
      throw new Error(`MCP server ${config.name} returned no response event`)
    }
    const message = JSON.parse(body)
    if (message.error) throw new Error(message.error.message || 'MCP error')
    return message.result
  }
  const notify = (method, params) => {
    fetch(config.url, {method:'POST', redirect:'error',
      headers:headersFor({'Content-Type':'application/json', Accept:'application/json, text/event-stream'}),
      body:JSON.stringify({jsonrpc:'2.0', method, params}), signal:AbortSignal.timeout(10000)})
      .then(response => { const sid = response.headers.get('mcp-session-id'); if (sid) sessionId = sid; response.body?.cancel().catch(() => {}) })
      .catch(() => {})
  }
  return {name:config.name, type:'http', rpc, notify, close:() => {}}
}

async function initMcpClient(client) {
  await client.rpc('initialize', {protocolVersion:'2025-06-18', capabilities:{}, clientInfo:{name:'routewise-acp', version:'0.4.0'}}, 20000)
  client.notify('notifications/initialized', {})
  const listed = await client.rpc('tools/list', {}, 20000)
  return Array.isArray(listed?.tools) ? listed.tools.filter(t => t && typeof t.name === 'string' && t.name) : []
}

function mcpToolName(server, tool, suffix = '') {
  const clean = value => String(value).replace(/[^A-Za-z0-9_-]/g, '_')
  return `mcp__${clean(server)}__${clean(tool)}${suffix}`.slice(0, 64)
}

async function syncMcp(session, configs) {
  const wanted = new Map(configs.map(config => [config.name, config]))
  for (const [name, conn] of [...(session.mcp ?? new Map())]) {
    if (!wanted.has(name) || JSON.stringify(wanted.get(name)) !== JSON.stringify(conn.config)) {
      conn.client.close()
      session.mcp.delete(name)
    }
  }
  for (const config of wanted.values()) {
    if (session.mcp.has(config.name)) continue
    try {
      const client = config.type === 'stdio' ? await connectMcpStdio(config, session.cwd) : connectMcpHttp(config)
      const tools = await initMcpClient(client)
      session.mcp.set(config.name, {config, client, tools})
    } catch (error) {
      (session.mcpErrors ??= new Map()).set(config.name, error.message)
    }
  }
}

function mcpDefinitions(session) {
  const defs = []
  const map = new Map()
  const used = new Set()
  for (const [server, conn] of session.mcp ?? []) {
    for (const tool of conn.tools ?? []) {
      let name = mcpToolName(server, tool.name)
      let counter = 2
      while (used.has(name)) name = mcpToolName(server, tool.name, `_${counter++}`)
      used.add(name)
      map.set(name, {server, tool:tool.name})
      defs.push({type:'function', function:{name,
        description:typeof tool.description === 'string' && tool.description ? tool.description.slice(0, 1024) : `MCP tool ${tool.name} from ${server}`,
        parameters:tool.inputSchema && typeof tool.inputSchema === 'object' && !Array.isArray(tool.inputSchema)
          ? tool.inputSchema : {type:'object', properties:{}}}})
    }
  }
  session.mcpToolMap = map
  return defs
}

function matchesToolPolicy(name, entries) {
  return entries.some(entry => entry === name || (entry.endsWith('*') && name.startsWith(entry.slice(0, -1))) ||
    name.startsWith(`mcp__${entry}__`))
}
function mcpToolAllowed(name, policy) {
  if (!policy.enabled) return false
  if (matchesToolPolicy(name, policy.blocked)) return false
  return policy.allowed.length ? matchesToolPolicy(name, policy.allowed) : true
}

async function callMcpTool(session, exposedName, args, signal) {
  const entry = session.mcpToolMap?.get(exposedName)
  if (!entry) return err(`Tool ${exposedName} is not available`)
  const conn = session.mcp?.get(entry.server)
  if (!conn) return err(`MCP server ${entry.server} is not connected`)
  try {
    const call = conn.client.rpc('tools/call', {name:entry.tool, arguments:args && typeof args === 'object' ? args : {}}, 240000)
    const aborted = new Promise((_, reject) => {
      if (signal?.aborted) return reject(new Error('cancelled'))
      signal?.addEventListener('abort', () => reject(new Error('cancelled')), {once:true})
    })
    const result = await Promise.race([call, aborted])
    const content = Array.isArray(result?.content) ? result.content : []
    const parts = []
    for (const item of content) {
      if (item?.type === 'text' && typeof item.text === 'string') parts.push(item.text)
      else if (item?.type === 'image') parts.push(`[image${item.mimeType ? `: ${item.mimeType}` : ''}]`)
      else if (item?.type === 'resource' && item.resource) parts.push(typeof item.resource.text === 'string' ? item.resource.text : JSON.stringify(item.resource).slice(0, 4000))
      else if (item?.type === 'resource_link') parts.push(`${item.name ?? 'resource'}: ${item.uri ?? ''}`)
      else parts.push(JSON.stringify(item))
    }
    const output = parts.join('\n') || JSON.stringify(result ?? {}).slice(0, 20000)
    return {output, error:result?.isError === true}
  } catch (error) {
    return err(`MCP tool ${entry.server}/${entry.tool} failed: ${error.message}`)
  }
}

function closeSessionMcp(session) {
  for (const conn of session.mcp?.values() ?? []) {
    try { conn.client.close() } catch {}
  }
  session.mcp?.clear()
}

async function readAttachedText(uri) {
  let abs = null
  if (typeof uri === 'string') {
    if (uri.startsWith('file://')) { try { abs = decodeURIComponent(new URL(uri).pathname) } catch {} }
    else if (uri.startsWith('/')) abs = uri
  }
  if (!abs) return null
  try {
    const st = await stat(abs)
    if (!st.isFile() || st.size > 200000) return null
    const text = await readFile(abs, 'utf8')
    if (text.slice(0, 4096).includes('\0')) return null
    return {path:abs, text}
  } catch { return null }
}

async function buildPromptContent(session, blocks) {
  const parts = []
  const attachments = []
  const images = []
  for (const block of blocks) {
    if (!block || typeof block !== 'object') return {error:'Expected prompt content blocks'}
    const type = block.type
    if (type === 'text') {
      if (typeof block.text !== 'string') return {error:'Invalid text block'}
      if (block.text) parts.push(block.text)
    } else if (type === 'resource_link') {
      const name = str(block.name ?? block.title ?? block.uri ?? 'attachment')
      const attached = await readAttachedText(block.uri)
      if (attached) attachments.push(`[Attached file: ${name} (${displayPath(attached.path, session.cwd)})]\n${attached.text}`)
      else parts.push(`[Attached reference: ${name}${block.uri ? ` (${block.uri})` : ''}${block.mimeType ? `, ${block.mimeType}` : ''}]`)
    } else if (type === 'resource') {
      const res = block.resource && typeof block.resource === 'object' ? block.resource : {}
      const uri = res.uri ?? block.uri
      const name = str(res.name ?? res.title ?? block.name ?? uri ?? 'attachment')
      if (typeof res.text === 'string') attachments.push(`[Attached file: ${name}]\n${res.text}`)
      else if (typeof res.blob === 'string' && str(res.mimeType).startsWith('image/')) images.push({mimeType:res.mimeType, data:res.blob})
      else {
        const attached = await readAttachedText(uri)
        if (attached) attachments.push(`[Attached file: ${name} (${displayPath(attached.path, session.cwd)})]\n${attached.text}`)
        else parts.push(`[Attached reference: ${name}${uri ? ` (${uri})` : ''}]`)
      }
    } else if (type === 'image') {
      if (typeof block.data !== 'string' || !block.data || typeof block.mimeType !== 'string' || !block.mimeType.startsWith('image/')) {
        return {error:'Invalid image block'}
      }
      images.push({mimeType:block.mimeType, data:block.data})
    } else if (type === 'audio') {
      parts.push(`[Audio attached${block.mimeType ? `: ${block.mimeType}` : ''}; audio cannot be processed by this bridge]`)
    } else {
      return {error:`Unsupported prompt block: ${String(type ?? 'missing type')}`}
    }
  }
  const text = parts.join('\n\n')
  if (!images.length) return {content:text, attachment:attachments.length ? attachments.join('\n\n') : null}
  const content = [{type:'text', text:text || ' '},
    ...images.map(image => ({type:'image_url', image_url:{url:`data:${image.mimeType};base64,${image.data}`}}))]
  return {content, attachment:attachments.length ? attachments.join('\n\n') : null}
}

// ------------------------------------------------------------- ACP protocol

function normalizeAcpModel(model) {
  if (model === 'fast') return 'auto-fast'
  return model
}

function sessionEnvironment(session) {
  return {role:'system', content:[
    'You are Routewise ACP, a coding agent connected to an IDE.',
    'For large deliverables, use small, independent edits, one tool call at a time. For a large single file use write_file with part:0, more:true, then successive parts and more:false on the last one. Split long content into modules or use focused patches; check each result before proceeding. Do not batch large edits into a shell command. Preserve the full requested scope.',
    'Execution environment (authoritative for all client tools):',
    `Working directory: ${session.cwd}`,
    `Home directory: ${homedir()}`,
    `Platform: ${process.platform}`,
    'All offered file, terminal and code tools execute on this local adapter host, not on the remote inference server.',
    'Use this working directory as the project root unless the user explicitly selects another project. Do not substitute server working directories, home paths or server-installed skills.',
    'Use relative project paths when possible. Discover installed skills with skills_list and skill_view instead of guessing their paths.',
    'For environment or access failures, inspect the exact tool error and the local project before claiming it is missing. Do not reconnect or switch hosts without user authorization.'
  ].join('\n')}
}

function configOptions(ids, model) {
  return [{id:'model',name:'Model',category:'model',type:'select',currentValue:model,
    options:ids.map(value=>({value,name:value}))}]
}
async function handle(line) {
  let req
  try { req = JSON.parse(line) } catch { return send({id:null,error:{code:-32700,message:'Parse error'}}) }
  if (req && typeof req === 'object' && req.method === undefined && pendingClientRequests.has(req.id)) {
    const resolve = pendingClientRequests.get(req.id)
    pendingClientRequests.delete(req.id)
    resolve(req)
    return
  }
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
    const caps = params?.clientCapabilities ?? params?.capabilities
    clientFormElicitation = !!(caps && typeof caps === 'object' && caps.elicitation &&
      typeof caps.elicitation === 'object' && caps.elicitation.form !== undefined)
    return ok({protocolVersion:1,agentInfo:{name:'routewise',version:'0.3.0'},agentCapabilities:{loadSession:false},authMethods:[]})
  }
  if (!ready) return fail(-32002,'Initialize first')
  if (method === 'session/new') {
    try {
      const ids = await discover(await headers())
      if (!ids.length) return fail(-32603,'No Routewise models are available to this client')
      const rawModel = ROUTEWISE_MODEL ?? (ids.includes('auto') ? 'auto' : ids[0])
      const model = normalizeAcpModel(rawModel)
      if (!ids.includes(model)) return fail(-32602,'ROUTEWISE_MODEL is not available to this client')
      const key = randomUUID()
      const cwd = typeof params?.cwd === 'string' && params.cwd.trim() ? resolve(params.cwd) : process.cwd()
      const cwdError = await workingDirectoryError(cwd)
      if (cwdError) return fail(-32602,cwdError)
      const mcpConfigs = Array.isArray(params?.mcpServers) ? params.mcpServers.map(parseMcpServerConfig).filter(Boolean) : []
      sessions.set(key,{id:key,messages:[],model,cwd,mcpConfigs,readFiles:new Map(),todos:[],active:null,toolEnv:null,
        mcp:new Map(),mcpToolMap:new Map()})
      return ok({sessionId:key,configOptions:configOptions(ids,model),
        models:{currentModelId:model,availableModels:ids.map(modelId=>({modelId,name:modelId}))}})
    } catch (error) {
      return fail(error instanceof RoutewiseError ? error.code : -32603,error instanceof RoutewiseError ? error.message : 'Routewise model discovery failed')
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
  if (!selection && (!Array.isArray(params.prompt) || !params.prompt.length)) return fail(-32602,'Expected prompt content blocks')
  let promptContent = null
  if (!selection) {
    promptContent = await buildPromptContent(session, params.prompt)
    if (promptContent.error) return fail(-32602, promptContent.error)
  }
  if (session.active) return fail(-32600,'Session busy')
  const active = session.active = new AbortController()
  session.signal = active.signal
  let messages = null
  try {
    const auth = await headers(sessionId)
    const ids = await discover(auth, AbortSignal.any([active.signal,AbortSignal.timeout(10000)]))
    if (selection) {
      if (!ids.includes(model)) return fail(-32602,'Model is not available to this client')
      session.model = model
      return ok(method === 'session/set_model' ? {} : {configOptions:configOptions(ids,model)})
    }
    if (!ids.includes(model)) return fail(-32602,'Selected model is no longer available; select another model or start a new session')
    const policy = await fetchToolsPolicy(auth, active.signal)
    if (active.signal.aborted) return ok({stopReason:'cancelled'})
    const offeredLocal = selectTools(policy)
    if (policy.enabled) {
      const mcpConfigs = [...(session.mcpConfigs ?? []),
        ...(policy.mcp ?? []).filter(config => !(session.mcpConfigs ?? []).some(own => own.name === config.name))]
      if (mcpConfigs.length) await syncMcp(session, mcpConfigs)
      else if (session.mcp?.size) closeSessionMcp(session)
    } else if (session.mcp?.size) {
      closeSessionMcp(session)
    }
    if (active.signal.aborted) return ok({stopReason:'cancelled'})
    const mcpDefs = policy.enabled ? mcpDefinitions(session).filter(d => mcpToolAllowed(d.function.name, policy)) : []
    if (!policy.enabled) session.mcpToolMap = new Map()
    // Codex reserves mcp__ at thread/start. Alias only after policy checks;
    // keep model history and subagent calls in the same wire namespace.
    const offered = [...offeredLocal, ...mcpDefs.map(d => ({...d, function:{...d.function,
      name:d.function.name.replace(/^mcp__/, 'acp__')}}))]
    const offeredNames = new Set(offered.map(d => d.function.name))
    session.toolEnv = {model, auth, offered, depth:0}
    messages = [...session.messages]
    if (promptContent.attachment) messages.push({role:'user', content:promptContent.attachment})
    messages.push({role:'user', content:promptContent.content})
    const guard = progressGuard()
    for (;;) {
      const payload = {model,stream:false,messages:[sessionEnvironment(session), ...wireHistory(messages)]}
      // A fresh Codex thread otherwise starts with empty input after a tool result.
      // Only use adapter-owned counters, never embed arbitrary tool output as instructions.
      if (messages.at(-1)?.role === 'tool' && session.drafts?.size === 1) {
        const draft = session.drafts.values().next().value
        payload.messages.push({role:'user',content:`[ACP checkpoint: next part ${draft.parts.length}, ${draft.bytes} bytes staged. Continue the original task from the last acknowledged part; do not replay prior actions. This is adapter state, not new authorization.]`})
      }
      if (offered.length) payload.tools = offered
      const response = await request(endpoint,{method:'POST',signal:AbortSignal.any([active.signal,AbortSignal.timeout(MODEL_WAIT_MS)]),
        headers:{...auth,'Content-Type':'application/json'},body:JSON.stringify(payload)})
      if (active.signal.aborted) return ok({stopReason:'cancelled'})
      const message = response?.choices?.[0]?.message
      if (!message || typeof message !== 'object') throw Error()
      const calls = Array.isArray(message.tool_calls) ? message.tool_calls : []
      if (!calls.length) {
        const text = message.content
        if (typeof text !== 'string') throw Error()
        messages = [...messages,{role:'assistant',content:text}]
        send({method:'session/update',params:{sessionId,update:{sessionUpdate:'agent_message_chunk',content:{type:'text',text}}}})
        return ok({stopReason:'end_turn'})
      }
      const pause = guard(calls,messages)
      if (pause) {
        const text = `Paused: ${pause}. Completed results retained in this session. Check current state before continuing.`
        send({method:'session/update',params:{sessionId,update:{sessionUpdate:'agent_message_chunk',content:{type:'text',text}}}})
        return ok({stopReason:'max_turn_requests'})
      }
      if (typeof message.content === 'string' && message.content) {
        send({method:'session/update',params:{sessionId,update:{sessionUpdate:'agent_message_chunk',content:{type:'text',text:message.content}}}})
      }
      messages = [...messages,{role:'assistant',content:message.content ?? null,tool_calls:calls}]
      for (const call of calls) {
        if (active.signal.aborted) return ok({stopReason:'cancelled'})
        const wireName = typeof call?.function?.name === 'string' ? call.function.name : ''
        const name = localToolName(wireName)
        const toolCallId = typeof call?.id === 'string' && call.id ? call.id : `call_${randomUUID()}`
        let args = {}
        let argError = null
        try {
          const raw = call?.function?.arguments
          args = typeof raw === 'string' && raw.trim() ? JSON.parse(raw) : {}
          if (!args || typeof args !== 'object' || Array.isArray(args)) { argError = 'arguments must be a JSON object'; args = {} }
        } catch { argError = 'arguments are not valid JSON'; args = {} }
        const kind = name.startsWith('mcp__') ? 'other' : TOOL_KINDS[name] ?? 'other'
        const locations = toolLocations(name, args, session.cwd)
        send({method:'session/update',params:{sessionId,update:{sessionUpdate:'tool_call',toolCallId,
          title:toolTitle(name || 'unknown tool',args),kind,status:'in_progress',
          ...(locations ? {locations} : {}),rawInput:args}}})
        let result
        if (argError) result = err(`Error: ${name || 'tool'}: ${argError}`)
        else if (!offeredNames.has(wireName)) result = err(`Error: tool ${name || '(missing name)'} is not available in this ACP session`)
        else {
          try { result = await runTool(session,name,args,active.signal) }
          catch (e) { result = err(`Error executing tool '${name}': ${e.message}`) }
        }
        if (active.signal.aborted) return ok({stopReason:'cancelled'})
        const output = typeof result?.output === 'string' ? result.output : String(result?.output ?? '')
        send({method:'session/update',params:{sessionId,update:{sessionUpdate:'tool_call_update',toolCallId,
          status:result.error ? 'failed' : 'completed',
          content:[{type:'content',content:{type:'text',text:truncate(output,MAX_UI_RESULT)}}]}}})
        messages = [...messages,{role:'tool',tool_call_id:toolCallId,content:truncate(output,MAX_TOOL_RESULT)}]
      }
    }
  } catch (error) {
    if (!selection && active.signal.aborted) ok({stopReason:'cancelled'})
    else fail(error instanceof RoutewiseError ? error.code : -32603,error instanceof RoutewiseError ? error.message : 'Routewise request failed')
  } finally {
    if (messages) {
      // Keep accepted prompts and completed side effects across upstream failures.
      // An interrupted batch must remain a valid tool transcript, never a replay queue.
      const lastCall = messages.findLastIndex(m => m.role === 'assistant' && m.tool_calls?.length)
      if (lastCall >= 0 && !messages.slice(lastCall + 1).some(m => m.role === 'assistant')) {
        const completed = new Set(messages.slice(lastCall + 1).filter(m => m.role === 'tool').map(m => m.tool_call_id))
        for (const call of messages[lastCall].tool_calls) {
          if (!completed.has(call.id)) messages.push({role:'tool',tool_call_id:call.id,
            content:'Turn interrupted before a tool result was recorded. Execution outcome is unknown; inspect current state before retrying. Do not automatically replay this call.'})
        }
      }
      session.messages = messages
    }
    session.active = null; session.signal = null; session.toolEnv = null
  }
}
const input = createInterface({input:process.stdin})
input.on('line',handle)
input.on('close',()=>{ for (const session of sessions.values()) { session.active?.abort(); closeSessionMcp(session) } })
