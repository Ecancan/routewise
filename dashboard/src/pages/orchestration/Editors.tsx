import { Activity, useId, useState } from 'react'
import { ApiError } from '@/api/client'
import { profiles, recordPath, roles, orchestrationApi } from '@/api/orchestration'
import type { Agent, Budget, Client, Graph, Options, Profiles, Provider, Role, Run, Scheduler, Start, Orchestration } from '@/api/orchestration'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import type { Act } from '../OrchestrationPage'
import { help, panel as box, SectionTitle, selectClass, summary, wrap } from './Presentation'
import { ProfileDialog } from './ProfileDialog'
import { ProfilePools } from './ProfilePools'

type Editor = { busy: boolean; save: (path: string, body: unknown, after?: () => void) => Promise<void>; remove: (path: string, after?: () => void) => Promise<void> }
const split = (s: string) => [...new Set(s.split(/\s+/).filter(Boolean))]
const idPattern = '[A-Za-z0-9_\\-]{1,64}'
const check = 'size-4 shrink-0 accent-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring'

function useRecordDrafts() {
  const [current, setCurrent] = useState('')
  const [visited, setVisited] = useState([''])
  const [newVersion, setNewVersion] = useState(0)
  function pick(id: string) {
    setVisited(ids => ids.includes(id) ? ids : [...ids, id])
    setCurrent(id)
  }
  function finish(id: string) {
    if (!current) setNewVersion(v => v + 1)
    if (!id) setVisited(ids => ids.filter(key => key !== current))
    pick(id)
  }
  return { current, visited, newVersion, pick, finish }
}

function Choices({ ids, chosen, onChange }: { ids: string[]; chosen: string[]; onChange: (next: string[]) => void }) {
  return ids.length ? <div className="flex flex-wrap gap-x-4 gap-y-1">{ids.map(id => <label key={id} className="flex min-h-8 min-w-0 items-center gap-2 text-sm"><input className={check} type="checkbox" checked={chosen.includes(id)} onChange={e => onChange(e.target.checked ? [...chosen, id] : chosen.filter(i => i !== id))} /><span className={wrap}>{id}</span></label>)}</div> : <p className={help}>No records to grant. Create one in the corresponding section first.</p>
}

function Picker({ ids, current, label, select, busy }: { ids: string[]; current: string; label: string; select: (v: string) => void; busy: boolean }) {
  return <fieldset disabled={busy} aria-label={`Choose ${label}`} className="flex min-w-0 flex-wrap gap-2 border-b pb-4"><Button type="button" size="sm" aria-pressed={!current} variant={!current ? 'secondary' : 'outline'} onClick={() => select('')}>New {label}</Button>{ids.map(id => <Button type="button" key={id} size="sm" aria-pressed={id === current} variant={id === current ? 'secondary' : 'outline'} className="h-auto min-h-8 max-w-full whitespace-normal wrap-anywhere text-left" onClick={() => select(id)}>{id}</Button>)}</fieldset>
}

function Remove({ label, action }: { label: string; action: () => void }) {
  const [confirm, setConfirm] = useState(false)
  return confirm ? <span className="inline-flex flex-wrap gap-2"><Button type="button" variant="destructive" onClick={() => { setConfirm(false); action() }}>Confirm {label.toLowerCase()}</Button><Button type="button" variant="outline" onClick={() => setConfirm(false)}>Keep</Button></span> : <Button type="button" variant="outline" onClick={() => setConfirm(true)}>{label}</Button>
}

export function ModelEditor(props: Editor & { orchestration: Orchestration; options: Options }) {
  const { orchestration, options, save, remove, busy } = props
  const [enabled, setEnabled] = useState(orchestration.catalog.enabled ?? true)
  const [restricted, setRestricted] = useState(orchestration.catalog.allow !== undefined)
  const [allow, setAllow] = useState((orchestration.catalog.allow ?? []).join('\n'))
  const [deny, setDeny] = useState((orchestration.catalog.deny ?? []).join('\n'))
  const [listsOpen, setListsOpen] = useState(restricted || !!deny)
  const [profileDraft, setProfileDraft] = useState<Profiles>()
  const auto = profileDraft ?? orchestration.profiles
  const [query, setQuery] = useState('')
  const aliases = [...new Set([...profiles, ...Object.keys(auto)])]
  const unsaved = JSON.stringify(auto) !== JSON.stringify(orchestration.profiles)
  const dialogProps = { orchestration, options, save, busy, unsaved }
  const modelIds = [...new Set([...options.models, ...split(allow), ...split(deny), ...Object.values(orchestration.agents).map(a => a.model)])].sort()
  const matching = [...new Set(['auto', ...aliases, ...modelIds])].filter(id => id.toLowerCase().includes(query.trim().toLowerCase()))
  return <div className="space-y-4">
    {!options.administrator && <p className="text-sm text-muted-foreground">Instance policy is read-only for this account.</p>}
    <form className={box} onSubmit={e => { e.preventDefault(); void save('catalog', { enabled, ...(restricted ? { allow: split(allow) } : {}), deny: split(deny) }) }}>
      <SectionTitle title="Direct catalog">Choose which direct model IDs eligible clients can discover and request. This does not grant billing access or bypass capability checks. Legacy Auto is separate.</SectionTitle>
      <fieldset className="space-y-3" disabled={!options.administrator || busy}>
        <label className="flex min-h-8 items-center gap-2 text-sm"><input className={check} type="checkbox" checked={enabled} onChange={e => setEnabled(e.target.checked)} /> Enable direct catalog</label>
        <details open={listsOpen} onToggle={e => setListsOpen(e.currentTarget.open)} className="border-t pt-2">
          <summary className={summary}>Visibility lists</summary>
          <div className="space-y-3 pb-2">
            <label className="flex min-h-8 items-center gap-2 text-sm"><input className={check} type="checkbox" checked={restricted} onChange={e => setRestricted(e.target.checked)} /> Use explicit allowlist</label>
            <p className={help}>Enter one model ID per line. An empty explicit allowlist hides all direct models; the denylist always takes precedence.</p>
            <div className="grid gap-3 lg:grid-cols-2">
              {restricted && <label className="grid min-w-0 gap-1 text-sm">Allowed model IDs<Textarea className="font-mono" value={allow} onChange={e => setAllow(e.target.value)} /></label>}
              <label className="grid min-w-0 gap-1 text-sm">Denied model IDs<Textarea className="font-mono" value={deny} onChange={e => setDeny(e.target.value)} /></label>
            </div>
          </div>
        </details>
        {options.administrator && <div className="flex flex-wrap gap-2"><Button>Save catalog</Button><Remove label="Reset catalog" action={() => void remove('catalog', () => { setEnabled(true); setRestricted(false); setAllow(''); setDeny('') })} /></div>}
      </fieldset>
    </form>
    <ProfilePools saved={orchestration.profiles} draft={auto} setDraft={setProfileDraft} options={options} busy={busy} save={save}
      resetControl={Object.keys(orchestration.profiles).length > 0 && <Remove label="Reset all profiles and pools" action={() => void remove('profiles', () => setProfileDraft(undefined))} />} />
    <section className={box}><div className="flex flex-wrap items-start justify-between gap-3"><SectionTitle title="Model assignments">Open a profile to see its saved pool. Agent assignments are separate.</SectionTitle>
        {options.administrator && <ProfileDialog {...dialogProps} />}</div>
      {unsaved && <p className={help}>Save or discard your Auto profile edits before opening the model picker.</p>}
      <label className="grid max-w-sm gap-1 text-sm">Filter models<Input type="search" value={query} onChange={e => setQuery(e.target.value)} /></label>
      {matching.length === 0 ? <p role="status" className={help}>No matching model IDs. Clear the filter to see all assignments.</p> : <div>
        <div aria-hidden="true" className="hidden gap-4 pb-2 text-sm font-medium text-subtle sm:grid sm:grid-cols-[minmax(0,2fr)_minmax(0,1fr)_minmax(0,2fr)]"><span>Model ID</span><span>Draft visibility</span><span>Assigned agents</span></div>
        <ul className="divide-y border-t text-sm" aria-label="Model assignments">{matching.map(id => {
        const assigned = Object.entries(orchestration.agents).filter(([, a]) => a.model === id)
        const policy = id === 'auto' ? 'Legacy Auto' : aliases.includes(id) ? auto[id]?.enabled ? 'Enabled in draft' : 'Disabled in draft' : id.includes('/') ? (!enabled || split(deny).includes(id) || (restricted && !split(allow).includes(id))) ? 'Hidden by draft' : 'Allowed by draft' : 'Unknown model type'
        return <li key={id} className="grid min-w-0 gap-1 py-3 sm:grid-cols-[minmax(0,2fr)_minmax(0,1fr)_minmax(0,2fr)] sm:gap-4"><div className="grid min-w-0 justify-items-start gap-2"><span className="font-mono wrap-anywhere">{id}</span>{aliases.includes(id) && <ProfileDialog {...dialogProps} id={id} />}</div><span className="text-subtle">{policy}</span><span className={wrap}>{assigned.map(([name, a]) => `${name} (${a.role})`).join(', ') || 'No assigned agents'}</span></li>
      })}</ul></div>}
    </section>
  </div>
}

export function AgentEditor(props: Editor & { orchestration: Orchestration; models: string[] }) {
  const { current, visited, newVersion, pick, finish } = useRecordDrafts()
  const ids = Object.keys(props.orchestration.agents)
  return <section className={box}><SectionTitle title="Agent assignments and rules">Pair a role and a model request with versioned instructions. {ids.length ? 'Select an agent to edit it, or start a new agent.' : 'Create an agent to assign it to an orchestration.'}</SectionTitle>
    <Picker label="agent" ids={ids} current={current} select={pick} busy={props.busy} />
    {visited.map(id => <Activity key={id || `:${newVersion}`} mode={current === id ? 'visible' : 'hidden'}><AgentForm {...props} current={id} agent={props.orchestration.agents[id]} select={finish} /></Activity>)}
  </section>
}

function AgentForm({ current, agent, select, models, orchestration, save, remove, busy }: Editor & { current: string; agent?: Agent; select: (id: string) => void; models: string[]; orchestration: Orchestration }) {
  const [id, setId] = useState(current)
  const [role, setRole] = useState<Role>(agent?.role ?? 'worker')
  const [model, setModel] = useState(agent?.model ?? 'auto')
  const [rule, setRule] = useState(agent?.rules.at(-1)?.content ?? '')
  const modelList = useId()
  const versions = agent?.rules ?? []
  return <form onSubmit={e => { e.preventDefault(); void save(recordPath('agents', current || id), { role, model, rule }, () => select(id)) }}>
    <fieldset disabled={busy} className="space-y-3">
      <label className="block text-sm">Agent ID<Input required pattern={idPattern} value={id} readOnly={!!current} onChange={e => setId(e.target.value)} /></label>
      <div className="grid gap-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,2fr)]">
        <label className="grid min-w-0 gap-1 text-sm">Role<select className={selectClass} value={role} onChange={e => setRole(e.target.value as Role)}>{roles.map(r => <option key={r}>{r}</option>)}</select></label>
        <label className="grid min-w-0 gap-1 text-sm">Assigned model<Input required list={modelList} value={model} onChange={e => setModel(e.target.value)} autoComplete="off" /></label>
      </div>
      <p className={help}>The role guides Auto routing. The assigned model is the request; check what actually ran in Live runs.</p>
      <datalist id={modelList}>{[...new Set(['auto', ...profiles, ...Object.keys(orchestration.profiles), ...models, ...(orchestration.catalog.allow ?? [])])].map(m => <option key={m} value={m} />)}</datalist>
      <label className="grid gap-1 text-sm">Rule text<Textarea rows={6} required value={rule} onChange={e => setRule(e.target.value)} /></label>
      <p className={help}>Providers receive these instructions. Do not include secrets. Saving changed text creates a new version without changing rules pinned to existing runs.</p>
      <div className="flex flex-wrap gap-2"><Button disabled={!rule.trim() || (!current && Object.hasOwn(orchestration.agents, id))}>Save agent</Button>{current && <Remove label="Delete agent" action={() => void remove(recordPath('agents', current), () => select(''))} />}</div>
      {versions.length > 0 && <details className="border-t pt-2"><summary className={summary}>Rule history · {versions.length} {versions.length === 1 ? 'version' : 'versions'}</summary>
        <p className={help}>Load an older version into the editor, then save it to make a new version.</p>
        {versions.slice().reverse().map(({ version, content }) => <details key={version} className="border-b pb-2 text-sm"><summary className={summary}>Version {version}{version === versions.at(-1)?.version && ' · Current'}</summary><pre className="mb-2 whitespace-pre-wrap wrap-anywhere">{content}</pre><Button type="button" variant="outline" size="sm" onClick={() => setRule(content)}>Use version {version} as draft</Button></details>)}
      </details>}
    </fieldset>
  </form>
}

export function ClientEditor(props: Editor & { orchestration: Orchestration }) {
  const { current, visited, newVersion, pick, finish } = useRecordDrafts()
  const ids = Object.keys(props.orchestration.clients)
  return <section className={box}><SectionTitle title="Registered clients">{ids.length ? 'Select a client to manage its grants.' : 'No registered clients yet. Use New client to add one.'} Credentials are provisioned separately; grants do not authorize panel runs.</SectionTitle>
    <Picker ids={ids} current={current} label="client" select={pick} busy={props.busy} />
    {visited.map(id => <Activity key={id || `:${newVersion}`} mode={current === id ? 'visible' : 'hidden'}><ClientForm {...props} current={id} client={props.orchestration.clients[id]} select={finish} /></Activity>)}
  </section>
}

function ClientForm({ current, client, orchestration, select, save, remove, busy }: Editor & { current: string; client?: Client; orchestration: Orchestration; select: (id: string) => void }) {
  const [id, setId] = useState(current)
  const [enabled, setEnabled] = useState(client?.enabled ?? false)
  const [agents, setAgents] = useState(client?.agents ?? [])
  const [graphs, setGraphs] = useState(client?.workflows ?? [])
  const [integration, setIntegration] = useState<NonNullable<Client['integration']> | ''>(client?.integration ?? '')
  const sync = integration === 'hermes' || integration === 'opencode'
  return <form onSubmit={e => { e.preventDefault(); void save(recordPath('clients', current || id), { enabled, agents, workflows: graphs, ...(integration && { integration }) }, () => select(id)) }}><fieldset className="space-y-3" disabled={busy}>
    <label className="block text-sm">Client ID<Input required pattern={idPattern} value={id} readOnly={!!current} onChange={e => setId(e.target.value)} /></label>
    <label className="block text-sm">Client integration<select className={selectClass} value={integration} onChange={e => setIntegration(e.target.value as typeof integration)}>
      <option value="">Generic Chat Completions</option><option value="hermes">Hermes</option><option value="opencode">OpenCode</option><option value="codex">Codex (MCP)</option><option value="claude">Claude Code (MCP)</option>
    </select></label>
    <details className="space-y-1 border-t pt-2 text-sm"><summary className={summary}>Client setup instructions</summary>
      <p>{sync ? 'Generate a fresh config fragment from the bearer catalog. Review it before merging into a client config.' : integration ? 'Use the repository stdio MCP example. Routewise is an explicit tool call, not the native model provider.' : 'Fetch the current bearer catalog, then send the exact model ID or auto.'}</p>
      <code className="break-all">node integrations/orchestration/client.mjs {sync ? `sync ${integration}` : integration ? 'mcp' : 'models'}</code>
      <p className={help}>Setup hint only. No credentials are stored, no sync runs from the browser, and this selection does not alter grants or routing.</p>
    </details>
    <label className="block text-sm"><input type="checkbox" checked={enabled} onChange={e => setEnabled(e.target.checked)} /> Client enabled</label>
    <fieldset><legend>Agent grants</legend><Choices ids={Object.keys(orchestration.agents)} chosen={agents} onChange={setAgents} /></fieldset>
    <fieldset><legend>Workflow grants</legend><Choices ids={Object.keys(orchestration.workflows)} chosen={graphs} onChange={setGraphs} /></fieldset>
    <div className="flex flex-wrap gap-2"><Button disabled={!current && Object.hasOwn(orchestration.clients, id)}>Save client</Button>{current && <Remove label="Delete client" action={() => void remove(recordPath('clients', current), () => select(''))} />}</div>
  </fieldset></form>
}

export function GraphEditor(props: Editor & { orchestration: Orchestration; act: Act; onRun: (id: string) => void }) {
  const { current, visited, newVersion, pick, finish } = useRecordDrafts()
  const ids = Object.keys(props.orchestration.workflows)
  return <div className="space-y-4"><section className={box}><SectionTitle title="Workflow definitions">Assign an agent to each task and set which tasks must finish first. {ids.length ? 'Save your changes before starting a run.' : 'Add a task to create your first workflow.'}</SectionTitle>
    <Picker ids={ids} current={current} label="orchestration" select={pick} busy={props.busy} />
    {visited.map(id => <Activity key={id || `:${newVersion}`} mode={current === id ? 'visible' : 'hidden'}><GraphForm {...props} current={id} graph={props.orchestration.workflows[id]} select={finish} /></Activity>)}
  </section>{visited.filter(id => id && Object.hasOwn(props.orchestration.workflows, id)).map(id => <Activity key={id} mode={current === id ? 'visible' : 'hidden'}><Launch id={id} act={props.act} onRun={props.onRun} busy={props.busy} /></Activity>)}</div>
}

function GraphForm({ current, graph, orchestration, select, save, remove, busy }: Editor & { current: string; graph?: Graph; orchestration: Orchestration; select: (id: string) => void }) {
  const [id, setId] = useState(current)
  const [nodes, setNodes] = useState(Object.entries(graph?.nodes ?? {}))
  const [edges, setEdges] = useState(graph?.edges ?? [])
  const agentIds = Object.keys(orchestration.agents)
  const nodeIds = nodes.map(([n]) => n)
  function rename(index: number, name: string) {
    const old = nodes[index][0]
    setNodes(nodes.map((x, i) => i === index ? [name, x[1]] : x))
    setEdges(edges.map(([a, b]) => [a === old ? name : a, b === old ? name : b]))
  }
  return <form onSubmit={e => { e.preventDefault(); void save(recordPath('workflows', current || id), { nodes: Object.fromEntries(nodes), edges }, () => select(id)) }}><fieldset className="space-y-3" disabled={busy}>
    <label className="block text-sm">Workflow ID<Input required pattern={idPattern} value={id} readOnly={!!current} onChange={e => setId(e.target.value)} /></label>
    <div className="space-y-1 border-t pt-3"><h3 className="text-sm font-medium">Tasks</h3><p className={help}>{!agentIds.length ? 'Create an agent in Agents before adding a task.' : 'Each node runs one task with its assigned agent.'}</p></div>
    {nodes.map(([node, a], i) => <div key={i} className="grid min-w-0 items-end gap-2 sm:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto]"><label className="grid min-w-0 gap-1 text-sm">Node ID<Input required pattern={idPattern} value={node} onChange={e => rename(i, e.target.value)} /></label>
      <label className="grid min-w-0 gap-1 text-sm">Assigned agent<select className={selectClass} value={a} onChange={e => setNodes(nodes.map((x, j) => j === i ? [x[0], e.target.value] : x))}>{agentIds.map(name => <option key={name}>{name}</option>)}</select></label>
      <Button type="button" variant="outline" onClick={() => { setNodes(nodes.filter((_, j) => j !== i)); setEdges(edges.filter(edge => !edge.includes(node))) }}>Remove node</Button></div>)}
    <Button type="button" variant="outline" disabled={!agentIds.length} onClick={() => { let n = nodes.length + 1; while (nodeIds.includes(`node-${n}`)) n++; setNodes([...nodes, [`node-${n}`, agentIds[0]]]) }}>Add node</Button>
    <div className="space-y-1 border-t pt-3"><h3 className="text-sm font-medium">Dependencies</h3><p className={help}>{nodes.length < 2 ? 'Add two tasks to set their order.' : 'The dependent task waits for its prerequisite. Without prerequisites, a task can start independently.'}</p></div>
    {edges.map(([a, b], i) => <div key={i} className="grid min-w-0 items-end gap-2 sm:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto]">
      {([a, b] as const).map((v, j) => <label key={j} className="grid min-w-0 gap-1 text-sm">{j === 0 ? 'Prerequisite' : 'Dependent'}<select required className={selectClass} value={v} onChange={e => setEdges(edges.map((x, k) => k === i ? (j === 0 ? [e.target.value, b] : [a, e.target.value]) : x))}>{[...new Set(nodeIds)].map(n => <option key={n}>{n}</option>)}</select></label>)}
      <Button type="button" variant="outline" onClick={() => setEdges(edges.filter((_, j) => j !== i))}>Remove dependency</Button>
    </div>)}
    <div><Button type="button" variant="outline" disabled={nodes.length < 2} onClick={() => setEdges([...edges, [nodeIds[0], nodeIds[1]]])}>Add dependency</Button></div>
    <div className="flex flex-wrap gap-2"><Button disabled={!nodes.length || new Set(nodeIds).size !== nodes.length || (!current && Object.hasOwn(orchestration.workflows, id))}>Save workflow</Button>{current && <Remove label="Delete workflow" action={() => void remove(recordPath('workflows', current), () => select(''))} />}</div>
  </fieldset></form>
}

function Launch({ id, act, onRun, busy }: { id: string; act: Act; onRun: (id: string) => void; busy: boolean }) {
  const [input, setInput] = useState('')
  const [parallelism, setParallelism] = useState(2)
  const [subscription, setSubscription] = useState(false)
  const [pending, setPending] = useState<{ id: string; body: Start }>()
  return <form className={box} onSubmit={e => {
    e.preventDefault()
    const request = pending ?? { id: crypto.randomUUID(), body: { workflow: id, input, parallelism, subscription_only: subscription } }
    void act(async signal => {
      setPending(request)
      try {
        const run = await orchestrationApi.put<Run>(recordPath('runs', request.id), request.body, signal)
        if (run?.id !== request.id) throw new Error('Run start could not be confirmed. Retry the same request or check the run.')
      } catch (err) {
        // Only an explicit pre-start rejection on the first attempt releases this ID.
        // A later rejection cannot rule out a start whose response was lost.
        if (!signal.aborted && !pending && err instanceof ApiError && err.hasErrorBody && [400, 403, 404, 413, 415, 429].includes(err.status)) {
          setPending(undefined)
        }
        throw err
      }
      if (!signal.aborted) { setPending(undefined); setInput(''); setParallelism(2); setSubscription(false); onRun(request.id) }
    }, 'Run accepted')
  }}><SectionTitle title="Run saved orchestration">Start uses the saved definition, not the draft above. Providers receive the run input and relevant rules; calls may incur costs. Follow the result in Live runs.</SectionTitle>
    <fieldset disabled={busy || !!pending} className="space-y-3">
      <label className="block text-sm">Run input<Textarea rows={4} required value={input} onChange={e => setInput(e.target.value)} /></label>
      <label className="block text-sm">Parallelism<Input type="number" min={1} max={8} required value={parallelism || ''} onChange={e => setParallelism(Number(e.target.value))} /></label>
      <label className="flex min-h-8 items-center gap-2 text-sm"><input className={check} type="checkbox" checked={subscription} onChange={e => setSubscription(e.target.checked)} /> Subscription only</label>
      <p className={help}>Parallelism caps simultaneous ready tasks. Subscription only excludes metered API routes.</p>
    </fieldset>
    <div className="flex flex-wrap gap-2"><Button disabled={busy || !input.trim() || !parallelism}>{pending ? 'Retry same start request' : 'Start run'}</Button>{pending && !busy && <Button type="button" variant="outline" onClick={() => onRun(pending.id)}>Check run before starting another</Button>}</div>
  </form>
}

const baseFields = [['max_concurrent', 'Maximum active', 8], ['root_reserve', 'Root slots reserved', 1], ['max_queue', 'Maximum queue length', 128], ['queue_timeout_ms', 'Queue timeout (ms)', 30000]] as const
const providerFields = [['max_concurrent', 'Maximum active', 4], ['requests_per_minute', 'Requests per minute', 60], ['cooldown_ms', 'Cooldown (ms)', 30000]] as const
const budgetFields = [['max_tokens', 'Maximum tokens'], ['max_cost_microusd', 'Maximum cost (µUSD)'], ['max_depth', 'Maximum depth']] as const
function OptionalNumber({ label, value, fallback, set }: { label: string; value?: number; fallback: number; set: (value: number | undefined) => void }) {
  return <label className="text-sm">{label}<Input type="number" min={0} max={Number.MAX_SAFE_INTEGER} step={1} placeholder={String(fallback)} value={value ?? ''} onChange={e => set(e.target.value === '' ? undefined : e.target.valueAsNumber)} /></label>
}

export function SchedulerEditor({ value, administrator, busy, save, remove }: Editor & { value: Scheduler; administrator: boolean }) {
  const [draft, setDraft] = useState(value)
  const [providerId, setProviderId] = useState('')
  const [providers, setProviders] = useState<Record<string, Provider>>(value.providers ?? {})
  return <form className={box} onSubmit={e => { e.preventDefault(); void save('scheduler', { ...draft, providers }) }}>
    <SectionTitle title="Admission, queue and budgets">{administrator ? 'Set how much work the router admits and how long it waits. Blank fields use defaults; saved changes apply after a router restart.' : 'Only the instance administrator can change these settings.'} Monetary limits are estimates, not provider billing caps.</SectionTitle>
    <fieldset className="space-y-4" disabled={!administrator || busy}>
      <div className="grid gap-3 sm:grid-cols-2">{baseFields.map(([key, label, fallback]) => <OptionalNumber key={key} label={label} fallback={fallback} value={draft[key]} set={v => setDraft({ ...draft, [key]: v })} />)}</div>
      {(['agent', 'orchestration'] as const).map(scope => <fieldset key={scope} className="rounded border p-3"><legend className="px-1 capitalize">{scope === 'orchestration' ? 'Orchestration' : 'Agent'} budget</legend><div className="grid gap-2 sm:grid-cols-3">{budgetFields.map(([key, label], i) => <OptionalNumber key={key} label={label} fallback={(scope === 'agent' ? [100000, 1000000, 8] : [1000000, 10000000, 8])[i]} value={draft[scope]?.[key]} set={v => setDraft({ ...draft, [scope]: { ...draft[scope] as Budget, [key]: v } })} />)}</div></fieldset>)}
      {Object.entries(providers).map(([id, provider]) => <fieldset key={id} className="min-w-0 space-y-2 rounded border p-3"><legend className="px-1 break-all">{id}</legend><div className="grid gap-2 sm:grid-cols-3">{providerFields.map(([key, label, fallback]) => <OptionalNumber key={key} label={label} fallback={fallback} value={provider[key]} set={v => setProviders({ ...providers, [id]: { ...provider, [key]: v } })} />)}</div><Button type="button" variant="outline" onClick={() => setProviders(Object.fromEntries(Object.entries(providers).filter(([p]) => p !== id)))}>Remove provider override</Button></fieldset>)}
      {administrator && <><div className="flex flex-wrap items-end gap-2"><label className="text-sm">Provider ID<Input value={providerId} onChange={e => setProviderId(e.target.value)} /></label><Button type="button" variant="outline" disabled={!providerId.trim() || Object.hasOwn(providers, providerId.trim())} onClick={() => { setProviders({ ...providers, [providerId.trim()]: {} }); setProviderId('') }}>Add provider override</Button></div>
      <div className="flex flex-wrap gap-2"><Button>Save scheduler</Button><Remove label="Reset scheduler" action={() => void remove('scheduler', () => { setDraft({}); setProviders({}) })} /></div></>}
    </fieldset>
  </form>
}
