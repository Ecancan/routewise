type Answer = { choice: string; confidence: number }
export type FlowEvent = {
  pick?: Answer & { threshold: number; options: string[]; total: number }
  kind: string; at: number; provider?: string; model?: string; status?: string; route?: string; reason?: string
}
export type Trace = {
  session_ref?: string; turn_ref?: string; parent_request?: string; previous_request?: string; phase?: string
  cycle_kind?: 'user'|'tool'|'continuation'|'unknown'; input_tokens?: number; output_tokens?: number
  id: string; started: number; finished?: number | null; status: string; requested: string
  harness?: string; machine?: string; agent?: string; source?: string; role?: string
  route?: string; decisions: string[]; provider?: string; selected?: string; actual?: string
  attempts: {provider: string; selected?: string; model: string; status: string}[]
  events?: FlowEvent[]
  event_evictions?: number
  input?: {messages: number; tools: number; stream: boolean}
  threshold?: number
  classification?: Record<string, Answer>
  economy?: { id: string | null; floor: number; count: number; quality: number; quota: number }
  ranking?: {id: string; score: number; quality: number; quota: number}[]
}

export function mergeCycles(history: Trace[], live: Trace[]) {
  return [...new Map([...history,...live].map(r=>[r.id,r])).values()].sort((a,b)=>b.started-a.started)
}
export function active(r: Trace) {
  return r.finished == null && !['complete','completed','failed','error','stopped','cancelled'].includes(r.status) && !r.events?.some(e=>e.kind==='terminal')
}
export function returnFrom(row: Trace, rows: Trace[]) {
  if (!row.session_ref || row.parent_request || !['tool','continuation'].includes(row.cycle_kind ?? '')) return
  if (!row.previous_request || row.previous_request===row.id) return
  const previous = rows.find(r=>r.id===row.previous_request && r.session_ref===row.session_ref)
  if (!previous || previous.parent_request || !['complete','completed'].includes(previous.status)) return
  // Conflicting metadata can rule out a link, never establish one.
  if (row.turn_ref && previous.turn_ref && row.turn_ref!==previous.turn_ref) return
  const terminal = previous.events?.find(e=>e.kind==='terminal')
  const received = row.events?.find(e=>e.kind==='received')
  if (!terminal || !received || (terminal.status && !['complete','completed'].includes(terminal.status))) return
  if (terminal.at<=received.at && (previous.finished ?? terminal.at)<=row.started) return previous
}
export function branches(rows: Trace[]) {
  const children = new Map<string,Trace[]>()
  const byId = new Map(rows.map(r=>[r.id,r]))
  for(const row of rows) if(row.parent_request){
    const list = children.get(row.parent_request) ?? []
    list.push(row)
    children.set(row.parent_request,list)
  }
  const seen = new Set<string>()
  const result: {row:Trace;depth:number}[]=[]
  function visit(row:Trace, depth:number){
    if(seen.has(row.id)) return
    seen.add(row.id)
    result.push({row,depth})
    children.get(row.id)?.forEach(child=>visit(child,depth+1))
  }
  for(const row of rows) if(!byId.has(row.parent_request ?? '')) visit(row,0)
  for(const row of rows) visit(row,0)
  return result
}
export function laneRef(row:Trace, byId:Map<string,Trace>){
  const seen=new Set<string>()
  let root=row
  while(root.parent_request && !seen.has(root.id)){
    seen.add(root.id)
    const parent=byId.get(root.parent_request)
    if(!parent) break
    root=parent
  }
  return root.session_ref || ''
}
export function clientName(r: Trace) {
  return [r.machine,r.harness || r.source].filter(Boolean).join(' · ') || 'Unknown client'
}
export function summary(r:Trace) {
  const retries=r.events?.filter(e=>e.kind==='fallback').length
  return [r.cycle_kind, r.phase, r.status, r.route, r.actual || r.selected,
    retries && `${retries} fallback${retries===1?'':'s'}`,
    r.finished!=null && `${Math.round((r.finished-r.started)*1000)} ms`,
    r.input_tokens!=null && `${r.input_tokens} in`,r.output_tokens!=null && `${r.output_tokens} out`].filter(Boolean).join(' · ')
}
