import { createContext, useContext, useEffect, useState } from 'react'
import { Background, Controls, Handle, MarkerType, Position, ReactFlow, type Node, type NodeProps } from '@xyflow/react'
import '@xyflow/react/dist/style.css'
import { useIsMobile } from '@/hooks/use-mobile'
import { ApiError, call } from '@/api/client'
import { PageHeader } from '@/components/app/PageHeader'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { useSession } from '@/state/session-context'
import { usePolling } from '@/state/usePolling'

import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'

type Answer = { choice: string; confidence: number }
type FlowEvent = {
  pick?: Answer & { threshold: number; options: string[]; total: number }
  kind: string; at: number; provider?: string; model?: string; status?: string; route?: string; reason?: string
}
type Trace = {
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
  const data = useContext(RouteSteps).get(id)!
  return <div role="listitem" aria-current={data.current ? 'step' : undefined} data-path={data.visited ? 'visited' : undefined}
    className={cn('rounded-lg border bg-card text-sm wrap-anywhere', data.current ? 'border-signal ring-2 ring-signal/40' : data.visited && 'border-muted-foreground/60')}>
    <Handle type="target" position={targetPosition!} className="invisible" />
    <div role="button" tabIndex={0} aria-haspopup="dialog" aria-label={`Inspect ${data.title}`}
      onClick={data.inspect} onKeyDown={event => {
        if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); data.inspect() }
      }} className="pointer-events-auto nowheel nodrag nopan max-h-44 cursor-pointer overflow-auto rounded-lg p-3 hover:bg-muted focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-signal">
      {data.body}
    </div>
    <Handle type="source" position={sourcePosition!} className="invisible" />
  </div>
}
const nodeTypes = { route: RouteCard }

function Diagram({ steps, live }: { steps: Step[]; live: boolean }) {
  const mobile = useIsMobile()
  const columns = mobile ? 1 : 3
  const nodes: RouteNode[] = steps.map(({ id }, i) => {
    const row = Math.floor(i / columns)
    const col = i % columns
    const reverse = row % 2 === 1
    return {
      id, data: {}, type: 'route', style: { width: 260 },
      position: { x: (reverse ? columns - 1 - col : col) * 316, y: row * 216 },
      targetPosition: col === 0 ? Position.Top : reverse ? Position.Right : Position.Left,
      sourcePosition: col === columns - 1 ? Position.Bottom : reverse ? Position.Left : Position.Right,
    }
  })
  const edges = steps.slice(1).map((step, i) => {
    const visited = steps[i].visited && step.visited
    const color = visited ? 'var(--signal)' : 'var(--muted-foreground)'
    return {
      id: `${steps[i].id}-${step.id}`, source: steps[i].id, target: step.id,
      animated: live && visited && step.current, style: { stroke: color, strokeWidth: 2, strokeDasharray: visited ? undefined : '3 5' },
      markerEnd: { type: MarkerType.ArrowClosed, color },
    }
  })
  return <div role="list" aria-label="Observed routing path" className="min-w-0 overflow-hidden rounded-lg border bg-background motion-reduce:[&_.animated_path]:animate-none"
    style={{ height: Math.ceil(nodes.length / columns) * 216 + 56 }}>
    {/* Keep measurements inside React Flow; live card updates must not replace its layout nodes. */}
    <RouteSteps.Provider value={new Map(steps.map(step => [step.id, step]))}>
      <ReactFlow key={`${columns}:${nodes.map(node => node.id).join(',')}`} defaultNodes={nodes} edges={edges} nodeTypes={nodeTypes}
        nodesDraggable={false} nodesConnectable={false} elementsSelectable={false} zoomOnScroll={false} preventScrolling={false}
        fitView fitViewOptions={{ padding: 0.06, maxZoom: 1 }} minZoom={0.25}>
        <Background gap={20} color="var(--border)" />
        <Controls showInteractive={false} orientation="horizontal" />
      </ReactFlow>
    </RouteSteps.Provider>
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
    <PageHeader title="Live Routing" description="Select a step to inspect its request, response and recorded events. Choose a request to keep it selected while new requests arrive." />
    <RoutingFlow />
  </>
}

function RoutingFlow() {
  const [frozen,setFrozen]=useState<Trace[] | null>(null)
  const paused = frozen !== null
  const [pin,setPin]=useState('')
  const [inspecting, inspect] = useState<{request: string; step: string; evictions?: number} | null>(null)
  const session=useSession()
  const {data,error,loading,refresh}=usePolling(loadFlow,1500,false,session.expire,!paused)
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
  if (!loading && !error && !data) return <p role="alert" className="text-sm text-muted-foreground">Request traces are not available to this account.</p>
  const rows=frozen ?? (Array.isArray(data)?data:[])
  const followed = inspecting?.request || pin
  const r=followed?rows.find(v=>v.id===followed):rows.reduce<Trace | undefined>((latest, row) =>
    !latest || row.started > latest.started ? row : latest, undefined)
  const path = observedPath(r?.events ?? [])
  const initial = path.branches[0].selections[0]
  const active = r && !path.terminal && ['routing', 'running'].includes(r.status) ? path.stage : -1
  const duration = r?.finished != null && Number.isFinite(r.finished - r.started) && r.finished >= r.started
    ? `${Math.round((r.finished - r.started) * 1000)} ms` : undefined
  const steps=r?[
    ['Source',[r.machine,r.harness,r.source].filter(Boolean).join(' · ') || 'Unknown client',`Requested: ${r.requested}`],
    ['Decision',r.decisions.join(' → ') || initial?.route || r.route || (r.status==='routing'?'Deciding…':'No decision recorded'),r.decisions.length ? initial?.route || r.route : undefined],
    ['Worker / provider',[r.role,r.agent,initial ? initial.provider : r.provider].filter(Boolean).join(' · ') || 'Not selected',
      (initial ? initial.model : r.selected) && `Selected: ${initial ? initial.model : r.selected}`],
    ['Actual model',r.actual || (r.status==='running'?'Waiting for output':'Not reported'),[path.terminal?.status ?? r.status, duration].filter(Boolean).join(' · ')],
  ]:[]
  const cards: Step[] = steps.map(([label,value,detail],i) => {
    const current = active === i && !path.activeBranch
    const events = (r?.events ?? []).filter(e => e.kind === ['received','decision','selected','terminal'][i])
    return { id: String(i), title: label!, events, inspect: () => inspect({request:r!.id,step:String(i)}), current, visited: path.visited.has(i), body: <>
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
  // Execution indexes can refer to different branches after ring eviction.
  const expired = inspecting?.evictions !== undefined && inspecting.evictions !== (r?.event_evictions ?? 0)
  const step = expired ? undefined : cards.find(c => c.id === inspecting?.step)
  return <section aria-label="Routing flow" className="mb-4 grid min-w-0 grid-cols-1 gap-4 rounded-xl border bg-card p-4 text-sm">
    <div className="flex flex-wrap items-center gap-3">
      <h2 className="font-medium">Routing flow</h2>
      <span className="mr-auto text-muted-foreground">{error?'Disconnected':paused?'Paused':loading?'Connecting…':connected?'Live':'Polling · 1.5 s'}</span>
      <select aria-label="Follow request" className="h-9 min-w-0 max-w-full rounded-md border bg-background px-2 sm:max-w-80" value={pin} onChange={e=>setPin(e.target.value)}>
        <option value="">Follow latest</option>
        {pin&&!r&&<option value={pin}>Request expired</option>}
        {rows.map(v=><option key={v.id} value={v.id}>{new Date(v.started*1000).toLocaleTimeString()} · {v.harness||v.source||v.requested} · {v.status} · {v.id.slice(0,8)}</option>)}
      </select>
      <Button variant="outline" size="sm" disabled={loading} onClick={()=>setFrozen(paused?null:rows)}>{paused?'Resume':'Pause'}</Button>
    </div>
    {inspecting && (r && step ? <Inspector row={r} step={step} close={() => inspect(null)} /> :
      <Button variant="outline" onClick={() => inspect(null)}>Trace expired · Return to diagram</Button>)}
    {error&&<p role="alert">Refresh failed. Showing the last snapshot.</p>}
    {r?<><Diagram key={r.id} steps={cards} live={!paused && !error} />
    <div className="flex flex-wrap gap-3 text-xs text-muted-foreground"><span>Request {r.id.slice(0,8)} · {new Date(r.started*1000).toLocaleTimeString()}</span>
      {!r.events?.length&&r.attempts.length>0&&<details key={r.id} className="min-w-0 wrap-anywhere">
        <summary className="cursor-pointer">Attempts ({r.attempts.length})</summary>
        {r.attempts.map((a,i)=><p key={i}>{i+1}. {a.selected && a.selected!==a.model && `${a.selected} → `}{a.provider}/{a.model} · {a.status}</p>)}
      </details>}
    </div></>:<p className="text-muted-foreground">{pin?'Request no longer retained. Choose Follow latest.':loading?'Loading requests…':error?'Could not load requests. Retrying automatically.':'Waiting for requests. Send a request through Routewise to see its path.'}</p>}
  </section>
}
