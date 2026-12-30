import { useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import { ApiError } from '@/api/client'
import { recordPath, orchestrationApi } from '@/api/orchestration'
import type { Agent, Event, Monitor, Run, RunNode, RunSummary } from '@/api/orchestration'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { useSession } from '@/state/session-context'
import type { Act } from '../OrchestrationPage'
import { help, ModelPair, panel, SectionTitle, selectClass, summary, wrap } from './Presentation'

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
        const next = await orchestrationApi.get<T>(path, controller.signal)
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
    <section className={panel}><SectionTitle title="Workflow runs">Select a run to compare the model requested for each task with the model that actually ran.</SectionTitle>
      <label className="grid max-w-lg gap-1 text-sm">Run<select className={selectClass} value={selected} disabled={!selected && !list.data?.length} onChange={e => select(e.target.value)}><option value="">Choose a run</option>{selected && !list.data?.some(r => r.id === selected) && <option value={selected}>{selected}</option>}{list.data?.map(r => <option value={r.id} key={r.id}>{r.status} · {r.id}</option>)}</select></label>
      {list.error && <p role="alert" className="wrap-anywhere text-sm text-destructive">Could not refresh runs: {list.error}</p>}
      {!list.data && !list.error && <p role="status" className={help}>Loading runs…</p>}
      {list.data?.length === 0 && !selected && <p className={help}>No saved runs. Start one from a saved orchestration.</p>}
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
  const providers = Object.entries(scheduler.providers)
  return <><p className="text-sm tabular-nums">{scheduler.queued} queued · {scheduler.active} active · {scheduler.active_children} active children</p>
    {providers.length ? <details className="border-t pt-2"><summary className={summary}>Provider counters · {providers.length}</summary>
      <div tabIndex={0} role="region" aria-label="Provider counters" className="overflow-auto focus-visible:outline-2 focus-visible:outline-ring"><table className="w-full text-left text-sm tabular-nums [&_td]:px-2 [&_th]:px-2"><thead><tr><th>Provider</th><th>Active</th><th>Requests (last minute)</th><th>Reserved</th><th>Cooldown</th></tr></thead><tbody>{providers.map(([id, p]) => <tr key={id} className="border-t"><td className="max-w-48 py-2 wrap-anywhere">{id}</td><td>{p.active}</td><td>{p.recent_requests}</td><td>{p.reserved_requests}</td><td>{p.cooldown_remaining_ms} ms</td></tr>)}</tbody></table></div>
    </details> : <p className={help}>No provider activity in this snapshot.</p>}
  </>
}

// One representative branch per node; the explicit prerequisite list preserves fan-in.
function RunDetail({ id, agents, events, act, busy }: { id: string; agents: Record<string, Agent>; events: Event[]; act: Act; busy: boolean }) {
  const path = recordPath('runs', id)
  const { data: run, error, refresh } = useLive<Run>(path, 1200, active)
  const [confirm, setConfirm] = useState(false)
  if (!run) return <section className={panel}>{error ? <><p role="alert">{error}</p><Button onClick={refresh}>Retry read</Button></> : <p role="status">Loading run…</p>}</section>
  const byEvent = new Map(events.map(r => [r.event_id, r]))
  const byNode = new Map(events.filter(r => r.orchestration_id === run.orchestration_id).map(r => [r.agent_id, r]))
  const nodes = Object.entries(run.nodes)
  const controlsDisabled = busy || run.status !== 'active' || !!error
  const control = (action: string, body: unknown) => void act(async signal => {
    await orchestrationApi.put<Run>(`${path}/${action}`, body, signal)
    if (!signal.aborted) { setConfirm(false); refresh() }
  }, 'Control accepted')
  function tree(parent?: string): ReactNode {
    const children = nodes.filter(([, n]) => n.dependencies[0] === parent)
    if (!children.length) return null
    return <ul className={parent ? 'ml-1 space-y-2 border-l pl-2 sm:ml-2 sm:pl-3' : 'space-y-2'}>{children.map(([nodeId, n]) => <li key={nodeId} className="min-w-0"><NodeView id={nodeId} node={n} event={byEvent.get(n.event_id ?? -1) ?? byNode.get(nodeId)} agents={agents} control={control} busy={controlsDisabled} />{tree(nodeId)}</li>)}</ul>
  }
  return <section className={panel} aria-label="Run details">
    <div className="flex flex-wrap items-start justify-between gap-2"><div className="min-w-0"><h2 className="font-semibold break-all">{run.request.workflow} · {run.status}</h2><p className="text-xs break-all text-muted-foreground">{run.id}</p></div>
      {run.status === 'active' && (confirm ? <div className="flex flex-wrap gap-2"><Button disabled={busy || !!error} variant="destructive" onClick={() => control('cancel', {})}>Confirm cancellation</Button><Button variant="outline" onClick={() => setConfirm(false)}>Keep running</Button></div> : <Button disabled={busy || !!error} variant="outline" onClick={() => setConfirm(true)}>Cancel run</Button>)}
    </div>
    {confirm && <p className="text-sm">Already dispatched calls can finish and incur usage.</p>}
    {error && <p role="alert">Stale snapshot: {error}</p>}
    <p className={help}>Each task appears once, under its first prerequisite. Open its details to see all prerequisites. Failed tasks are not retried automatically.</p>
    <details className="border-t pt-2 text-sm"><summary className={summary}>Run input and settings</summary>
      <p className={help}>Created {time(run.created_at)} · Finished {time(run.finished_at)} · {nodes.filter(([, n]) => n.status === 'queued').length} queued nodes · Parallelism {run.request.parallelism} · {run.request.subscription_only ? 'Subscription only' : 'Normal billing policy'}</p>
      <pre className="mt-2 whitespace-pre-wrap wrap-anywhere">{run.request.input}</pre>
    </details>
    {tree()}
    {run.result && <div><h3 className="font-medium">Leaf outputs</h3>{Object.entries(run.result).map(([node, text]) => <details key={node}><summary className={summary}>{node}</summary><pre className="whitespace-pre-wrap wrap-anywhere">{text}</pre></details>)}</div>}
    <Button size="sm" variant="outline" onClick={refresh}>Refresh run</Button>
  </section>
}

function NodeView({ id, node: n, event, agents, control, busy }: { id: string; node: RunNode; event?: Event; agents: Record<string, Agent>; control: (action: string, body: unknown) => void; busy: boolean }) {
  const [priority, setPriority] = useState<number>()
  const [assignment, setAssignment] = useState<string>()
  const actual = n.actual_model || (event?.provider && event.model ? `${event.provider}/${event.model}` : undefined)
  return <article className="mb-2 space-y-3 border-t py-3 text-sm wrap-anywhere" aria-label={`Node ${id}`}>
    <div className="space-y-1"><h3 className="font-medium">{id} <span className="text-subtle">· {n.status}</span></h3>
      <p className="text-subtle">{n.agent_id} · {n.role} · Rule v{n.rule_version}</p></div>
    <ModelPair assigned={n.requested_model} actual={actual} />
    <details><summary className={summary}>Task details</summary>
      <div className="space-y-2 text-subtle"><p>Prerequisites: {n.dependencies.join(', ') || 'None (root)'}</p>
        <p>Priority {n.priority}{n.depth != null && ` · Depth ${n.depth}`}</p>
        {n.selected_model && <p>Selected route: {n.provider ? `${n.provider}/` : ''}{n.selected_model}</p>}
        <p>Claimed {time(n.started_at)} · Dispatched {time(n.sent_at)} · Finished {time(n.finished_at)}</p>
        {n.sent_at != null && n.started_at != null && <p>Admission wait: {Math.max(0, n.sent_at - n.started_at)} s · Recorded retries: 0 (single attempt)</p>}
        {event && <p>{event.total_tokens ?? 'Unreported'} tokens · {money(event.cost_usd)} ({event.cost_basis}) · {event.latency_ms == null ? 'Unreported latency' : `${event.latency_ms} ms`}{event.error_class && ` · ${event.error_class}`}</p>}
      </div>
      <details><summary className={summary}>Pinned rule</summary><pre className="whitespace-pre-wrap wrap-anywhere">{n.rule}</pre></details>
    </details>
    {n.output && <details><summary className={summary}>Node output</summary><pre className="whitespace-pre-wrap wrap-anywhere">{n.output}</pre></details>}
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
    return <ul className={parent == null ? 'divide-y border-t' : 'mt-2 border-l pl-3 sm:pl-4'}>{group.map(r => <li key={r.event_id} className={`${wrap} space-y-2 py-3 text-sm`}>
      <p className="font-medium">{r.agent_id} <span className="font-normal text-subtle">· {r.status}{r.parent_event_id != null && ` · Child of event ${r.parent_event_id}`}</span></p>
      <ModelPair assigned={r.requested_model} actual={r.provider && r.model ? `${r.provider}/${r.model}` : undefined} />
      <details><summary className={summary}>Event {r.event_id} details</summary>
        <p>{r.role} · Rule v{r.rule_version} · Depth {r.depth} · Client {r.client_id}</p>
        <p>{time(r.ts)} · {r.total_tokens ?? 'Unreported'} tokens · {money(r.cost_usd)} ({r.cost_basis}) · {r.latency_ms == null ? 'Unreported latency' : `${r.latency_ms} ms`}{r.error_class && ` · ${r.error_class}`}</p>
        <p>Orchestration {r.orchestration_id} · Event {r.event_id}{r.parent_event_id != null && ` · Parent event ${r.parent_event_id}`}</p>
      </details>{branch(r.event_id)}
    </li>)}</ul>
  }
  return <section className={panel}><SectionTitle title="Recorded agent tree">This tree follows recorded parent event IDs, not the saved task order. It shows up to 200 events from your runs; older parents may be missing.</SectionTitle>{rows.length ? branch(null) : <p className={help}>No agent executions recorded. Start a saved orchestration to see its events here.</p>}</section>
}
