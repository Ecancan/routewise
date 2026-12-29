import { useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import { ApiError } from '@/api/client'
import { recordPath, swarmApi } from '@/api/swarm'
import type { Agent, Event, Monitor, Run, RunNode, RunSummary } from '@/api/swarm'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { useSession } from '@/state/session-context'
import type { Act } from '../SwarmPage'

const panel = 'min-w-0 space-y-3 rounded-lg border bg-card p-4 sm:p-5'
const selectClass = 'w-full rounded-md border bg-background px-3 py-2 text-sm'
const money = (v?: number | null) => v == null ? 'Unreported' : `$${v.toFixed(6)}`
const time = (v?: number | null) => v == null ? '—' : new Date(v * 1000).toLocaleString()

function useLive<T>(path: string, interval: number, shouldPoll?: (v: T) => boolean) {
  const { expire } = useSession()
  const [data, setData] = useState<T>()
  const [error, setError] = useState('')
  const [revision, setRevision] = useState(0)
  useEffect(() => {
    const controller = new AbortController()
    let timer: number | undefined
    async function refresh() {
      let again = true
      try {
        const next = await swarmApi.get<T>(path, controller.signal)
        if (controller.signal.aborted) return
        setData(next); setError('')
        again = shouldPoll?.(next) ?? true
      } catch (err) {
        if (controller.signal.aborted) return
        if (err instanceof ApiError && err.status === 401) { expire(); return }
        setError(err instanceof Error ? err.message : 'Request failed')
        if (err instanceof ApiError && [403, 404].includes(err.status)) again = false
      }
      if (again) timer = window.setTimeout(() => void refresh(), interval)
    }
    void refresh()
    return () => { controller.abort(); window.clearTimeout(timer) }
  }, [path, interval, revision, expire, shouldPoll])
  return { data, error, refresh: () => setRevision(v => v + 1) }
}

const active = (run: Run) => run.status === 'active'

export function LiveRuns({ agents, selected, select, act, busy }: { agents: Record<string, Agent>; selected: string; select: (id: string) => void; act: Act; busy: boolean }) {
  const list = useLive<RunSummary[]>('runs', 4000)
  const monitor = useLive<Monitor>('monitor', 3000)
  return <div className="space-y-4">
    <section className={panel}><h2 className="font-semibold">Orchestration runs</h2>
      <label className="block text-sm">Run<select className={selectClass} value={selected} onChange={e => select(e.target.value)}><option value="">Choose a run</option>{selected && !list.data?.some(r => r.id === selected) && <option value={selected}>{selected}</option>}{list.data?.map(r => <option value={r.id} key={r.id}>{r.status} · {r.id}</option>)}</select></label>
      {list.error && <p role="alert">{list.error}</p>}
      {list.data?.length === 0 && !selected && <p className="text-sm text-muted-foreground">No saved runs. Start one from a saved orchestration.</p>}
      <Button type="button" variant="outline" size="sm" onClick={() => { list.refresh(); monitor.refresh() }}>Refresh activity</Button>
    </section>
    {selected && <RunDetail key={selected} id={selected} agents={agents} events={monitor.data?.runs ?? []} act={act} busy={busy} />}
    <section className={panel}><h2 className="font-semibold">Scheduler live queue</h2>
      {monitor.error && <p role="alert">{monitor.error}</p>}
      {!monitor.data ? <p className="text-sm text-muted-foreground">{monitor.error ? 'No current snapshot.' : 'Loading scheduler snapshot…'}</p> : !monitor.data.scheduler ? <p className="text-sm text-muted-foreground">Instance-wide queue and rate counters are visible to the administrator only.</p> : <SchedulerStatus scheduler={monitor.data.scheduler} />}
    </section>
    {monitor.data && <EventForest rows={monitor.data.runs} />}
  </div>
}

function SchedulerStatus({ scheduler }: { scheduler: NonNullable<Monitor['scheduler']> }) {
  return <><p className="text-sm">{scheduler.queued} queued · {scheduler.active} active · {scheduler.active_children} active children</p>
    <div className="overflow-auto"><table className="w-full text-left text-sm"><thead><tr><th>Provider</th><th>Active</th><th>Requests (last minute)</th><th>Reserved</th><th>Cooldown</th></tr></thead><tbody>{Object.entries(scheduler.providers).map(([id, p]) => <tr key={id} className="border-t"><td className="py-2 pr-3">{id}</td><td>{p.active}</td><td>{p.recent_requests}</td><td>{p.reserved_requests}</td><td>{p.cooldown_remaining_ms} ms</td></tr>)}</tbody></table></div>
  </>
}

// One representative branch per node; the explicit prerequisite list preserves fan-in.
function RunDetail({ id, agents, events, act, busy }: { id: string; agents: Record<string, Agent>; events: Event[]; act: Act; busy: boolean }) {
  const path = recordPath('runs', id)
  const { data: run, error, refresh } = useLive<Run>(path, 1200, active)
  const [confirm, setConfirm] = useState(false)
  if (!run) return <section className={panel}>{error ? <><p role="alert">{error}</p><Button onClick={refresh}>Retry read</Button></> : <p role="status">Loading run…</p>}</section>
  const byEvent = new Map(events.map(r => [r.event_id, r]))
  const byNode = new Map(events.filter(r => r.swarm_id === run.swarm_id).map(r => [r.agent_id, r]))
  const nodes = Object.entries(run.nodes)
  const controlsDisabled = busy || run.status !== 'active' || !!error
  const control = (action: string, body: unknown) => void act(async signal => {
    await swarmApi.put<Run>(`${path}/${action}`, body, signal)
    if (!signal.aborted) { setConfirm(false); refresh() }
  }, 'Control accepted')
  function tree(parent?: string): ReactNode {
    const children = nodes.filter(([, n]) => n.dependencies[0] === parent)
    if (!children.length) return null
    return <ul className={parent ? 'ml-1 space-y-2 border-l pl-2 sm:ml-2 sm:pl-3' : 'space-y-2'}>{children.map(([nodeId, n]) => <li key={nodeId} className="min-w-0"><NodeView id={nodeId} node={n} event={byEvent.get(n.event_id ?? -1) ?? byNode.get(nodeId)} agents={agents} control={control} busy={controlsDisabled} />{tree(nodeId)}</li>)}</ul>
  }
  return <section className={panel} aria-label="Run details">
    <div className="flex flex-wrap items-start justify-between gap-2"><div className="min-w-0"><h2 className="font-semibold break-all">{run.request.orchestration} · {run.status}</h2><p className="text-xs break-all text-muted-foreground">{run.id}</p></div>
      {run.status === 'active' && (confirm ? <div className="flex flex-wrap gap-2"><Button disabled={busy || !!error} variant="destructive" onClick={() => control('cancel', {})}>Confirm cancellation</Button><Button variant="outline" onClick={() => setConfirm(false)}>Keep running</Button></div> : <Button disabled={busy || !!error} variant="outline" onClick={() => setConfirm(true)}>Cancel run</Button>)}
    </div>
    {confirm && <p className="text-sm">Already dispatched calls can finish and incur usage.</p>}
    {error && <p role="alert">Stale snapshot: {error}</p>}
    <p className="text-sm text-muted-foreground">Created {time(run.created_at)} · Finished {time(run.finished_at)} · {nodes.filter(([, n]) => n.status === 'queued').length} queued nodes · Parallelism {run.request.parallelism} · {run.request.subscription_only ? 'Subscription only' : 'Normal billing policy'}</p>
    <p className="text-sm text-muted-foreground">Each node appears once; all prerequisites are listed on the node. No automatic retries. Confirm upstream effects before starting again.</p>
    <details className="text-sm"><summary>Run input</summary><pre className="whitespace-pre-wrap break-all">{run.request.input}</pre></details>
    {tree()}
    {run.result && <div><h3 className="font-medium">Leaf outputs</h3>{Object.entries(run.result).map(([node, text]) => <details key={node}><summary className="break-all">{node}</summary><pre className="whitespace-pre-wrap break-all">{text}</pre></details>)}</div>}
    <Button size="sm" variant="outline" onClick={refresh}>Refresh run</Button>
  </section>
}

function NodeView({ id, node: n, event, agents, control, busy }: { id: string; node: RunNode; event?: Event; agents: Record<string, Agent>; control: (action: string, body: unknown) => void; busy: boolean }) {
  const [priority, setPriority] = useState<number>()
  const [assignment, setAssignment] = useState<string>()
  return <article className="mb-2 space-y-2 rounded border p-2 text-sm break-all sm:p-3" aria-label={`Node ${id}`}>
    <h3 className="font-medium">{id} · {n.status}</h3>
    <p>Agent {n.agent_id} · {n.role} · Rule v{n.rule_version} · Priority {n.priority}{n.depth != null && ` · Depth ${n.depth}`}</p>
    <p>Prerequisites: {n.dependencies.join(', ') || 'None (root)'}</p>
    <p>Requested: <span className="font-mono">{n.requested_model}</span> · Actual: <span className="font-mono">{n.actual_model || (event ? `${event.provider}/${event.model}` : 'Not recorded')}</span>{!n.actual_model && !event && n.selected_model && ` · Selected: ${n.provider}/${n.selected_model}`}</p>
    <p>Claimed {time(n.started_at)} · Dispatched {time(n.sent_at)} · Finished {time(n.finished_at)}</p>
    {n.sent_at != null && n.started_at != null && <p>Admission wait: {Math.max(0, n.sent_at - n.started_at)} s · Recorded retries: 0 (single attempt)</p>}
    {event && <p>{event.total_tokens ?? 'Unreported'} tokens · {money(event.cost_usd)} ({event.cost_basis}) · {event.latency_ms == null ? 'Unreported latency' : `${event.latency_ms} ms`}{event.error_class && ` · ${event.error_class}`}</p>}
    <details><summary>Pinned rule</summary><pre className="whitespace-pre-wrap break-all">{n.rule}</pre></details>
    {n.output && <details><summary>Node output</summary><pre className="whitespace-pre-wrap break-all">{n.output}</pre></details>}
    {n.status === 'queued' && <div className="grid gap-2 sm:grid-cols-2">
      <form className="space-y-1" onSubmit={e => { e.preventDefault(); control('priority', { node: id, priority: priority ?? n.priority }) }}><label className="block">Priority for {id}<Input disabled={busy} type="number" min={0} max={100} step={1} required value={priority ?? n.priority} onChange={e => setPriority(e.target.value === '' ? undefined : e.target.valueAsNumber)} /></label><Button size="sm" disabled={busy || priority == null || priority === n.priority}>Set priority</Button></form>
      <form className="space-y-1" onSubmit={e => { e.preventDefault(); control('reassign', { node: id, agent_id: assignment }) }}><label className="block">Agent for {id}<select className={selectClass} disabled={busy} value={assignment ?? n.agent_id} onChange={e => setAssignment(e.target.value)}>{[...new Set([n.agent_id, ...Object.keys(agents)])].map(a => <option key={a}>{a}</option>)}</select></label><Button size="sm" disabled={busy || !assignment || assignment === n.agent_id}>Reassign</Button></form>
    </div>}
  </article>
}

function EventForest({ rows }: { rows: Event[] }) {
  const ids = new Set(rows.map(r => r.event_id))
  const parents = new Map<number | null, Event[]>()
  for (const r of rows) {
    const parent = r.parent_event_id != null && ids.has(r.parent_event_id) && r.parent_event_id < r.event_id ? r.parent_event_id : null
    parents.set(parent, [...(parents.get(parent) ?? []), r])
  }
  function branch(parent: number | null): ReactNode {
    const group = parents.get(parent)
    if (!group) return null
    return <ul className={parent == null ? 'divide-y' : 'border-l pl-2'}>{group.map(r => <li key={r.event_id} className="min-w-0 py-2 text-sm break-all">
      <details><summary>{r.agent_id} · {r.provider}/{r.model} · {r.status}</summary>
        <p>Requested: {r.requested_model ?? 'Not recorded'} · {r.role} · Rule v{r.rule_version} · Depth {r.depth} · Client {r.client_id}</p>
        <p>{time(r.ts)} · {r.total_tokens ?? 'Unreported'} tokens · {money(r.cost_usd)} ({r.cost_basis}) · {r.latency_ms == null ? 'Unreported latency' : `${r.latency_ms} ms`}{r.error_class && ` · ${r.error_class}`}</p>
        <p>Swarm {r.swarm_id} · Event {r.event_id}{r.parent_event_id != null && ` · Parent event ${r.parent_event_id}`}</p>
      </details>{branch(r.event_id)}
    </li>)}</ul>
  }
  return <section className={panel}><h2 className="font-semibold">Recorded agent tree</h2><p className="text-sm text-muted-foreground">Latest 200 owned inference events. Ancestors outside this window are not shown.</p>{rows.length ? branch(null) : <p className="text-sm">No recorded agent executions.</p>}</section>
}
