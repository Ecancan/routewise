import { useState } from 'react'
import { ArrowRight, CornerDownRight } from 'lucide-react'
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
  return <li data-path="visited" aria-current={current ? 'step' : undefined}
    className={cn('relative min-w-0 rounded-md border p-2 text-xs', current ? 'border-signal bg-signal/10' : 'border-signal/40')}>
    <CornerDownRight aria-hidden className="absolute -left-5 top-1 size-4 text-signal" />
    <p className="font-medium">{fallback ? `Fallback ${index}` : 'Primary execution'}{current && <span className="ml-2 text-signal">Current</span>}</p>
    {fallback && <p className="mt-1 text-muted-foreground">{[target(fallback), fallback.route, fallback.reason].filter(Boolean).join(' · ')}</p>}
    {selections.map((selection, i) => (fallback || i > 0) && <p key={i} className="mt-1 text-muted-foreground">
      {[target(selection) && `Selected: ${target(selection)}`, selection.reason].filter(Boolean).join(' · ')}
    </p>)}
    {attempts.map(({ start, result }, i) => <p key={i} className={cn('mt-1', result?.status === 'error' ? 'text-destructive' : 'text-muted-foreground')}>
      {[target(start ?? result), result?.model && result.model !== start?.model && start?.model && `Reported: ${result.model}`, result?.status ?? start?.status].filter(Boolean).join(' · ')}
    </p>)}
  </li>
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
  const {data,error,loading}=usePolling(loadFlow,1500,false,session.expire,!paused)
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
  return <section aria-label="Routing flow" className="mb-4 grid min-w-0 grid-cols-1 gap-4 rounded-xl border bg-card p-4 text-sm">
    <div className="flex flex-wrap items-center gap-3">
      <h2 className="font-medium">Routing flow</h2>
      <span className="mr-auto text-muted-foreground">{error?'Disconnected':paused?'Paused':loading?'Connecting…':'Live · 1.5 s'}</span>
      <select aria-label="Follow request" className="h-9 min-w-0 max-w-full rounded-md border bg-background px-2 sm:max-w-80" value={pin} onChange={e=>setPin(e.target.value)}>
        <option value="">Follow latest</option>
        {pin&&!r&&<option value={pin}>Request expired</option>}
        {rows.map(v=><option key={v.id} value={v.id}>{new Date(v.started*1000).toLocaleTimeString()} · {v.harness||v.source||v.requested} · {v.status} · {v.id.slice(0,8)}</option>)}
      </select>
      <Button variant="outline" size="sm" disabled={loading} onClick={()=>setFrozen(paused?null:rows)}>{paused?'Resume':'Pause'}</Button>
    </div>
    {error&&<p role="alert">Refresh failed. Showing the last snapshot.</p>}
    {r?<><ol aria-label="Observed routing path" role="list" className="grid min-w-0 gap-6 lg:grid-cols-[1fr_1fr_minmax(0,1.6fr)_1fr] lg:gap-8">
      {steps.map(([label,value,detail],i)=>{
        const current = active === i && !path.activeBranch
        const visited = path.visited.has(i)
        return <li key={label} aria-current={current ? 'step' : undefined} data-path={visited ? 'visited' : undefined}
          className={cn('relative min-w-0 rounded-lg border bg-background p-3 wrap-anywhere', current ? 'border-signal bg-signal/10' : visited && 'border-signal/40')}>
        <div className="flex flex-wrap items-center gap-x-2 text-xs text-muted-foreground">
          {label}{current && <span className="font-medium text-signal">Current</span>}
        </div>
        <div className="my-1 font-medium">{value}</div>
        <div className={i===3&&['error','stopped'].includes(r.status)?'text-destructive':'text-muted-foreground'}>{detail}</div>
        {i === 1 && path.decisions.map((event, index) => {
          const label = target(event) || event.route
          const parts = [label && !value?.includes(label) ? label : undefined, event.reason].filter(Boolean)
          return parts.length > 0 && <p key={index} className="mt-1 text-xs text-muted-foreground">{parts.join(' · ')}</p>
        })}
        {i === 2 && <>
          {initial?.reason && <p className="mt-1 text-xs text-muted-foreground">{initial.reason}</p>}
          {path.branches.some(branch => branch.fallback || branch.attempts.length) && <ul aria-label="Execution branches" className="mt-3 grid min-w-0 gap-2 border-l border-signal/50 pl-4">
            {path.branches.map((branch, index) => (branch.fallback || branch.attempts.length > 0) &&
              <BranchNode key={index} branch={branch} index={index} current={active === 2 && path.activeBranch === branch} />)}
          </ul>}
        </>}
        {i<3&&<ArrowRight aria-hidden className={cn('absolute -bottom-5 left-4 size-4 rotate-90 lg:top-4 lg:-right-6 lg:left-auto lg:rotate-0',
          path.visited.has(i + 1) ? 'text-signal' : 'text-muted-foreground')}/>}
      </li>})}
    </ol>
    <div className="flex flex-wrap gap-3 text-xs text-muted-foreground"><span>Request {r.id.slice(0,8)} · {new Date(r.started*1000).toLocaleTimeString()}</span>
      {!r.events?.length&&r.attempts.length>0&&<details key={r.id} className="min-w-0 wrap-anywhere">
        <summary className="cursor-pointer">Attempts ({r.attempts.length})</summary>
        {r.attempts.map((a,i)=><p key={i}>{i+1}. {a.selected && a.selected!==a.model && `${a.selected} → `}{a.provider}/{a.model} · {a.status}</p>)}
      </details>}
    </div></>:<p className="text-muted-foreground">{pin?'Request no longer retained. Choose Follow latest.':loading?'Loading requests…':error?'Could not load requests. Retrying automatically.':'Waiting for requests. Send a request through Routewise to see its path.'}</p>}
  </section>
}
