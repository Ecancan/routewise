import { useEffect, useRef, useState } from 'react'
import { ApiError } from '@/api/client'
import { swarmApi } from '@/api/swarm'
import type { Options, Swarm } from '@/api/swarm'
import { Button } from '@/components/ui/button'
import { PageHeader } from '@/components/app/PageHeader'
import { useSession } from '@/state/session-context'
import { AgentEditor, ClientEditor, GraphEditor, ModelEditor, SchedulerEditor } from './swarm/Editors'
import { LiveRuns } from './swarm/LiveRuns'

const views = ['Models', 'Agents', 'Clients', 'Orchestrations', 'Live runs', 'Scheduler'] as const

type Operation = (signal: AbortSignal) => Promise<void>
export type Act = (operation: Operation, success?: string) => Promise<void>

export function SwarmPage() {
  const { user } = useSession()
  if (!user || user.must_change_password) return <PageHeader title="Swarm" description="Change your initial password to access Swarm." />
  return <Workspace key={user.email} />
}

function Workspace() {
  const { expire } = useSession()
  const [view, setView] = useState<typeof views[number]>('Models')
  const [swarm, setSwarm] = useState<Swarm>()
  const [options, setOptions] = useState<Options>()
  const [error, setError] = useState('')
  const [status, setStatus] = useState('')
  const [busy, setBusy] = useState(false)
  const [selectedRun, setSelectedRun] = useState('')
  const scope = useRef<AbortController>(null)
  const locked = useRef(false)
  async function load(signal: AbortSignal) {
    const [next, opts] = await Promise.all([swarmApi.get<Swarm>('', signal), swarmApi.get<Options>('options', signal)])
    if (!signal.aborted) { setSwarm(next); setOptions(opts) }
  }
  useEffect(() => {
    const controller = new AbortController()
    scope.current = controller
    void Promise.resolve().then(() => load(controller.signal)).catch(err => {
      if (controller.signal.aborted) return
      if (err instanceof ApiError && err.status === 401) expire()
      else setError(err.message)
    })
    return () => controller.abort()
  }, [expire])
  const act: Act = async (operation, success) => {
    const signal = scope.current?.signal
    if (!signal || signal.aborted || locked.current) return
    locked.current = true
    setBusy(true); setError(''); setStatus('')
    try {
      await operation(signal)
      if (!signal.aborted && success) setStatus(success)
    } catch (err) {
      if (signal.aborted) return
      if (err instanceof ApiError && err.status === 401) expire()
      else setError(err instanceof Error ? err.message : 'Request failed')
    } finally {
      locked.current = false
      if (!signal.aborted) setBusy(false)
    }
  }
  const save = (path: string, body: unknown, after?: () => void) => act(async signal => {
    await swarmApi.put(path, body, signal)
    await load(signal)
    if (!signal.aborted) after?.()
  }, 'Saved')
  const remove = (path: string, after?: () => void) => act(async signal => {
    await swarmApi.remove(path, signal)
    await load(signal)
    if (!signal.aborted) after?.()
  }, 'Removed or reset')
  const editor = { save, remove, busy }

  return <div className="min-w-0 space-y-4">
    <PageHeader title="Swarm" description="Manage model visibility, agent rules and orchestration. Track actual execution separately from configured assignments." />
    {swarm && options && <nav aria-label="Swarm sections" className="flex flex-wrap gap-2">
      {views.map(name => <Button key={name} size="sm" variant={view === name ? 'secondary' : 'ghost'} aria-pressed={view === name} disabled={busy} onClick={() => { setView(name); setError(''); setStatus('') }}>{name}</Button>)}
    </nav>}
    {error && <p role="alert" className="rounded-md border p-3 text-sm text-destructive">{error}</p>}
    {status && <p role="status" className="text-sm text-muted-foreground">{status}</p>}
    {!swarm || !options ? (error ? <Button disabled={busy} onClick={() => void act(load)}>Reload Swarm</Button> : <p role="status">Loading Swarm…</p>) : <>
      {view === 'Models' && <ModelEditor {...editor} swarm={swarm} options={options} />}
      {view === 'Agents' && <AgentEditor {...editor} swarm={swarm} models={options.models} />}
      {view === 'Clients' && <ClientEditor {...editor} swarm={swarm} />}
      {view === 'Orchestrations' && <GraphEditor {...editor} swarm={swarm} act={act} onRun={id => { setSelectedRun(id); setView('Live runs') }} />}
      {view === 'Live runs' && <LiveRuns agents={swarm.agents} selected={selectedRun} select={setSelectedRun} act={act} busy={busy} />}
      {view === 'Scheduler' && <SchedulerEditor {...editor} value={swarm.scheduler} administrator={options.administrator} />}
    </>}
  </div>
}
