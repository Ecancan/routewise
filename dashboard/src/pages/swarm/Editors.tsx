import { useState } from 'react'
import { ApiError } from '@/api/client'
import { profiles, recordPath, roles, swarmApi } from '@/api/swarm'
import type { Agent, Budget, Client, Graph, Options, Provider, Role, Run, Scheduler, Start, Swarm } from '@/api/swarm'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import type { Act } from '../SwarmPage'

type Editor = { busy: boolean; save: (path: string, body: unknown, after?: () => void) => Promise<void>; remove: (path: string, after?: () => void) => Promise<void> }
const split = (s: string) => [...new Set(s.split(/\s+/).filter(Boolean))]
const selectClass = 'w-full rounded-md border bg-background px-3 py-2 text-sm'
const box = 'min-w-0 space-y-3 rounded-lg border bg-card p-4 sm:p-5'
const idPattern = '[A-Za-z0-9_\\-]{1,64}'

function Choices({ ids, chosen, onChange }: { ids: string[]; chosen: string[]; onChange: (next: string[]) => void }) {
  return ids.length ? <div className="flex flex-wrap gap-3">{ids.map(id => <label key={id} className="flex items-center gap-2 break-all text-sm"><input type="checkbox" checked={chosen.includes(id)} onChange={e => onChange(e.target.checked ? [...chosen, id] : chosen.filter(i => i !== id))} />{id}</label>)}</div> : <p className="text-sm text-muted-foreground">No records available.</p>
}

function Picker({ ids, current, label, select }: { ids: string[]; current: string; label: string; select: (v: string) => void }) {
  return <div className="flex flex-wrap gap-2"><Button type="button" size="sm" variant={!current ? 'secondary' : 'outline'} onClick={() => select('')}>New {label}</Button>{ids.map(id => <Button type="button" key={id} size="sm" variant={id === current ? 'secondary' : 'outline'} className="h-auto min-h-8 max-w-full whitespace-normal break-all" onClick={() => select(id)}>{id}</Button>)}</div>
}

function Remove({ label, action }: { label: string; action: () => void }) {
  const [confirm, setConfirm] = useState(false)
  return confirm ? <span className="inline-flex flex-wrap gap-2"><Button type="button" variant="destructive" onClick={() => { setConfirm(false); action() }}>Confirm {label.toLowerCase()}</Button><Button type="button" variant="outline" onClick={() => setConfirm(false)}>Keep</Button></span> : <Button type="button" variant="outline" onClick={() => setConfirm(true)}>{label}</Button>
}

export function ModelEditor(props: Editor & { swarm: Swarm; options: Options }) {
  const { swarm, options, save, remove, busy } = props
  const [enabled, setEnabled] = useState(swarm.catalog.enabled ?? true)
  const [restricted, setRestricted] = useState(swarm.catalog.allow !== undefined)
  const [allow, setAllow] = useState((swarm.catalog.allow ?? []).join('\n'))
  const [deny, setDeny] = useState((swarm.catalog.deny ?? []).join('\n'))
  const [auto, setAuto] = useState(swarm.profiles)
  const [query, setQuery] = useState('')
  const modelIds = [...new Set([...options.models, ...split(allow), ...split(deny), ...Object.values(swarm.agents).map(a => a.model)])].sort()
  return <div className="space-y-4">
    {!options.administrator && <p className="text-sm text-muted-foreground">Instance policy is read-only for this account.</p>}
    <form className={box} onSubmit={e => { e.preventDefault(); void save('catalog', { enabled, ...(restricted ? { allow: split(allow) } : {}), deny: split(deny) }) }}>
      <h2 className="font-semibold">Direct catalog</h2>
      <p className="text-sm text-muted-foreground">Visibility does not grant billing entitlement or bypass tool/modality checks. Legacy Auto remains available.</p>
      <fieldset className="space-y-3" disabled={!options.administrator || busy}>
        <label className="block text-sm"><input type="checkbox" checked={enabled} onChange={e => setEnabled(e.target.checked)} /> Enable direct catalog</label>
        <label className="block text-sm"><input type="checkbox" checked={restricted} onChange={e => setRestricted(e.target.checked)} /> Use explicit allowlist (empty means none)</label>
        {restricted && <label className="block text-sm">Allowed model IDs <Textarea value={allow} onChange={e => setAllow(e.target.value)} /></label>}
        <label className="block text-sm">Denied model IDs <Textarea value={deny} onChange={e => setDeny(e.target.value)} /></label>
        {options.administrator && <div className="flex flex-wrap gap-2"><Button>Save catalog</Button><Remove label="Reset catalog" action={() => void remove('catalog', () => { setEnabled(true); setRestricted(false); setAllow(''); setDeny('') })} /></div>}
      </fieldset>
    </form>
    <form className={box} onSubmit={e => { e.preventDefault(); void save('profiles', auto) }}><h2 className="font-semibold">Auto profiles</h2><fieldset disabled={!options.administrator || busy} className="space-y-3">
      <div className="flex flex-wrap gap-3">{profiles.map(id => <label className="text-sm" key={id}><input type="checkbox" checked={auto[id]?.enabled === true} onChange={e => setAuto({ ...auto, [id]: { enabled: e.target.checked } })} /> {id}</label>)}</div>
      {options.administrator && <div className="flex flex-wrap gap-2"><Button>Save profiles</Button><Remove label="Reset profiles" action={() => void remove('profiles', () => setAuto({}))} /></div>}
    </fieldset></form>
    <section className={box}><h2 className="font-semibold">Models → agents</h2><Input aria-label="Filter models" value={query} onChange={e => setQuery(e.target.value)} />
      <ul className="max-h-80 divide-y overflow-auto text-sm">{['auto', ...profiles, ...modelIds.filter(id => id.includes('/'))].filter(id => id.toLowerCase().includes(query.toLowerCase())).map(id => {
        const assigned = Object.entries(swarm.agents).filter(([, a]) => a.model === id)
        const policy = id === 'auto' ? 'Legacy Auto' : id.includes('/') ? (!enabled || split(deny).includes(id) || (restricted && !split(allow).includes(id)) ? 'Hidden by draft' : 'Allowed by draft; runtime eligibility varies') : auto[id]?.enabled ? 'Enabled in draft' : 'Disabled in draft'
        return <li key={id} className="grid gap-1 py-2 break-all sm:grid-cols-3"><span className="font-mono">{id}</span><span className="text-muted-foreground">{policy}</span><span>{assigned.map(([name, a]) => `${name} (${a.role})`).join(', ') || 'No assigned agents'}</span></li>
      })}</ul>
    </section>
  </div>
}

export function AgentEditor(props: Editor & { swarm: Swarm; models: string[] }) {
  const [current, setCurrent] = useState('')
  return <section className={box}><h2 className="font-semibold">Agents → models and rules</h2>
    <Picker label="agent" ids={Object.keys(props.swarm.agents)} current={current} select={setCurrent} />
    <AgentForm key={current} {...props} current={current} agent={props.swarm.agents[current]} select={setCurrent} />
  </section>
}

function AgentForm({ current, agent, select, models, swarm, save, remove, busy }: Editor & { current: string; agent?: Agent; select: (id: string) => void; models: string[]; swarm: Swarm }) {
  const [id, setId] = useState(current)
  const [role, setRole] = useState<Role>(agent?.role ?? 'worker')
  const [model, setModel] = useState(agent?.model ?? 'auto')
  const [rule, setRule] = useState(agent?.rules.at(-1)?.content ?? '')
  return <form onSubmit={e => { e.preventDefault(); void save(recordPath('agents', current || id), { role, model, rule }, () => select(id)) }}>
    <fieldset disabled={busy} className="space-y-3">
      <label className="block text-sm">Agent ID<Input required pattern={idPattern} value={id} readOnly={!!current} onChange={e => setId(e.target.value)} /></label>
      <label className="block text-sm">Role<select className={selectClass} value={role} onChange={e => setRole(e.target.value as Role)}>{roles.map(r => <option key={r}>{r}</option>)}</select></label>
      <label className="block text-sm">Requested model<Input required list="swarm-models" value={model} onChange={e => setModel(e.target.value)} autoComplete="off" /></label>
      <datalist id="swarm-models">{[...new Set(['auto', ...profiles, ...models, ...(swarm.catalog.allow ?? [])])].map(m => <option key={m} value={m} />)}</datalist>
      <label className="block text-sm">Rule text<Textarea rows={8} required value={rule} onChange={e => setRule(e.target.value)} /></label>
      <p className="text-sm text-muted-foreground">The selected provider receives this text. Do not include secrets. Saving different text appends a version.</p>
      <div className="flex flex-wrap gap-2"><Button disabled={!rule.trim() || (!current && Object.hasOwn(swarm.agents, id))}>Save agent</Button>{current && <Remove label="Delete agent" action={() => void remove(recordPath('agents', current), () => select(''))} />}</div>
      {(agent?.rules ?? []).slice().reverse().map(({ version, content }) => <details key={version} className="rounded border p-2 text-sm"><summary>Version {version}</summary><pre className="my-2 whitespace-pre-wrap break-all">{content}</pre><Button type="button" variant="outline" size="sm" onClick={() => setRule(content)}>Use version {version} as draft</Button></details>)}
    </fieldset>
  </form>
}

export function ClientEditor(props: Editor & { swarm: Swarm }) {
  const [current, setCurrent] = useState('')
  return <section className={box}><h2 className="font-semibold">Registered clients</h2><p className="text-sm text-muted-foreground">Grants are not credentials. Client bearer bindings are provisioned separately; orchestration grants do not let a client start panel runs.</p>
    <Picker ids={Object.keys(props.swarm.clients)} current={current} label="client" select={setCurrent} />
    <ClientForm key={current} {...props} current={current} client={props.swarm.clients[current]} select={setCurrent} />
  </section>
}

function ClientForm({ current, client, swarm, select, save, remove, busy }: Editor & { current: string; client?: Client; swarm: Swarm; select: (id: string) => void }) {
  const [id, setId] = useState(current)
  const [enabled, setEnabled] = useState(client?.enabled ?? false)
  const [agents, setAgents] = useState(client?.agents ?? [])
  const [graphs, setGraphs] = useState(client?.orchestrations ?? [])
  const [integration, setIntegration] = useState<NonNullable<Client['integration']> | ''>(client?.integration ?? '')
  const sync = integration === 'hermes' || integration === 'opencode'
  return <form onSubmit={e => { e.preventDefault(); void save(recordPath('clients', current || id), { enabled, agents, orchestrations: graphs, ...(integration && { integration }) }, () => select(id)) }}><fieldset className="space-y-3" disabled={busy}>
    <label className="block text-sm">Client ID<Input required pattern={idPattern} value={id} readOnly={!!current} onChange={e => setId(e.target.value)} /></label>
    <label className="block text-sm">Client integration<select className={selectClass} value={integration} onChange={e => setIntegration(e.target.value as typeof integration)}>
      <option value="">Generic Chat Completions</option><option value="hermes">Hermes</option><option value="opencode">OpenCode</option><option value="codex">Codex (MCP)</option><option value="claude">Claude Code (MCP)</option>
    </select></label>
    <div className="space-y-1 rounded border p-3 text-sm">
      <p>{sync ? 'Generate a fresh config fragment from the bearer catalog. Review it before merging into a client config.' : integration ? 'Use the repository stdio MCP example. Routewise is an explicit tool call, not the native model provider.' : 'Fetch the current bearer catalog, then send the exact model ID or auto.'}</p>
      <code className="break-all">node integrations/swarm/client.mjs {sync ? `sync ${integration}` : integration ? 'mcp' : 'models'}</code>
      <p className="text-muted-foreground">Setup hint only. No credentials are stored, no sync runs from the browser, and this selection does not alter grants or routing.</p>
    </div>
    <label className="block text-sm"><input type="checkbox" checked={enabled} onChange={e => setEnabled(e.target.checked)} /> Client enabled</label>
    <fieldset><legend>Agent grants</legend><Choices ids={Object.keys(swarm.agents)} chosen={agents} onChange={setAgents} /></fieldset>
    <fieldset><legend>Orchestration grants</legend><Choices ids={Object.keys(swarm.orchestrations)} chosen={graphs} onChange={setGraphs} /></fieldset>
    <div className="flex flex-wrap gap-2"><Button disabled={!current && Object.hasOwn(swarm.clients, id)}>Save client</Button>{current && <Remove label="Delete client" action={() => void remove(recordPath('clients', current), () => select(''))} />}</div>
  </fieldset></form>
}

export function GraphEditor(props: Editor & { swarm: Swarm; act: Act; onRun: (id: string) => void }) {
  const [current, setCurrent] = useState('')
  return <div className="space-y-4"><section className={box}><h2 className="font-semibold">Orchestration definitions</h2>
    <Picker ids={Object.keys(props.swarm.orchestrations)} current={current} label="orchestration" select={setCurrent} />
    <GraphForm key={current} {...props} current={current} graph={props.swarm.orchestrations[current]} select={setCurrent} />
  </section>{current && props.swarm.orchestrations[current] && <Launch key={current} id={current} act={props.act} onRun={props.onRun} busy={props.busy} />}</div>
}

function GraphForm({ current, graph, swarm, select, save, remove, busy }: Editor & { current: string; graph?: Graph; swarm: Swarm; select: (id: string) => void }) {
  const [id, setId] = useState(current)
  const [nodes, setNodes] = useState(Object.entries(graph?.nodes ?? {}))
  const [edges, setEdges] = useState(graph?.edges ?? [])
  const agentIds = Object.keys(swarm.agents)
  const nodeIds = nodes.map(([n]) => n)
  function rename(index: number, name: string) {
    const old = nodes[index][0]
    setNodes(nodes.map((x, i) => i === index ? [name, x[1]] : x))
    setEdges(edges.map(([a, b]) => [a === old ? name : a, b === old ? name : b]))
  }
  return <form onSubmit={e => { e.preventDefault(); void save(recordPath('orchestrations', current || id), { nodes: Object.fromEntries(nodes), edges }, () => select(id)) }}><fieldset className="space-y-3" disabled={busy}>
    <label className="block text-sm">Orchestration ID<Input required pattern={idPattern} value={id} readOnly={!!current} onChange={e => setId(e.target.value)} /></label>
    {!agentIds.length && <p className="text-sm text-muted-foreground">Create an agent before adding nodes.</p>}
    {nodes.map(([node, a], i) => <div key={i} className="grid items-end gap-2 sm:grid-cols-[1fr_1fr_auto]"><label className="text-sm">Node ID<Input required pattern={idPattern} value={node} onChange={e => rename(i, e.target.value)} /></label>
      <label className="text-sm">Assigned agent<select className={selectClass} value={a} onChange={e => setNodes(nodes.map((x, j) => j === i ? [x[0], e.target.value] : x))}>{agentIds.map(name => <option key={name}>{name}</option>)}</select></label>
      <Button type="button" variant="outline" onClick={() => { setNodes(nodes.filter((_, j) => j !== i)); setEdges(edges.filter(edge => !edge.includes(node))) }}>Remove node</Button></div>)}
    <Button type="button" variant="outline" disabled={!agentIds.length} onClick={() => { let n = nodes.length + 1; while (nodeIds.includes(`node-${n}`)) n++; setNodes([...nodes, [`node-${n}`, agentIds[0]]]) }}>Add node</Button>
    <h3 className="text-sm font-medium">Dependencies (prerequisite → dependent)</h3>
    {edges.map(([a, b], i) => <div key={i} className="grid items-end gap-2 sm:grid-cols-[1fr_1fr_auto]">
      {([a, b] as const).map((v, j) => <label key={j} className="text-sm">{j === 0 ? 'Prerequisite' : 'Dependent'}<select required className={selectClass} value={v} onChange={e => setEdges(edges.map((x, k) => k === i ? (j === 0 ? [e.target.value, b] : [a, e.target.value]) : x))}>{[...new Set(nodeIds)].map(n => <option key={n}>{n}</option>)}</select></label>)}
      <Button type="button" variant="outline" onClick={() => setEdges(edges.filter((_, j) => j !== i))}>Remove dependency</Button>
    </div>)}
    <div><Button type="button" variant="outline" disabled={nodes.length < 2} onClick={() => setEdges([...edges, [nodeIds[0], nodeIds[1]]])}>Add dependency</Button></div>
    <div className="flex flex-wrap gap-2"><Button disabled={!nodes.length || new Set(nodeIds).size !== nodes.length || (!current && Object.hasOwn(swarm.orchestrations, id))}>Save orchestration</Button>{current && <Remove label="Delete orchestration" action={() => void remove(recordPath('orchestrations', current), () => select(''))} />}</div>
  </fieldset></form>
}

function Launch({ id, act, onRun, busy }: { id: string; act: Act; onRun: (id: string) => void; busy: boolean }) {
  const [input, setInput] = useState('')
  const [parallelism, setParallelism] = useState(2)
  const [subscription, setSubscription] = useState(false)
  const [pending, setPending] = useState<{ id: string; body: Start }>()
  return <form className={box} onSubmit={e => {
    e.preventDefault()
    const request = pending ?? { id: crypto.randomUUID(), body: { orchestration: id, input, parallelism, subscription_only: subscription } }
    void act(async signal => {
      setPending(request)
      try {
        const run = await swarmApi.put<Run>(recordPath('runs', request.id), request.body, signal)
        if (run?.id !== request.id) throw new Error('Run start could not be confirmed. Retry the same request or check the run.')
      } catch (err) {
        // Only an explicit pre-start rejection on the first attempt releases this ID.
        // A later rejection cannot rule out a start whose response was lost.
        if (!signal.aborted && !pending && err instanceof ApiError && err.hasErrorBody && [400, 403, 404, 413, 415, 429].includes(err.status)) {
          setPending(undefined)
        }
        throw err
      }
      if (!signal.aborted) onRun(request.id)
    }, 'Run accepted')
  }}><h2 className="font-semibold">Run saved orchestration</h2>
    <p className="text-sm text-muted-foreground">Starts inference using the saved graph, not unsaved edits. Providers receive the task and relevant rule text; calls may incur costs.</p>
    <fieldset disabled={busy || !!pending} className="space-y-3">
      <label className="block text-sm">Run input<Textarea rows={4} required value={input} onChange={e => setInput(e.target.value)} /></label>
      <label className="block text-sm">Parallelism<Input type="number" min={1} max={8} required value={parallelism || ''} onChange={e => setParallelism(Number(e.target.value))} /></label>
      <label className="block text-sm"><input type="checkbox" checked={subscription} onChange={e => setSubscription(e.target.checked)} /> Subscription only</label>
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
    <h2 className="font-semibold">Admission, queue and budgets</h2>
    <p className="text-sm text-muted-foreground">{administrator ? 'Changes are persisted and apply after router restart. Blank fields use defaults.' : 'Only the instance administrator can change these settings.'} Monetary limits are router estimates, not provider billing caps.</p>
    <fieldset className="space-y-4" disabled={!administrator || busy}>
      <div className="grid gap-3 sm:grid-cols-2">{baseFields.map(([key, label, fallback]) => <OptionalNumber key={key} label={label} fallback={fallback} value={draft[key]} set={v => setDraft({ ...draft, [key]: v })} />)}</div>
      {(['agent', 'swarm'] as const).map(scope => <fieldset key={scope} className="rounded border p-3"><legend className="px-1 capitalize">{scope} budget</legend><div className="grid gap-2 sm:grid-cols-3">{budgetFields.map(([key, label], i) => <OptionalNumber key={key} label={label} fallback={(scope === 'agent' ? [100000, 1000000, 8] : [1000000, 10000000, 8])[i]} value={draft[scope]?.[key]} set={v => setDraft({ ...draft, [scope]: { ...draft[scope] as Budget, [key]: v } })} />)}</div></fieldset>)}
      {Object.entries(providers).map(([id, provider]) => <fieldset key={id} className="min-w-0 space-y-2 rounded border p-3"><legend className="px-1 break-all">{id}</legend><div className="grid gap-2 sm:grid-cols-3">{providerFields.map(([key, label, fallback]) => <OptionalNumber key={key} label={label} fallback={fallback} value={provider[key]} set={v => setProviders({ ...providers, [id]: { ...provider, [key]: v } })} />)}</div><Button type="button" variant="outline" onClick={() => setProviders(Object.fromEntries(Object.entries(providers).filter(([p]) => p !== id)))}>Remove provider override</Button></fieldset>)}
      {administrator && <><div className="flex flex-wrap items-end gap-2"><label className="text-sm">Provider ID<Input value={providerId} onChange={e => setProviderId(e.target.value)} /></label><Button type="button" variant="outline" disabled={!providerId.trim() || Object.hasOwn(providers, providerId.trim())} onClick={() => { setProviders({ ...providers, [providerId.trim()]: {} }); setProviderId('') }}>Add provider override</Button></div>
      <div className="flex flex-wrap gap-2"><Button>Save scheduler</Button><Remove label="Reset scheduler" action={() => void remove('scheduler', () => { setDraft({}); setProviders({}) })} /></div></>}
    </fieldset>
  </form>
}
