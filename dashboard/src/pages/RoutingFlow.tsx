import { createContext, useContext, useEffect, useState } from 'react'
import { Background, Controls, Handle, MarkerType, Position, ReactFlow, type Edge, type Node, type NodeProps } from '@xyflow/react'
import '@xyflow/react/dist/style.css'
import { useIsMobile } from '@/hooks/use-mobile'
import { ApiError, call } from '@/api/client'
import { PageHeader } from '@/components/app/PageHeader'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { useSession } from '@/state/session-context'
import { usePolling } from '@/state/usePolling'

import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'

import { active as running, laneRef, summary, clientName, mergeCycles, returnFrom, branches, type Trace, type FlowEvent } from './routingCycles'
import { CycleHistory } from './CycleHistory'

type Branch = {
  fallback?: FlowEvent
  selections: FlowEvent[]
  attempts: { start?: FlowEvent; result?: FlowEvent }[]
}

function observedPath(events: FlowEvent[]) {
  const decisions: FlowEvent[] = []
  const branches: Branch[] = [{ selections: [], attempts: [] }]
  let branch = branches[0]
  let stage = -1
  let activeBranch: Branch | undefined
  let terminal: FlowEvent | undefined
  const visited = new Set<number>()
  for (const event of events) {
    activeBranch = undefined
    switch (event.kind) {
      case 'received': stage = 0; break
      case 'decision': decisions.push(event); stage = 1; break
      case 'fallback':
        branch = { fallback: event, selections: [], attempts: [] }
        branches.push(branch)
        stage = 2; activeBranch = branch
        break
      case 'selected':
        branch.selections.push(event)
        stage = 2
        if (branch.fallback) activeBranch = branch
        break
      case 'attempt': {
        const previous = branch.attempts.at(-1)
        if (event.status === 'running') branch.attempts.push({ start: event })
        else if (previous?.start && !previous.result && previous.start.provider === event.provider) previous.result = event
        else branch.attempts.push({ result: event })
        stage = 2; activeBranch = branch
        break
      }
      case 'terminal': terminal = event; stage = 3; break
    }
    if (stage >= 0) visited.add(stage)
  }
  return { decisions, branches, stage, activeBranch, terminal, visited }
}

function target(event?: FlowEvent) {
  return [event?.provider, event?.model].filter(Boolean).join(' / ')
}

function BranchNode({ branch, index, current }: { branch: Branch; index: number; current: boolean }) {
  const { fallback, selections, attempts } = branch
  return <>
    <p className="font-medium">{fallback ? `Fallback ${index}` : 'Primary execution'}{current && <span className="ml-2 text-signal">Current</span>}</p>
    {fallback && <p className="mt-1 text-muted-foreground">{[target(fallback), fallback.route, fallback.reason].filter(Boolean).join(' · ')}</p>}
    {selections.map((selection, i) => (fallback || i > 0) && <p key={i} className="mt-1 text-muted-foreground">
      {[target(selection) && `Selected: ${target(selection)}`, selection.reason].filter(Boolean).join(' · ')}
    </p>)}
    {attempts.map(({ start, result }, i) => <p key={i} className={cn('mt-1', result?.status === 'error' ? 'text-destructive' : 'text-muted-foreground')}>
      {[target(start ?? result), result?.model && result.model !== start?.model && start?.model && `Reported: ${result.model}`, result?.status ?? start?.status].filter(Boolean).join(' · ')}
    </p>)}
  </>
}
function percent(n: number) { return `${Number((100 * n).toFixed(2))}%` }

function DecisionEvidence({ row }: { row: Trace }) {
  const economy = row.economy
  const outside = economy?.id && row.ranking?.length && row.ranking.every(c => c.id && c.id !== economy.id)
  return <>
    {row.classification && <section>
      <h3 className="font-medium">Classification · threshold {percent(row.threshold!)}</h3>
      {Object.entries(row.classification).map(([key, answer]) => <div key={key} className="flex justify-between gap-3 py-1">
        <span className="text-muted-foreground">{key.replaceAll('_', ' ')}</span>
        <span>{answer.choice} · {percent(answer.confidence)}{answer.confidence < row.threshold! && ' · below threshold'}</span>
      </div>)}
    </section>}
    {row.events?.map(({pick}, i) => pick && <section key={i}>
      <h3 className="font-medium">Backend choice: {pick.choice || 'Not reported'}</h3>
      <p>{percent(pick.confidence)} confidence · {percent(pick.threshold)} threshold</p>
      {pick.confidence < pick.threshold && <p>Below threshold. The backend choice was not accepted.</p>}
      <p className="mt-1 text-muted-foreground">Candidates ({pick.options.length} of {pick.total}): {pick.options.join(', ')}</p>
    </section>)}
    {economy && <section className="space-y-1 rounded-md bg-muted p-3 tabular-nums">
      <h3 className="font-medium">Simple economy · {economy.id || 'Not reported'}</h3>
      <p>{outside ? 'Outside the shortlist. ' : ''}The router compared {economy.count} eligible models and chose the lowest quota cost among those with quality ≥ {economy.floor.toFixed(3)}.</p>
      <p className="text-muted-foreground">Selected quality {economy.quality.toFixed(3)} · Quota cost {economy.quota.toFixed(3)}</p>
    </section>}
    {row.ranking?.length ? <section>
      <h3 className="font-medium">Pool shortlist</h3>
      <p className="mb-2 text-muted-foreground">Router scores, not probabilities. The first candidate is the router’s recommendation.</p>
      {row.ranking.map((c,i) => <div key={i} className="border-t py-2">
        {i+1}. {c.id || 'Not reported'}
        {economy && c.quality < economy.floor && <span> · Below quality floor</span>}
        <p className="text-xs text-muted-foreground">Score {c.score?.toFixed(3)} · Quality {c.quality?.toFixed(3)} · Quota cost {c.quota?.toFixed(3)}</p>
      </div>)}
    </section> : null}
  </>
}

function Inspector({row, step, close}: {row: Trace; step: Step; close: () => void}) {
  const input = row.input
  return <Dialog open onOpenChange={open => { if (!open) close() }}>
    <DialogContent className="max-h-[90dvh] grid-cols-1 overflow-y-auto text-sm wrap-anywhere tabular-nums sm:max-w-xl">
      <DialogHeader className="pr-5 text-left">
        <DialogTitle>{step.title}</DialogTitle>
        <DialogDescription>Request {row.id} · {new Date(row.started*1000).toLocaleTimeString()}</DialogDescription>
      </DialogHeader>
      <div className="grid gap-3 border-y py-3 sm:grid-cols-2">
        <div><h3 className="font-medium">Request</h3>{row.requested}
          <p className="text-muted-foreground">{[row.machine,row.harness,row.source,row.role,row.agent].filter(Boolean).join(' · ')}</p>
          {input && <p className="text-muted-foreground">{input.messages} message{input.messages === 1 ? '' : 's'} · {input.tools} tools · {input.stream ? 'Streaming' : 'Non-streaming'}</p>}
        </div>
        <div><h3 className="font-medium">Response · {row.status}</h3>
          <p>Selected: {row.selected || 'Not recorded'}</p>
          <p>Actual: {row.actual || (row.finished == null ? 'Pending' : 'Not reported')}</p>
          {row.finished != null && <p>{Math.round((row.finished-row.started)*1000)} ms total</p>}
        </div>
      </div>
      {step.id === '1' && <DecisionEvidence row={row} />}
      <section><h3 className="font-medium">Step history</h3>
        {!step.events.length && <p className="text-muted-foreground">No events recorded for this step.</p>}
        {step.events.map((event,i) => <div key={i} className="mt-2 grid grid-cols-[5rem_1fr] gap-2">
          <span className="text-muted-foreground">+{Math.round((event.at-row.started)*1000)} ms</span>
          <div><p>{[event.kind,event.status,event.route,target(event)].filter(Boolean).join(' · ')}</p>
            {event.reason && <p className="text-muted-foreground">{event.reason}</p>}</div>
        </div>)}
      </section>
      <p className="text-xs text-muted-foreground">Metadata only. Message bodies and private reasoning are not retained.</p>
    </DialogContent>
  </Dialog>
}

type Step = { id: string; title: string; events: FlowEvent[]; inspect: () => void; current: boolean; visited: boolean; body: React.ReactNode }
type RouteNode = Node<Record<string, never>, 'route'>
const RouteSteps = createContext(new Map<string, Step>())

function RouteCard({ id, targetPosition, sourcePosition }: NodeProps<RouteNode>) {
  const data = useContext(RouteSteps).get(id)
  if (!data) return null
  return <div role="listitem" aria-current={data.current ? 'step' : undefined} data-path={data.visited ? 'visited' : undefined}
    className={cn('rounded-lg border bg-card text-sm wrap-anywhere', data.current ? 'border-signal ring-2 ring-signal/40' : data.visited && 'border-muted-foreground/60')}>
    <Handle type="target" position={targetPosition!} className="invisible" />
    <div role="button" tabIndex={0} aria-haspopup="dialog" aria-label={`Inspect ${data.title}`}
      onClick={data.inspect} onKeyDown={event => {
        if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); data.inspect() }
      }} className="pointer-events-auto nowheel nodrag nopan max-h-44 max-md:max-h-[76px] max-md:p-1.5 max-md:text-xs cursor-pointer overflow-auto rounded-lg p-3 hover:bg-muted focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-signal">
      {data.body}
    </div>
    <Handle type="source" position={sourcePosition!} className="invisible" />
    <Handle id="back-in" type="target" position={Position.Top} style={{left:'32%'}} className="invisible" />
    <Handle id="back-out" type="source" position={Position.Bottom} className="invisible" />
    <Handle id="child" type="source" position={Position.Right} className="invisible" />
    <Handle id="parent" type="target" position={Position.Right} className="invisible" />

  </div>
}
const Labels=createContext(new Map<string,React.ReactNode>())
type SessionNode = Node<{ref:string},'session'>
function SessionLabel({data}:NodeProps<SessionNode>){
  return <div className="nodrag nopan pointer-events-auto rounded-md bg-card px-2 py-1 text-card-foreground" data-testid="session-lane">{useContext(Labels).get(data.ref)}</div>
}
const nodeTypes = { route: RouteCard, session:SessionLabel }

type Inspection = {request: string; step: string; evictions?: number}
function makeSteps(r:Trace, inspect:(value:Inspection)=>void) {
  const path = observedPath(r?.events ?? [])
  const initial = path.branches[0].selections[0]
  const active = r && !path.terminal && running(r) ? path.stage : -1
  const duration = r?.finished != null && Number.isFinite(r.finished - r.started) && r.finished >= r.started
    ? `${Math.round((r.finished - r.started) * 1000)} ms` : undefined
  const steps=r?[
    ['Source',[r.machine,r.harness,r.source].filter(Boolean).join(' · ') || 'Unknown client',`Requested: ${r.requested}`],
    ['Decision',(r.decisions ?? []).join(' → ') || initial?.route || r.route || (r.status==='routing'?'Deciding…':'No decision recorded'),(r.decisions ?? []).length ? initial?.route || r.route : undefined],
    ['Worker / provider',[r.role,r.agent,initial ? initial.provider : r.provider].filter(Boolean).join(' · ') || 'Not selected',
      (initial ? initial.model : r.selected) && `Selected: ${initial ? initial.model : r.selected}`],
    ['Actual model',r.actual || (r.status==='running'?'Waiting for output':'Not reported'),[path.terminal?.status ?? r.status, duration].filter(Boolean).join(' · ')],
  ]:[]
  const cards: Step[] = steps.map(([label,value,detail],i) => {
    const current = active === i && !path.activeBranch
    const events = (r?.events ?? []).filter(e => e.kind === ['received','decision','selected','terminal'][i])
    return { id: String(i), title: label!, events, inspect: () => inspect({request:r!.id,step:String(i)}), current, visited: i===2 ? !!initial : path.visited.has(i), body: <>
        <div className="flex flex-wrap items-center gap-x-2 text-xs text-muted-foreground">
          {label}{current && <span className="font-medium text-signal">Current</span>}
        </div>
        <div className="my-1 font-medium">{value}</div>
        <div className={i===3&&r&&['error','stopped'].includes(r.status)?'text-destructive':'text-muted-foreground'}>{detail}</div>
        {i === 1 && path.decisions.map((event, index) => {
          const label = target(event) || event.route
          const parts = [label && !value?.includes(label) ? label : undefined, event.reason].filter(Boolean)
          return parts.length > 0 && <p key={index} className="mt-1 text-xs text-muted-foreground">{parts.join(' · ')}</p>
        })}
        {i === 2 && initial?.reason && <p className="mt-1 text-xs text-muted-foreground">{initial.reason}</p>}
      </> }
  })
  path.branches.forEach((branch, index) => {
    if (!branch.fallback && !branch.attempts.length) return
    const current = active === 2 && path.activeBranch === branch
    cards.splice(cards.length - 1, 0, { id: `execution-${index}`, current, visited: true,
      title: index ? `Fallback ${index}` : 'Primary execution',
      events: [branch.fallback, ...branch.selections, ...branch.attempts.flatMap(a => [a.start,a.result])].filter((e): e is FlowEvent => !!e),
      inspect: () => inspect({request:r!.id,step:`execution-${index}`,evictions:r!.event_evictions ?? 0}),
      body: <BranchNode branch={branch} index={index} current={current} /> })
  })
  return cards
}
type PathGroup={ref:string; paths:Trace[]; cycles:Trace[]; label:React.ReactNode}
function Diagram({groups,live,inspect,overlay}: {groups:PathGroup[]; live:boolean; inspect:(value:Inspection)=>void;overlay:React.ReactNode}) {
  const mobile = useIsMobile()
  const nodes: (RouteNode|SessionNode)[]=[]
  const edges: Edge[]=[]
  const steps = new Map<string,Step>()
  const single=groups.length===1 && groups[0].paths.length===1
  let y=0
  const labels=new Map(groups.map(group=>[group.ref,group.label]))
  for(const {ref,paths:rows,cycles:all} of groups){
    if(ref){
      nodes.push({id:`session:${ref}`,type:'session',position:{x:0,y},style:{width:mobile?282:1010},data:{ref}})
      y+=mobile?108:64
    }
    for(const {row,depth} of branches(rows)) {
    const cards=makeSteps(row,inspect)
    const key=(id:string)=>`${row.id}:${id}`
    const previous=returnFrom(row,all)
    function link(source:string,target:string,observed:boolean,moving:boolean,side?:'return'|'child') {
      const color=observed?'var(--signal)':'var(--muted-foreground)'
      edges.push({domAttributes:side==='return'?{'data-testid':'cycle-loop','data-return-source':source,'data-return-target':target,'aria-description':'Observed cycle return'} as Edge['domAttributes']:undefined,id:single ? `${source.slice(row.id.length+1)}-${target.slice(row.id.length+1)}` : `${source}->${target}`,source,target,type:'smoothstep',
        sourceHandle:side==='return'?'back-out':side==='child'?'child':undefined,
        targetHandle:side==='return'?'back-in':side==='child'?'parent':undefined,
        animated:live && observed && moving,
        style:{stroke:color,strokeWidth:2,strokeDasharray:observed?undefined:'3 5'},
        markerEnd:{type:MarkerType.ArrowClosed,color}})
    }
    cards.forEach((card,i)=>{
      const id=key(card.id)
      const col=mobile ? i%2===0 ? 0 : 1 : i
      const line=mobile ? Math.floor(i/2) : 0
      const detail=[row.parent_request && `Child of ${row.parent_request.slice(0,8)}`,previous && `${row.cycle_kind} return from ${previous.id.slice(0,8)}`].filter(Boolean).join(' · ')
      steps.set(id,i===0 && (detail || rows.length>1) ? {...card,body:<><p className="mb-1 text-xs font-medium">{row.id.slice(0,8)} · {detail || row.status}</p>{card.body}</>}:card)
      nodes.push({id,type:'route',data:{},style:{width:mobile?128:178},
        position:{x:(mobile?154:208)*col+Math.min(depth,3)*4,y:y+line*92},
        targetPosition:mobile && i%2===0 ? Position.Top : Position.Left,
        sourcePosition:mobile && i%2===1 ? Position.Bottom : Position.Right})
      if(!i) return
      const from=cards[i-1]
      link(key(from.id),id,from.visited && card.visited,card.current)
    })
    if(previous && cards[0].visited) link(`${previous.id}:3`,key('0'),true,cards[0].current,'return')
    if(row.parent_request && depth) link(`${row.parent_request}:0`,key('0'),true,!!steps.get(`${row.parent_request}:0`)?.visited && cards[0].visited && cards[0].current,'child')
    y+=mobile?Math.ceil(cards.length/2)*92:200
    }
  }
  return <div role="list" aria-label="Observed routing path" className="min-w-0 overflow-hidden rounded-lg border bg-background motion-reduce:[&_.animated_path]:animate-none"
    style={{height:mobile?'max(640px, 76dvh)':'clamp(440px, 68dvh, 920px)',position:'relative'}}>
    <Labels.Provider value={labels}><RouteSteps.Provider value={steps}>
      <ReactFlow style={{backgroundColor:'var(--background)'}} key={`${mobile}:${nodes.map(n=>n.id).join(',')}`} defaultNodes={nodes} edges={edges} nodeTypes={nodeTypes}
        nodesDraggable={false} nodesConnectable={false} elementsSelectable={false} zoomOnScroll={false} preventScrolling={false}
        fitView fitViewOptions={{padding:0.08,maxZoom:1}} minZoom={mobile?0.75:0.35}>
        <Background gap={20} color="var(--border)" />
        <Controls showInteractive={false} orientation="horizontal" />
      </ReactFlow>
    </RouteSteps.Provider></Labels.Provider>
    {groups.length===1 && !groups[0].ref && <div className="absolute top-2 left-2 z-10 max-w-full bg-card p-2"><RequestFooter r={groups[0].paths[0]}/></div>}
    {overlay}
  </div>
}
async function loadFlow() {
  try { return await call<Trace[]>('/api/activity/flow') }
  catch (error) {
    if (error instanceof ApiError && error.status === 403) return null
    throw error
  }
}
export function LiveRoutingPage() {
  return <>
    <PageHeader title="Live Routing" description="Follow simultaneous sessions on one map. Select a cycle or a step to inspect it." />
    <RoutingFlow />
  </>
}

function RoutingFlow() {
  const [frozen,setFrozen]=useState<Trace[] | null>(null)
  const paused = frozen !== null
  const [pin,setPin]=useState('')
  const [inspecting, inspect] = useState<{request: string; step: string; evictions?: number} | null>(null)
  const [archive,setArchive]=useState<Trace[]>([])
  const session=useSession()
  const {data,error,loading,refresh}=usePolling(async ()=>{
    const snapshot=await loadFlow()
    if(snapshot) setArchive(old=>mergeCycles(old,snapshot.filter(r=>r.session_ref && !running(r))))
    return snapshot
  },1500,false,session.expire,!paused)
  const [connected, setConnected] = useState(false)
  const watching = !paused && Array.isArray(data)
  useEffect(() => {
    if (!watching) return
    const stream = new EventSource('/api/activity/flow?watch=1')
    let timer: number | undefined
    let pending = false
    let dirty = false
    // Collapse bursts, but keep a trailing update when a fetch is in flight.
    function schedule() {
      dirty = true
      if (pending) return
      pending = true
      timer = window.setTimeout(async () => {
        dirty = false
        await refresh()
        pending = false
        if (dirty) schedule()
      }, 50)
    }
    stream.onmessage = () => { setConnected(true); schedule() }
    stream.onerror = () => setConnected(false)
    return () => {
      dirty = false
      window.clearTimeout(timer)
      stream.close()
      setConnected(false)
    }
  }, [watching, refresh])
  const [startupError,setStartupError]=useState(false)
  const [pages,setPages]=useState(new Map<string,{offset:number;busy?:boolean;done?:boolean;error?:boolean}>())
  const [focus,setFocus]=useState('')
  const [history,setHistory]=useState('')
  const [pinned,setPinned]=useState(new Set<string>())
  const [client,setClient]=useState('')
  const [profile,setProfile]=useState('')
  const [fit,setFit]=useState(0)
  useEffect(()=>{
    let cancelled=false
    call<Trace[]>('/api/activity/flow?history=1&offset=0').then(batch=>{
      if(!cancelled && Array.isArray(batch)) setArchive(old=>mergeCycles(batch,old))
    }).catch(()=>{if(!cancelled) setStartupError(true)})
    return ()=>{cancelled=true}
  },[])
  async function older(ref:string){
    const page=pages.get(ref)
    if(!ref || page?.busy || page?.done) return
    const offset=page?.offset ?? 0
    setPages(old=>new Map(old).set(ref,{offset,busy:true}))
    try {
      const batch=await call<Trace[]>('/api/activity/flow?history=1&session_ref='+encodeURIComponent(ref)+'&offset='+offset)
      const matching=batch.filter(row=>row.session_ref===ref)
      setArchive(old=>mergeCycles(matching,old))
      setPages(old=>new Map(old).set(ref,{offset:offset+batch.length,done:batch.length<100}))
    } catch {
      setPages(old=>new Map(old).set(ref,{offset,error:true}))
    }
  }
  if (!loading && !error && !data) return <p role="alert" className="text-sm text-muted-foreground">Request traces are not available to this account.</p>
  const rows=frozen ?? mergeCycles(archive,Array.isArray(data)?data:[])
  const r=rows.find(row=>row.id===inspecting?.request)
  const cards=r?makeSteps(r,inspect):[]
  const lanes=new Map<string,Trace[]>()
  const byId=new Map(rows.map(row=>[row.id,row]))
  const selected=rows.find(row=>row.id===pin)
  for(const row of rows){
    if(client && clientName(row)!==client || profile && row.requested!==profile) continue
    const ref=laneRef(row,byId)
    if(focus && focus!==ref || pin && (!selected || laneRef(selected,byId)!==ref)) continue
    const lane=lanes.get(ref) ?? []
    lane.push(row)
    lanes.set(ref,lane)
  }
  function choose(id:string){
    setPin(id)
    setHistory('')
  }
  function reset(){setFocus('');setPin('');setClient('');setProfile('');setHistory('')}
  // Execution indexes can refer to different branches after ring eviction.
  const expired = inspecting?.evictions !== undefined && inspecting.evictions !== (r?.event_evictions ?? 0)
  const step = expired ? undefined : cards.find(c => c.id === inspecting?.step)
  const groups:PathGroup[]=(lanes.has('') && Array.isArray(data) && data.length>0 && data.every(row=>!row.session_ref) ? [['', lanes.get('')!] as [string,Trace[]]] : [...lanes]).sort(([a,x],[b,z])=>Number(pinned.has(b))-Number(pinned.has(a)) || Number(z.some(running))-Number(x.some(running))).filter(([ref,cycles],index)=>index===0 || cycles.some(running) || pinned.has(ref) || !!ref && (ref===focus || ref===history)).map(([ref,cycles])=>{
      const active=cycles.filter(running)
      const current=cycles.find(row=>row.id===pin) ?? (ref ? active[0] : undefined) ?? cycles[0]

      const showing=history===ref && !!ref
      const visible=new Set((pin || !ref || !active.length?[current]:active).map(row=>row.id))
      const lookup=new Map(cycles.map(row=>[row.id,row]))
      for(const id of visible){
        const row=lookup.get(id)
        if(!row) continue
        const parent=row.parent_request
        if(parent && lookup.has(parent)) visible.add(parent)
        const previous=returnFrom(row,cycles)
        if(previous) visible.add(previous.id)
      }
      const paths=cycles.filter(row=>visible.has(row.id)).reverse()
      const label=<div className="flex flex-wrap items-center gap-1 text-xs">
        <span className="max-w-40 truncate font-medium" title={clientName(current)}>{clientName(current)}</span>
        <span className="text-muted-foreground" title={ref}>{ref.slice(0,8)} · {active.length?`${active.length} active`:'Idle'}</span>
        <span className="sr-only">{active.map(summary).join(' ')} {summary(current)}</span>
        <div className="flex max-w-full items-center gap-1 overflow-x-auto nowheel">
          {cycles.slice(0,8).reverse().map((cycle,i,list)=><button key={cycle.id} type="button"
            aria-label={`Cycle ${cycles.length-list.length+i+1}: ${cycle.id}`} title={summary(cycle)} aria-pressed={cycle===current}
            className={cn('size-7 shrink-0 rounded border tabular-nums',cycle===current?'bg-primary text-primary-foreground':'bg-card',cycle.status==='error' && 'border-destructive')}
            onClick={()=>choose(cycle.id)}>{cycles.length-list.length+i+1}</button>)}
        </div>
        <div className="ml-auto flex items-center gap-1">
          <Button size="sm" variant="ghost" aria-pressed={pinned.has(ref)} onClick={()=>{
            const next=new Set(pinned)
            if(!next.delete(ref)) next.add(ref)
            setPinned(next)
          }}>{pinned.has(ref)?'Unpin':'Pin'}</Button>
          {!focus && <Button size="sm" variant="ghost" onClick={()=>setFocus(ref)}>Focus</Button>}
          <Button size="sm" variant="outline" aria-expanded={showing} onClick={()=>{
            setHistory(showing?'':ref)
            if(!showing && !paused) void older(ref)
          }}>History</Button>
        </div>
      </div>
      return {ref,paths,cycles,label}
    })
  const page=pages.get(history)
  const past=lanes.get(history)
  const newer=selected?lanes.get(laneRef(selected,byId))?.findIndex(row=>row.id===pin) ?? 0:0
  return <section aria-label="Routing flow" className="mb-4 grid min-w-0 grid-cols-1 gap-4 rounded-xl border bg-card p-4 text-sm">
    <div className="flex flex-wrap items-center gap-3">
      <h2 className="font-medium">Routing flow</h2>
      <span className="mr-auto text-muted-foreground">{error?'Disconnected':paused?'Paused':loading?'Connecting…':connected?'Live':'Polling · 1.5 s'}</span>
      <select aria-label="Follow request" className="h-9 min-w-0 max-w-full rounded-md border bg-background px-2 sm:max-w-80" value={pin} onChange={e=>{reset();choose(e.target.value)}}>
        <option value="">Follow latest</option>
        {pin&&!selected&&<option value={pin}>Request expired</option>}
        {rows.map(v=><option key={v.id} value={v.id}>{new Date(v.started*1000).toLocaleTimeString()} · {v.harness||v.source||v.requested} · {v.status} · {v.id.slice(0,8)}</option>)}
      </select>
      <Button variant="outline" size="sm" disabled={loading} onClick={()=>setFrozen(paused?null:rows)}>{paused?'Resume':'Pause'}</Button>
    </div>
    {inspecting && (r && step ? <Inspector row={r} step={step} close={() => inspect(null)} /> :
      <Button variant="outline" onClick={() => inspect(null)}>Trace expired · Return to diagram</Button>)}
    {error&&<p role="alert">Refresh failed. Showing the last snapshot.</p>}
    <div className="flex flex-wrap items-center gap-2">
      <Button size="sm" variant={focus?'outline':'secondary'} onClick={reset}>Sessions</Button>
      {focus && <span className="font-medium wrap-anywhere">Focus · {focus}</span>}
      <select aria-label="Client" className="h-9 min-w-0 max-w-full rounded-md border bg-background px-2" value={client} onChange={e=>{setClient(e.target.value);setPin('');setFocus('')}}>
        <option value="">All clients</option>{[...new Set(rows.map(clientName))].map(name=><option key={name}>{name}</option>)}
      </select>
      <select aria-label="Profile" className="h-9 min-w-0 max-w-full rounded-md border bg-background px-2" value={profile} onChange={e=>{setProfile(e.target.value);setPin('');setFocus('')}}>
        <option value="">All profiles</option>{[...new Set(rows.map(row=>row.requested))].map(name=><option key={name}>{name}</option>)}
      </select>
      <select aria-label="Session" className="h-9 min-w-0 max-w-52 rounded-md border bg-background px-2" value={focus} onChange={e=>{setFocus(e.target.value);setPin('');setHistory('')}}>
        <option value="">All active sessions</option>{[...new Set(rows.map(row=>laneRef(row,byId)))].filter(Boolean).map(ref=><option key={ref} value={ref}>{ref.slice(0,8)}</option>)}
      </select>
      <Button size="sm" variant="outline" onClick={()=>setFit(fit+1)}>Fit</Button>
    </div>
    {startupError && <p role="status">Recent history unavailable. Live requests are still shown.</p>}
    {pin && <div className="flex items-center gap-2"><span role="status">{newer>0?`${newer} new ${newer===1?'cycle':'cycles'}`:'Following request'}</span>
        <Button size="sm" onClick={()=>{setPin('');setHistory('');setFrozen(null)}}>Jump to live</Button></div>}
    {!!groups.length && <Diagram key={fit} groups={groups} live={!paused && !error} inspect={inspect} overlay={history && past &&
      <aside className="absolute right-2 top-2 z-10 w-80 max-w-[95%] rounded-lg border bg-background p-2 shadow-sm">
        <div className="flex items-center justify-between p-1">Cycles · {history.slice(0,8)}<Button size="sm" variant="ghost" onClick={()=>setHistory('')}>Close</Button></div>
        <CycleHistory rows={past} selected={pin || past[0].id} choose={choose}/>
        {!page?.done && <Button variant="outline" disabled={page?.busy || paused} onClick={()=>void older(history)}>{page?.busy?'Loading…':page?.error?'Retry history':'Load older'}</Button>}
      </aside>}/>}
    {!lanes.size && <p className="text-muted-foreground">{pin?'Request no longer retained. Choose Follow latest.':loading?'Loading requests…':error?'Could not load requests. Retrying automatically.':rows.length?'No matching sessions.':'Waiting for requests. Send a request through Routewise to see its path.'}</p>}
  </section>
}

function RequestFooter({r}:{r:Trace}) {
  return <div className="flex flex-wrap gap-3 text-xs text-muted-foreground"><span>Request {r.id.slice(0,8)} · {new Date(r.started*1000).toLocaleTimeString()}</span>
      {!r.events?.length&&r.attempts.length>0&&<details key={r.id} className="min-w-0 wrap-anywhere">
        <summary className="cursor-pointer">Attempts ({r.attempts.length})</summary>
        {r.attempts.map((a,i)=><p key={i}>{i+1}. {a.selected && a.selected!==a.model && `${a.selected} → `}{a.provider}/{a.model} · {a.status}</p>)}
      </details>}
    </div>
}
