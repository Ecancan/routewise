import { useEffect, useId, useRef, useState } from 'react'
import type { FormEvent } from 'react'
import { ApiError, call } from '@/api/client'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Textarea } from '@/components/ui/textarea'
import { Switch } from '@/components/ui/switch'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { notifySaveError, notifySaved } from '@/lib/save-feedback'

const path = '/api/factory/project-registry'
const initial = { project: '', repository: '', branch: 'main', connection: '', test_policy: '' }
type Project = typeof initial & { revision: number; base_sha: string; enabled: boolean; worker_configured: boolean; accounts: string[] }
type Registry = { projects: Project[]; connections: string[]; test_policies: string[]; github_app?: string | null }

export function FactoryRegistry() {
  const id = useId()
  const scope = useRef<AbortController>(null)
  const [registry, setRegistry] = useState<Registry>()
  const [load, setLoad] = useState(0)
  const [error, setError] = useState('')
  const [saving, setSaving] = useState(false)
  const [draft, setDraft] = useState<typeof initial>()
  const [custom, setCustom] = useState({ image: '', checks: '', seconds: '300', retry: '' })
  const [selected, setSelected] = useState('')
  const [access, setAccess] = useState({ enabled: false, accounts: '' })
  const project = registry?.projects.find(p => p.project === selected)

  useEffect(() => {
    const controller = new AbortController()
    scope.current = controller
    const begin = async () => {
      const params = new URLSearchParams(window.location.hash.split('?')[1])
      const code = params.get('code'), state = params.get('state')
      if (params.get('factory') === 'github' && code && state) {
        window.history.replaceState(window.history.state, '', '/dashboard#/orchestration?factory=github')
        setSaving(true)
        try {
          await call(`${path}/github/finish`, { code, state }, 'POST', controller.signal)
        } catch (e) {
          if (!controller.signal.aborted) setError(e instanceof ApiError ? e.message : 'GitHub setup did not complete. Start again.')
        } finally {
          if (!controller.signal.aborted) setSaving(false)
        }
      }
      return call<Registry>(path, undefined, 'GET', controller.signal)
    }
    // Do not consume a one-time GitHub code during React's discarded setup pass.
    const timer = window.setTimeout(() => void begin().then(data => {
      if (!Array.isArray(data?.projects) || !Array.isArray(data?.connections) || !Array.isArray(data?.test_policies)) throw new Error('Invalid registry')
      if (!controller.signal.aborted) setRegistry(data)
    }).catch(error => {
      if (!controller.signal.aborted) setError(error instanceof ApiError && error.status === 403
        ? 'Only dashboard administrators can manage projects' : 'Could not load projects. Reload to try again.')
    }), 0)
    return () => { window.clearTimeout(timer); controller.abort() }
  }, [load])

  async function connect() {
    if (saving) return
    setSaving(true)
    setError('')
    try {
      const { state, manifest } = await call<{ state: string; manifest: object }>(`${path}/github/start`, {})
      const form = document.createElement('form')
      form.method = 'POST'
      form.action = `https://github.com/settings/apps/new?state=${encodeURIComponent(state)}`
      const input = document.createElement('input')
      input.type = 'hidden'
      input.name = 'manifest'
      input.value = JSON.stringify(manifest)
      form.append(input)
      document.body.append(form)
      form.submit()
    } catch (e) {
      setSaving(false)
      setError(e instanceof ApiError ? e.message : 'Could not start GitHub setup.')
    }
  }

  function select(p: Project) {
    setSelected(p.project)
    setAccess({ enabled: p.enabled, accounts: p.accounts.join('\n') })
    setDraft(undefined)
  }

  async function save(event: FormEvent, register: boolean) {
    event.preventDefault()
    const signal = scope.current?.signal
    if (saving || !signal || signal.aborted || (register ? !draft : !project)) return
    setSaving(true)
    setError('')
    try {
      const saved = register
        ? await call<Project>(path, draft!.test_policy !== 'custom' ? draft : { ...draft, test_policy: '', custom_test_policy: {
            image: custom.image.trim(), checks: custom.checks.split(/\r?\n/), test_seconds: Number(custom.seconds),
            retry_codes: custom.retry.trim() ? custom.retry.split(',').map(v => Number(v.trim())) : [],
          } }, 'POST', signal)
        : await call<Project>(`${path}/${encodeURIComponent(project!.project)}`, {
          revision: project!.revision, enabled: access.enabled,
          accounts: access.accounts.split(/[\n,]/).map(v => v.trim()).filter(Boolean),
        }, 'PUT', signal)
      if (signal.aborted) return
      if (!saved || saved.project !== (register ? draft?.project : project?.project)
        || !Array.isArray(saved.accounts) || !Number.isSafeInteger(saved.revision)) throw new Error('Invalid acknowledgement')
      setRegistry(current => current && ({ ...current, projects: [...current.projects.filter(p => p.project !== saved.project), saved].sort((a, b) => a.project.localeCompare(b.project)) }))
      select(saved)
      notifySaved(register ? 'Repository verified and registered. Job admission is off.' : undefined)
    } catch (error) {
      if (!signal.aborted) {
        notifySaveError(error)
        if (error instanceof ApiError && error.status === 422) setError(register
          ? 'Verification failed. In GitHub, install the App on only selected repositories and add this repo. Check the exact repo name and branch, then retry.'
          : 'Admission was not enabled. Ask the worker operator to check the pinned revision, runner and publisher access.')
        if (error instanceof ApiError && [400, 409].includes(error.status)) setError(error.message)
      }
    } finally {
      if (!signal.aborted) setSaving(false)
    }
  }

  return <section aria-labelledby={`${id}-title`} className="space-y-4 rounded-lg border bg-card p-4 sm:p-5">
    <div className="flex flex-wrap items-start justify-between gap-4">
      <div className="space-y-1">
        <h2 id={`${id}-title`} className="font-medium">Project registry</h2>
        <p className="text-sm text-muted-foreground">Verify GitHub repositories and choose who can submit Factory jobs</p>
      </div>
      {registry && !draft && <Button type="button" variant="outline" disabled={saving} onClick={() => { setDraft({ ...initial, connection: registry.github_app ? 'routewise-github-app' : '', test_policy: registry.test_policies.length ? '' : 'custom' }); setError('') }}>Add repository</Button>}
    </div>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!registry ? (error ? <Button variant="outline" onClick={() => { setError(''); setLoad(load + 1) }}>Reload projects</Button>
      : <p role="status" className="text-sm text-muted-foreground">Loading projects…</p>) : <>
      <div className="flex flex-wrap items-start justify-between gap-3 border-b pb-4">
        <div className="min-w-0 space-y-1">
          <h3 className="text-sm font-medium">GitHub access</h3>
          <p className="text-sm text-muted-foreground">{registry.github_app
            ? 'Install the App on Only select repositories in GitHub. Routewise requests write access for code and pull requests on each repo you register.'
            : 'Sign in on GitHub to create a private App. Then install it on the repositories you want Factory to use.'}</p>
        </div>
        {registry.github_app
          ? <a className="text-sm font-medium underline underline-offset-4" href={`https://github.com/apps/${encodeURIComponent(registry.github_app)}/installations/new`}>Manage repositories on GitHub</a>
          : <Button type="button" variant="outline" disabled={saving} onClick={() => void connect()}>Connect GitHub</Button>}
      </div>
      {!registry.projects.length && !draft && <p className="text-sm text-muted-foreground">No registered repositories</p>}
      {registry.projects.length > 0 && !draft && <ul className="divide-y border-y">
        {registry.projects.map(p => <li key={p.project}>
          <Button type="button" variant={p.project === selected ? 'secondary' : 'ghost'} aria-pressed={p.project === selected} disabled={saving}
            className="h-auto w-full justify-between gap-3 whitespace-normal px-3 py-3 text-left" onClick={() => { select(p); setError('') }}>
            <span className="min-w-0 break-all">{p.repository}<span className="block text-xs font-normal text-muted-foreground">{p.project} · {p.branch}</span></span>
            <span className="shrink-0 text-xs font-normal text-muted-foreground">{p.enabled ? 'Accepting jobs' : p.worker_configured ? 'Admission off' : 'Worker setup needed'}</span>
          </Button>
        </li>)}
      </ul>}
      {draft ? <form className="space-y-4 border-t pt-4" onSubmit={event => void save(event, true)}>
        <div className="grid gap-4 sm:grid-cols-2">
          {([
            ['repository', 'GitHub repository', '[A-Za-z0-9\\-]{1,39}/[A-Za-z0-9_.\\-]{1,100}', 140],
            ['project', 'Stable project ID', '[a-z0-9][a-z0-9_\\-]{0,63}', 64],
            ['branch', 'Base branch', '[A-Za-z0-9][A-Za-z0-9_\\-]{0,79}', 80],
          ] as const).map(([field, label, pattern, maxLength]) => <div key={field} className="space-y-2">
            <Label htmlFor={`${id}-${field}`}>{label}</Label>
            <Input id={`${id}-${field}`} placeholder={field === 'repository' ? 'owner/repo' : undefined} required pattern={pattern} maxLength={maxLength} disabled={saving}
              value={draft[field]} onChange={event => setDraft({ ...draft, [field]: event.target.value })} />
          </div>)}
        </div>
        <div className="grid gap-4 sm:grid-cols-2">
          <div className="space-y-2">
          <Label htmlFor={`${id}-connection`}>GitHub connection</Label>
          <Select value={draft.connection} onValueChange={connection => setDraft({ ...draft, connection })} disabled={saving}>
            <SelectTrigger id={`${id}-connection`} className="w-full"><SelectValue placeholder="Connect GitHub first" /></SelectTrigger>
            <SelectContent>{registry.connections.map(connection => <SelectItem value={connection} key={connection}>{connection === 'routewise-github-app' ? 'GitHub App' : connection}</SelectItem>)}</SelectContent>
          </Select>
          </div>
          <div className="space-y-2">
            <Label htmlFor={`${id}-policy`}>Approved test policy</Label>
            <Select value={draft.test_policy} onValueChange={test_policy => setDraft({ ...draft, test_policy })} disabled={saving}>
              <SelectTrigger id={`${id}-policy`} className="w-full"><SelectValue placeholder="Select a test policy" /></SelectTrigger>
              <SelectContent>{registry.test_policies.map(policy => <SelectItem value={policy} key={policy}>{policy}</SelectItem>)}<SelectItem value="custom">Define a test policy</SelectItem></SelectContent>
            </Select>
          </div>
        </div>
        {draft.test_policy === 'custom' && <fieldset className="grid gap-4 sm:grid-cols-2">
          <legend className="mb-2 text-sm font-medium">Test policy</legend>
          <div className="space-y-2"><Label htmlFor={`${id}-image`}>Pinned Podman image ID</Label>
            <Input id={`${id}-image`} required pattern="[0-9a-f]{64}" maxLength={64} value={custom.image} disabled={saving} onChange={e => setCustom({ ...custom, image: e.target.value })} /></div>
          <div className="space-y-2"><Label htmlFor={`${id}-checks`}>Test command, one argument per line</Label>
            <Textarea id={`${id}-checks`} required placeholder={'/usr/bin/npm\ntest'} value={custom.checks} disabled={saving} onChange={e => setCustom({ ...custom, checks: e.target.value })} /></div>
          <div className="space-y-2"><Label htmlFor={`${id}-seconds`}>Timeout (seconds)</Label>
            <Input id={`${id}-seconds`} type="number" min="1" max="1800" required value={custom.seconds} disabled={saving} onChange={e => setCustom({ ...custom, seconds: e.target.value })} /></div>
          <div className="space-y-2"><Label htmlFor={`${id}-retry`}>Retryable exit codes (optional)</Label>
            <Input id={`${id}-retry`} placeholder="1, 42" value={custom.retry} disabled={saving} onChange={e => setCustom({ ...custom, retry: e.target.value })} /></div>
        </fieldset>}
        <p className="text-sm text-muted-foreground">Registration verifies the repository and branch. It does not enable submissions or automatic merging.</p>
        <div className="flex flex-wrap gap-2">
          <Button disabled={saving || !draft.connection || !draft.test_policy}>{saving ? 'Verifying…' : 'Verify and register'}</Button>
          <Button type="button" variant="ghost" disabled={saving} onClick={() => { setDraft(undefined); setError('') }}>Cancel</Button>
        </div>
      </form> : project && <form className="space-y-4" onSubmit={event => void save(event, false)}>
        <div className="flex flex-wrap gap-x-4 gap-y-1 text-sm text-muted-foreground">
          <p>Verified revision <code className="break-all">{project.base_sha}</code></p>
          <p>Connection <span className="break-all">{project.connection}</span> · Manual merge</p>
        </div>
        <div className="max-w-md space-y-2">
          <Label htmlFor={`${id}-accounts`}>Allowed dashboard accounts</Label>
          <Textarea id={`${id}-accounts`} aria-describedby={`${id}-access-help`} value={access.accounts} disabled={saving} onChange={event => setAccess({ ...access, accounts: event.target.value })} />
          <p id={`${id}-access-help`} className="text-sm text-muted-foreground">Enter one active account email per line. Grants apply to new submissions from that account and its Factory bearer.</p>
        </div>
        <div className="flex items-center gap-2">
          <Switch id={`${id}-admit`} disabled={saving || (!project.worker_configured && !access.enabled)} checked={access.enabled} onCheckedChange={enabled => setAccess({ ...access, enabled })} />
          <Label htmlFor={`${id}-admit`}>Accept jobs</Label>
        </div>
        <p className="text-sm text-muted-foreground">{project.worker_configured ? 'Enabling admission checks the pinned worker and the publisher’s read access. Pull requests still require manual merging.' : 'The worker operator must install a matching repository, revision and test policy before admission can be enabled.'}</p>
        <Button disabled={saving}>{saving ? 'Saving…' : 'Save access'}</Button>
      </form>}
    </>}
  </section>
}
