import { Activity, useState } from 'react'
import { Button } from '@/components/ui/button'
import { PageHeader } from '@/components/app/PageHeader'
import { useSession } from '@/state/session-context'
import { AgentEditor, ClientEditor, GraphEditor, SchedulerEditor } from './orchestration/Editors'
import { useWorkspace } from './orchestration/useWorkspace'
import { LiveRuns } from './orchestration/LiveRuns'

const views = ['Agents', 'Clients', 'Workflows', 'Live runs', 'Scheduler'] as const


export function OrchestrationPage() {
  const { user } = useSession()
  if (!user || user.must_change_password) return <PageHeader title="Orchestration" description="Change your initial password to access Orchestration." />
  return <Workspace key={user.email} />
}

function Workspace() {
  const [view, setView] = useState<typeof views[number]>('Agents')
  const [selectedRun, setSelectedRun] = useState('')
  const { orchestration, options, error, setError, status, setStatus, busy, run, load, act, save, remove } = useWorkspace('Orchestration')
  const editor = { save, remove, busy }

  return <div className="min-w-0 space-y-4">
    <PageHeader title="Orchestration" description="Assign models to agents, manage workflows, and inspect what actually ran." />
    <a href="#/models" className="inline-block rounded-sm text-sm underline underline-offset-4">Manage profiles and pools in Models</a>
    {orchestration && options && <nav aria-label="Orchestration sections" className="flex flex-wrap gap-1 border-b pb-2">
      {views.map(name => <Button key={name} size="sm" className="h-10 sm:h-8" variant={view === name ? 'secondary' : 'ghost'} aria-pressed={view === name} disabled={busy} onClick={() => { setView(name); setError(''); setStatus('') }}>{name}</Button>)}
    </nav>}
    {error && <p role="alert" className="rounded-md border p-3 text-sm text-destructive">{error}</p>}
    {status && <p role="status" className="text-sm text-muted-foreground">{status}</p>}
    {!orchestration || !options ? (error || busy ? <Button disabled={busy} onClick={() => void run(load)}>Reload Orchestration</Button> : <div className="space-y-3 rounded-lg border bg-card p-4 sm:p-5"><p role="status" className="text-sm text-muted-foreground">Loading Orchestration…</p><div aria-hidden="true" className="h-9 max-w-md rounded-md bg-muted" /></div>) : <>
      {/* Keep editor drafts in memory while another section is visible. Live polling still unmounts. */}
      <Activity mode={view === 'Agents' ? 'visible' : 'hidden'}><AgentEditor {...editor} orchestration={orchestration} models={options.models} /></Activity>
      <Activity mode={view === 'Clients' ? 'visible' : 'hidden'}><ClientEditor {...editor} orchestration={orchestration} /></Activity>
      <Activity mode={view === 'Workflows' ? 'visible' : 'hidden'}><GraphEditor {...editor} orchestration={orchestration} act={act} onRun={id => { setSelectedRun(id); setView('Live runs') }} /></Activity>

      {view === 'Live runs' && <LiveRuns agents={orchestration.agents} selected={selectedRun} select={setSelectedRun} act={act} busy={busy} />}
      <Activity mode={view === 'Scheduler' ? 'visible' : 'hidden'}><SchedulerEditor {...editor} value={orchestration.scheduler} administrator={options.administrator} /></Activity>
    </>}
  </div>
}
