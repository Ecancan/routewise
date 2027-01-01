import { useEffect, useId, useRef, useState } from 'react'
import type { FormEvent } from 'react'
import { ApiError } from '@/api/client'
import { listFactoryPolicies, saveFactoryPolicy } from '@/api/factory'
import type { FactoryPolicy, MergeMode } from '@/api/factory'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Textarea } from '@/components/ui/textarea'
import { notifySaved } from '@/lib/save-feedback'

const modes = {
  manual: { label: 'Manual', description: 'Factory leaves the pull request open for someone to merge.' },
  after_tests: {
    label: 'After tests and required checks',
    description: 'New jobs can merge only after Factory tests and the named GitHub checks pass and current project and GitHub policies allow it.',
  },
} satisfies Record<MergeMode, { label: string; description: string }>
const mergeModes = ['manual', 'after_tests'] as const

type ListState = { status: 'loading' } | { status: 'ready'; entries: FactoryPolicy[] }
  | { status: 'error'; message: string; retry: boolean }

const statusOf = (error: unknown) => error instanceof ApiError ? error.status : undefined
const accessMessage = (status: number) => status === 401
  ? 'Sign in as a dashboard administrator to manage Factory policies.'
  : 'Only dashboard administrators can manage Factory policies.'

export function FactoryPolicies() {
  const title = useId()
  const [list, setList] = useState<ListState>({ status: 'loading' })
  const [version, setVersion] = useState(0)
  const [selected, setSelected] = useState('')
  const [saving, setSaving] = useState(false)
  const scope = useRef<AbortController>(null)

  useEffect(() => {
    const controller = new AbortController()
    scope.current = controller
    void listFactoryPolicies(controller.signal).then(entries => {
      if (controller.signal.aborted) return
      setSelected(current => entries.some(entry => entry.project === current) ? current : (entries[0]?.project ?? ''))
      setList({ status: 'ready', entries })
    }).catch(error => {
      if (controller.signal.aborted) return
      const status = statusOf(error)
      if (status === 401 || status === 403) {
        setList({ status: 'error', message: accessMessage(status), retry: false })
      } else {
        setList({ status: 'error', message: 'Could not load Factory policies. Reload to try again.', retry: true })
      }
    })
    return () => controller.abort()
  }, [version])

  function reload() {
    scope.current?.abort()
    setList({ status: 'loading' })
    setVersion(current => current + 1)
  }

  function acknowledged(saved: FactoryPolicy) {
    setList(current => current.status === 'ready'
      ? { ...current, entries: current.entries.map(entry => entry.project === saved.project ? saved : entry) }
      : current)
  }

  function deny(status: number) {
    scope.current?.abort()
    setList({ status: 'error', message: accessMessage(status), retry: false })
  }

  return <section aria-labelledby={title} className="min-w-0 space-y-4">
    <header className="space-y-1">
      <h2 id={title} className="text-lg font-semibold">Factory policies</h2>
      <p className="max-w-prose text-sm text-muted-foreground">Choose how Factory handles pull requests for each registered project.</p>
    </header>
    {list.status === 'loading' && <div className="space-y-3 rounded-lg border bg-card p-4">
      <p role="status" className="text-sm text-muted-foreground">Loading registered projects…</p>
      <div aria-hidden="true" className="h-10 max-w-xs rounded-md bg-muted" />
    </div>}
    {list.status === 'error' && <div className="space-y-3 rounded-lg border bg-card p-4">
      <p role="alert" className="text-sm text-destructive">{list.message}</p>
      {list.retry && <Button variant="outline" onClick={reload}>Reload policies</Button>}
    </div>}
    {list.status === 'ready' && (list.entries.length === 0
      ? <p className="rounded-lg border bg-card p-4 text-sm text-muted-foreground">No projects are registered with Factory. Register a project on the server before setting its merge policy.</p>
      : <div className="grid min-w-0 gap-4 rounded-lg border bg-card p-4 lg:grid-cols-[minmax(0,1fr)_minmax(0,2fr)] lg:gap-6 sm:p-5">
        <div className="min-w-0 space-y-2 border-b pb-4 lg:border-b-0 lg:border-r lg:pb-0 lg:pr-4">
          <h3 className="text-sm font-medium">Registered projects</h3>
          <ul className="space-y-1">
            {list.entries.map(entry => <li key={entry.project}>
              <Button type="button" variant={selected === entry.project ? 'secondary' : 'ghost'} aria-pressed={selected === entry.project} disabled={saving}
                aria-label={entry.project} className="h-auto min-h-11 w-full flex-col items-start gap-0.5 px-3 py-2 text-left whitespace-normal"
                onClick={() => setSelected(entry.project)}>
                <span className="max-w-full wrap-anywhere">{entry.project}</span>
                <span className="text-xs font-normal text-muted-foreground">{modes[entry.merge_mode].label}</span>
              </Button>
            </li>)}
          </ul>
        </div>
        <div className="min-w-0">
          {list.entries.map(entry => <div key={entry.project} hidden={selected !== entry.project}>
            <PolicyEditor saved={entry} scope={scope} reload={reload} onSave={acknowledged} onDenied={deny} onSaving={setSaving} />
          </div>)}
        </div>
      </div>)}
  </section>
}

type SaveState = { status: 'idle' | 'saving' | 'saved' } | { status: 'error'; message: string; reload: boolean }

function PolicyEditor({ saved, scope, reload, onSave, onDenied, onSaving }: {
  saved: FactoryPolicy
  scope: { current: AbortController | null }
  reload: () => void
  onSave: (saved: FactoryPolicy) => void
  onDenied: (status: number) => void
  onSaving: (saving: boolean) => void
}) {
  const id = useId()
  const [mode, setMode] = useState(saved.merge_mode)
  const [checkText, setCheckText] = useState(saved.required_checks.join('\n'))
  const [state, setState] = useState<SaveState>({ status: 'idle' })
  const writing = useRef(false)
  const checks = checkText.split(/\r?\n/).map(check => check.trim()).filter(Boolean)
  const checkError = new Set(checks).size !== checks.length ? 'Enter each check name only once.'
    : checks.length > 32 ? 'Enter no more than 32 required checks.'
    : checks.some(check => new TextEncoder().encode(check).length > 200 || /\p{Cc}/u.test(check))
      ? 'Each check name must be at most 200 UTF-8 bytes and contain no control characters.'
      : mode === 'after_tests' && checks.length === 0 ? 'Enter at least one check for auto-merge.' : ''
  const changed = mode !== saved.merge_mode || checks.length !== saved.required_checks.length
    || checks.some((check, index) => check !== saved.required_checks[index])
  const reloadRequired = state.status === 'error' && state.reload
  const frozen = state.status === 'saving' || reloadRequired

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const signal = scope.current?.signal
    if (!signal || signal.aborted || writing.current || frozen || !changed || checkError) return
    writing.current = true
    onSaving(true)
    setState({ status: 'saving' })
    try {
      const next = await saveFactoryPolicy(saved.project, { merge_mode: mode, required_checks: checks, revision: saved.revision }, signal)
      if (signal.aborted) return
      onSave(next)
      setMode(next.merge_mode)
      setCheckText(next.required_checks.join('\n'))
      setState({ status: 'saved' })
      notifySaved('Factory policy updated')
    } catch (error) {
      if (signal.aborted) return
      const status = statusOf(error)
      if (status === 401 || status === 403) onDenied(status)
      else if (status === 409) setState({ status: 'error', reload: true,
        message: 'This policy changed since you loaded it. Reload policies before saving again. Reloading discards unsaved policy edits.' })
      else if (status === 400 || status === 422) setState({ status: 'error', reload: false,
        message: 'The server rejected this policy. Review the check names, then try again.' })
      else setState({ status: 'error', reload: true,
        message: 'Could not confirm the save. Reload policies to see what is saved before trying again. Reloading discards unsaved policy edits.' })
    } finally {
      writing.current = false
      if (!signal.aborted) onSaving(false)
    }
  }

  function markEdited() {
    if (state.status !== 'idle') setState({ status: 'idle' })
  }

  return <form aria-labelledby={`${id}-project`} onSubmit={submit} className="min-w-0 space-y-4">
    <div className="space-y-2 border-b pb-4">
      <h3 id={`${id}-project`} className="wrap-anywhere text-base font-semibold">{saved.project}</h3>
      <dl className="flex flex-wrap gap-x-6 gap-y-2 text-sm">
        <div className="min-w-0"><dt className="text-xs text-muted-foreground">Saved mode</dt><dd>{modes[saved.merge_mode].label}</dd></div>
        <div className="min-w-0"><dt className="text-xs text-muted-foreground">Saved revision</dt><dd className="wrap-anywhere tabular-nums">{saved.revision}</dd></div>
      </dl>
    </div>
    <fieldset disabled={frozen} className="min-w-0 space-y-2">
      <legend className="mb-2 text-sm font-medium">Merge mode</legend>
      {mergeModes.map(value => <label key={value} className="flex min-h-11 cursor-pointer items-start gap-3 rounded-md border px-3 py-2 has-checked:border-ring has-checked:bg-muted/60 has-disabled:cursor-default">
        <input type="radio" name={`${id}-mode`} checked={mode === value} aria-labelledby={`${id}-${value}`} aria-describedby={`${id}-${value}-description`}
          className="mt-1 size-4 shrink-0 accent-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
          onChange={() => { setMode(value); markEdited() }} />
        <span className="min-w-0 text-sm">
          <span id={`${id}-${value}`} className="block font-medium">{modes[value].label}</span>
          <span id={`${id}-${value}-description`} className="block max-w-prose text-muted-foreground">{modes[value].description}</span>
        </span>
      </label>)}
    </fieldset>
    <div className="space-y-2">
      <Label htmlFor={`${id}-checks`}>Required GitHub checks</Label>
      <p id={`${id}-check-help`} className="text-sm text-muted-foreground">Enter one exact GitHub check name per line. At least one is required for auto-merge.</p>
      <Textarea id={`${id}-checks`} rows={3} spellCheck={false} value={checkText} disabled={frozen}
        aria-invalid={Boolean(checkError)} aria-describedby={`${id}-check-help${checkError ? ` ${id}-check-error` : ''}`}
        onChange={event => { setCheckText(event.target.value); markEdited() }} />
      {checkError && <p id={`${id}-check-error`} className="text-sm text-destructive">{checkError}</p>}
    </div>
    <div className="space-y-3 border-t pt-4">
      <p className="max-w-prose text-sm text-muted-foreground">Saving Manual stops new auto-merges without a restart. Enabling auto-merge applies only to jobs started after you save.</p>
      {state.status === 'error' && <p role="alert" className="text-sm text-destructive">{state.message}</p>}
      <div className="flex flex-wrap items-center gap-3">
        {reloadRequired ? <Button type="button" variant="outline" onClick={reload}>Reload policies</Button>
          : <Button type="submit" className="h-11 w-full sm:w-auto" disabled={frozen || !changed || Boolean(checkError)}>
            {state.status === 'saving' ? 'Saving policy…' : 'Save policy'}
          </Button>}
        <p role="status" className="text-sm text-muted-foreground">{state.status === 'saving' ? 'Waiting for the server' : changed && !reloadRequired ? 'Unsaved changes' : ''}</p>
      </div>
    </div>
  </form>
}
