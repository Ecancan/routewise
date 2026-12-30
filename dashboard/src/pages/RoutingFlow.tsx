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

type FlowEvent = {
  kind: string; at: number; provider?: string; model?: string; status?: string; route?: string; reason?: string
}
type Trace = {
  id: string; started: number; finished?: number | null; status: string; requested: string
  harness?: string; machine?: string; agent?: string; source?: string; role?: string
  route?: string; decisions: string[]; provider?: string; selected?: string; actual?: string
  attempts: {provider: string; selected?: string; model: string; status: string}[]
  events?: FlowEvent[]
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
type Step = { id: string; current: boolean; visited: boolean; body: React.ReactNode }
type RouteNode = Node<Record<string, never>, 'route'>
const RouteSteps = createContext(new Map<string, Step>())

function RouteCard({ id, targetPosition, sourcePosition }: NodeProps<RouteNode>) {
  const data = useContext(RouteSteps).get(id)!
  return <div role="listitem" aria-current={data.current ? 'step' : undefined} data-path={data.visited ? 'visited' : undefined}
    className={cn('rounded-lg border bg-card text-sm wrap-anywhere', data.current ? 'border-signal ring-2 ring-signal/40' : data.visited && 'border-muted-foreground/60')}>
    <Handle type="target" position={targetPosition!} className="invisible" />
    <div className="nowheel nodrag max-h-44 overflow-auto p-3">{data.body}</div>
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
    <PageHeader title="Live Routing" description="Watch a request move through Routewise. Choose a request to keep it selected while new requests arrive." />
    <RoutingFlow />
  </>
}

function RoutingFlow() {
  const [frozen,setFrozen]=useState<Trace[] | null>(null)
  const paused = frozen !== null
  const [pin,setPin]=useState('')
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
  const r=pin?rows.find(v=>v.id===pin):rows.reduce<Trace | undefined>((latest, row) =>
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
    return { id: String(i), current, visited: path.visited.has(i), body: <>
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
      body: <BranchNode branch={branch} index={index} current={current} /> })
  })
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
