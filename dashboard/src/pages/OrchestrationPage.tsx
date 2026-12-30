import { Activity, useEffect, useRef, useState } from 'react'
import { ApiError } from '@/api/client'
import { orchestrationApi } from '@/api/orchestration'
import type { Options, Orchestration } from '@/api/orchestration'
import { Button } from '@/components/ui/button'
import { PageHeader } from '@/components/app/PageHeader'
import { notifySaved, notifySaveError } from '@/lib/save-feedback'
import { useSession } from '@/state/session-context'
import { AgentEditor, ClientEditor, GraphEditor, ModelEditor, SchedulerEditor } from './orchestration/Editors'
import { LiveRuns } from './orchestration/LiveRuns'

const views = ['Models', 'Agents', 'Clients', 'Workflows', 'Live runs', 'Scheduler'] as const

type Operation = (signal: AbortSignal) => Promise<void>
export type Act = (operation: Operation, success?: string) => Promise<void>

export function OrchestrationPage() {
  const { user } = useSession()
  if (!user || user.must_change_password) return <PageHeader title="Orchestration" description="Change your initial password to access Orchestration." />
  return <Workspace key={user.email} />
}

function Workspace() {
  const { expire } = useSession()
  const [view, setView] = useState<typeof views[number]>('Models')
  const [orchestration, setOrchestration] = useState<Orchestration>()
  const [options, setOptions] = useState<Options>()
  const [error, setError] = useState('')
  const [status, setStatus] = useState('')
  const [busy, setBusy] = useState(false)
  const [selectedRun, setSelectedRun] = useState('')
  const scope = useRef<AbortController>(null)
  const locked = useRef(false)
  const ready = useRef(false)
  async function load(signal: AbortSignal) {
    try {
      const [next, opts] = await Promise.all([orchestrationApi.get<Orchestration>('', signal), orchestrationApi.get<Options>('options', signal)])
      if (!signal.aborted) { ready.current = true; setOrchestration(next); setOptions(opts) }
    } catch (err) {
      if (signal.aborted) return
      // Drop locally initialized drafts as well as the stale snapshot.
      ready.current = false
      setOrchestration(undefined); setOptions(undefined)
      if (err instanceof ApiError && err.status === 401) throw err
      throw new Error(`Could not refresh Orchestration: ${err instanceof Error ? err.message : 'Request failed'}`, { cause: err })
    }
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
  const run = async (operation: Operation, success?: string) => {
    const signal = scope.current?.signal
    if (!signal || signal.aborted || locked.current) return
    locked.current = true
    setBusy(true); setError('')
    setStatus('')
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
  const act: Act = async (operation, success) => {
    if (ready.current) await run(operation, success)
  }
  const mutate = (write: Operation, description?: string, after?: () => void) => act(async signal => {
    try {
      await write(signal)
    } catch (err) {
      if (signal.aborted) return
      notifySaveError(err)
      if (err instanceof ApiError && err.status === 401) expire()
      return
    }
    if (signal.aborted) return
    notifySaved(description)
    await load(signal)
    if (!signal.aborted) after?.()
  })
  const save = (path: string, body: unknown, after?: () => void) =>
    mutate(async signal => { await orchestrationApi.put(path, body, signal) }, undefined, after)
  const remove = (path: string, after?: () => void) =>
    mutate(async signal => { await orchestrationApi.remove(path, signal) }, 'Removed or reset', after)
  const editor = { save, remove, busy }

  return <div className="min-w-0 space-y-4">
    <PageHeader title="Orchestration" description="Choose which models clients can request, assign agents to tasks, and see what actually ran." />
    {orchestration && options && <nav aria-label="Orchestration sections" className="flex flex-wrap gap-1 border-b pb-2">
      {views.map(name => <Button key={name} size="sm" className="h-10 sm:h-8" variant={view === name ? 'secondary' : 'ghost'} aria-pressed={view === name} disabled={busy} onClick={() => { setView(name); setError(''); setStatus('') }}>{name}</Button>)}
    </nav>}
    {error && <p role="alert" className="rounded-md border p-3 text-sm text-destructive">{error}</p>}
    {status && <p role="status" className="text-sm text-muted-foreground">{status}</p>}
    {!orchestration || !options ? (error || busy ? <Button disabled={busy} onClick={() => void run(load)}>Reload Orchestration</Button> : <div className="space-y-3 rounded-lg border bg-card p-4 sm:p-5"><p role="status" className="text-sm text-muted-foreground">Loading Orchestration…</p><div aria-hidden="true" className="h-9 max-w-md rounded-md bg-muted" /></div>) : <>
      {/* Keep editor drafts in memory while another section is visible. Live polling still unmounts. */}
      <Activity mode={view === 'Models' ? 'visible' : 'hidden'}><ModelEditor {...editor} orchestration={orchestration} options={options} /></Activity>
      <Activity mode={view === 'Agents' ? 'visible' : 'hidden'}><AgentEditor {...editor} orchestration={orchestration} models={options.models} /></Activity>
      <Activity mode={view === 'Clients' ? 'visible' : 'hidden'}><ClientEditor {...editor} orchestration={orchestration} /></Activity>
      <Activity mode={view === 'Workflows' ? 'visible' : 'hidden'}><GraphEditor {...editor} orchestration={orchestration} act={act} onRun={id => { setSelectedRun(id); setView('Live runs') }} /></Activity>

      {view === 'Live runs' && <LiveRuns agents={orchestration.agents} selected={selectedRun} select={setSelectedRun} act={act} busy={busy} />}
      <Activity mode={view === 'Scheduler' ? 'visible' : 'hidden'}><SchedulerEditor {...editor} value={orchestration.scheduler} administrator={options.administrator} /></Activity>
    </>}
  </div>
}
