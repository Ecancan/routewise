import { useEffect, useRef, useState } from 'react'
import { call } from '@/api/client'
import { ApiError } from '@/api/types'
import { PageHeader } from '@/components/app/PageHeader'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { AlertDialog, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Checkbox } from '@/components/ui/checkbox'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { notifySaved, notifySaveError } from '@/lib/save-feedback'
import { ClientSetup } from './ClientSetup'
import { CLIENT_TARGETS, selectClass, type ClientKind } from './client-targets'
import { ClientEditor } from './orchestration/Editors'
import { useWorkspace } from './orchestration/useWorkspace'

type Access = string[] | null
type Scope = 'shared' | 'client'
type Permissions = { models: Access; agents: string[]; workflows: string[] }
type Client = Permissions & { id: string; kind: ClientKind; label: string; revoked: boolean; scope: Scope; requests: number; tokens: number | null; last_used: string | null }
type ClientList = { clients: Client[]; models: string[]; agents: string[]; workflows: string[] }
type Change = ({ action: 'create'; kind: ClientKind; label: string; scope: Scope; id?: string } & Permissions)
  | ({ action: 'update'; id: string } & Permissions)
  | { action: 'rotate' | 'revoke' | 'test'; id: string }
type ChangeResult = { ok: true; token?: string; models?: string[] }
type Overlay = { type: 'create' } | { type: 'edit'; client: Client }
  | { type: 'rotate' | 'revoke'; client: Client }
  | { type: 'token'; value: string }
  | { type: 'preview'; models: string[] }

type Load = 'loading' | 'ready' | 'error' | 'saved-without-refresh'

function accessLabel(models: Access) {
  if (models === null) return 'Inherit router access'
  return models.length ? `${models.length} selected` : 'Deny all models'
}

export function ApiKeysPage() {
  const [kind, setKind] = useState<ClientKind>('openidea')
  const [data, setData] = useState<ClientList>()
  const [load, setLoad] = useState<Load>('loading')
  const [busy, setBusy] = useState(false)
  const [overlay, setOverlay] = useState<Overlay>()
  const [previewError, setPreviewError] = useState('')
  const [copyStatus, setCopyStatus] = useState('')
  const [legacyOpened, setLegacyOpened] = useState(false)
  const inFlight = useRef(false)
  const lifetime = useRef<AbortController | null>(null)

  async function refresh(signal: AbortSignal, acknowledged = false) {
    try {
      const list = await call<ClientList>('/api/clients', undefined, 'GET', signal)
      if (!signal.aborted) { setData(list); setLoad('ready') }
    } catch {
      if (!signal.aborted) setLoad(acknowledged ? 'saved-without-refresh' : 'error')
    }
  }

  useEffect(() => {
    const controller = new AbortController()
    lifetime.current = controller
    void Promise.resolve().then(() => { if (!controller.signal.aborted) return refresh(controller.signal) })
    return () => controller.abort()
  }, [])

  async function submit(change: Change) {
    const signal = lifetime.current?.signal
    if (!signal || signal.aborted || inFlight.current || load !== 'ready') return
    inFlight.current = true
    setBusy(true)
    setPreviewError('')
    try {
      let result: ChangeResult
      try {
        result = await call<ChangeResult>('/api/clients', change, 'POST', signal)
        if (result?.ok !== true) throw new Error('Missing acknowledgement')
      } catch (error) {
        if (!signal.aborted) {
          if (change.action === 'test') {
            setPreviewError(error instanceof ApiError && error.status === 403
              ? 'Your dashboard account cannot preview this client.'
              : 'Could not preview access. Check the client status and try again.')
          } else notifySaveError(error)
        }
        return
      }
      if (signal.aborted) return
      if (change.action === 'test') {
        if (Array.isArray(result.models)) setOverlay({ type: 'preview', models: result.models })
        else setPreviewError('The router did not return a model preview.')
        return
      }
      const issued = change.action === 'create' || change.action === 'rotate'
      setOverlay(issued && result.token ? { type: 'token', value: result.token } : undefined)
      setCopyStatus('')
      notifySaved(issued && !result.token ? 'No token was returned. Check the client and rotate its token if needed.' : undefined)
      setLoad('loading')
      await refresh(signal, true)
    } finally {
      inFlight.current = false
      if (!signal.aborted) setBusy(false)
    }
  }

  function retry() {
    const signal = lifetime.current?.signal
    if (!signal || signal.aborted) return
    setLoad('loading')
    void refresh(signal, load === 'saved-without-refresh')
  }

  const locked = busy || load !== 'ready'
  return <div className="grid min-w-0 gap-5">
    <PageHeader title="API Keys" description="Manage Routewise keys, permissions, and usage. Your existing master key is not changed here." />
    <ClientSetup kind={kind} setKind={setKind} />
    <Card className="min-w-0">
      <CardHeader>
        <CardTitle>Managed API keys</CardTitle>
        <CardDescription>Use a Client key for a named installation or a Shared key across installations. Neither grants dashboard access. New keys start with no permissions.</CardDescription>
      </CardHeader>
      <CardContent className="grid gap-4">
        {load === 'loading' && <p role="status" className="text-sm text-muted-foreground">Loading clients…</p>}
        {(load === 'error' || load === 'saved-without-refresh') && <Alert variant="destructive">
          <AlertDescription>
            <p>{load === 'saved-without-refresh' ? 'The change was saved, but the client list could not be refreshed.' : 'Could not load clients. Check your connection and dashboard permissions.'}</p>
            <Button type="button" variant="outline" size="sm" onClick={retry}>Retry loading clients</Button>
          </AlertDescription>
        </Alert>}
        <Button type="button" className="w-fit" disabled={locked} onClick={() => setOverlay({ type: 'create' })}>Create API Key</Button>
        {previewError && <Alert variant="destructive"><AlertDescription>{previewError}</AlertDescription></Alert>}
        {load === 'ready' && data?.clients.length === 0 && <p className="text-sm text-muted-foreground">No managed keys yet.</p>}
        {data?.clients.map(client => <div key={client.id} className="grid min-w-0 gap-3 rounded-lg border p-3">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <p className="font-medium wrap-anywhere">{client.label}</p>
            <Badge variant="outline">{client.scope === 'shared' ? 'Shared' : 'Client'}</Badge>
            <Badge variant="secondary">{CLIENT_TARGETS[client.kind]?.name ?? client.kind}</Badge>
            {client.revoked && <Badge variant="outline">Revoked</Badge>}
          </div>
          <p className="text-sm text-muted-foreground wrap-anywhere">ID: <code>{client.id}</code></p>
          <p className="text-sm text-muted-foreground">{accessLabel(client.models)} · {client.agents.length} agents · {client.workflows.length} workflows</p>
          <dl aria-label="Usage" className="grid grid-cols-2 gap-2 text-sm sm:grid-cols-3">
            <div><dt className="text-muted-foreground">Requests</dt><dd>{client.requests.toLocaleString('en-US')}</dd></div>
            <div><dt className="text-muted-foreground">Tokens</dt><dd>{client.tokens == null ? 'Unknown' : client.tokens.toLocaleString('en-US')}</dd></div>
            <div className="min-w-0"><dt className="text-muted-foreground">Last Used</dt><dd className="wrap-anywhere">{client.last_used ? <time dateTime={client.last_used}>{client.last_used}</time> : 'Never'}</dd></div>
          </dl>
          {!client.revoked && <div className="flex flex-wrap gap-2">
            <Button type="button" size="sm" variant="outline" disabled={locked} onClick={() => setOverlay({ type: 'edit', client })}>Edit permissions</Button>
            <Button type="button" size="sm" variant="outline" disabled={locked} onClick={() => void submit({ action: 'test', id: client.id })}>Preview model access</Button>
            <Button type="button" size="sm" variant="outline" disabled={locked} onClick={() => setOverlay({ type: 'rotate', client })}>Regenerate</Button>
            <Button type="button" size="sm" variant="outline" disabled={locked} onClick={() => setOverlay({ type: 'revoke', client })}>Revoke</Button>
          </div>}
        </div>)}
      </CardContent>
    </Card>
    <details className="min-w-0 rounded-lg border p-4" onToggle={event => { if (event.currentTarget.open) setLegacyOpened(true) }}>
      <summary className="cursor-pointer text-sm font-medium">Legacy client registrations</summary>
      <p className="mt-2 text-sm text-muted-foreground">Manage existing client IDs, grants, and setup hints here. These registrations do not issue API keys.</p>
      {legacyOpened && <LegacyRegistrations />}
    </details>
    {data && (overlay?.type === 'edit' || overlay?.type === 'create') && <KeyEditor client={overlay.type === 'edit' ? overlay.client : undefined} kind={kind} available={data} busy={busy} close={() => setOverlay(undefined)} save={change => void submit(change)} />}
    {(overlay?.type === 'rotate' || overlay?.type === 'revoke') && <AlertDialog open onOpenChange={open => { if (!open && !busy) setOverlay(undefined) }}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{overlay.type === 'rotate' ? 'Regenerate API key' : 'Revoke API key'}</AlertDialogTitle>
          <AlertDialogDescription className="wrap-anywhere">{overlay.client.label}: {overlay.type === 'rotate' ? 'The old token stops working. Install the replacement on the client device.' : 'The current token stops working. This cannot be undone.'}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={busy}>Cancel</AlertDialogCancel>
          <Button type="button" variant={overlay.type === 'revoke' ? 'destructive' : 'default'} disabled={busy} onClick={() => void submit({ action: overlay.type, id: overlay.client.id })}>{overlay.type === 'rotate' ? 'Regenerate' : 'Revoke'}</Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>}
    {(overlay?.type === 'token' || overlay?.type === 'preview') && <Dialog open onOpenChange={open => { if (!open) setOverlay(undefined) }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{overlay.type === 'token' ? 'API key' : 'Model access preview'}</DialogTitle>
          <DialogDescription>{overlay.type === 'token' ? 'Shown once. Save it securely or paste it into the installer’s hidden prompt on the trusted client device.' : 'Shows the router’s current model list for this client. It does not test the client device, token installation, or inference.'}</DialogDescription>
        </DialogHeader>
        {overlay.type === 'token' ? <code className="select-all rounded-md bg-muted p-3 wrap-anywhere">{overlay.value}</code> :
          overlay.models.length ? <ul className="max-h-60 list-disc overflow-y-auto pl-5 text-sm">{overlay.models.map(model => <li key={model} className="wrap-anywhere">{model}</li>)}</ul> : <p className="text-sm">No models are available to this client.</p>}
        <div role="status" className="text-sm">{overlay.type === 'token' && copyStatus}</div>
        <DialogFooter>
          {overlay.type === 'token' && <Button type="button" variant="outline" onClick={async () => {
            try { await navigator.clipboard.writeText(overlay.value); setCopyStatus('Copied') }
            catch { setCopyStatus('Could not copy automatically. Select and copy the displayed key.') }
          }}>Copy key</Button>}
          <Button type="button" onClick={() => setOverlay(undefined)}>Done</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>}
  </div>
}

function LegacyRegistrations() {
  const { orchestration, error, busy, run, load, save, remove } = useWorkspace('legacy clients')
  return <div className="mt-3 min-w-0">
    {error && <Alert variant="destructive"><AlertDescription>{error}<Button type="button" variant="outline" size="sm" disabled={busy} onClick={() => void run(load)}>Retry loading registrations</Button></AlertDescription></Alert>}
    {orchestration ? <ClientEditor orchestration={orchestration} busy={busy} save={save} remove={remove} /> : !error && <p role="status" className="text-sm text-muted-foreground">Loading registrations…</p>}
  </div>
}

function KeyEditor({ client, kind, available, busy, close, save }: { client?: Client; kind: ClientKind; available: ClientList; busy: boolean; close: () => void; save: (change: Change) => void }) {
  const [scope, setScope] = useState<Scope>('shared')
  const [id, setId] = useState('')
  const [label, setLabel] = useState('')
  const [mode, setMode] = useState(client?.models === null ? 'inherit' : client?.models.length ? 'selected' : 'deny')
  const [chosen, setChosen] = useState(client?.models ?? [])
  const [agents, setAgents] = useState(client?.agents ?? [])
  const [workflows, setWorkflows] = useState(client?.workflows ?? [])
  const duplicate = !client && scope === 'client' && available.clients.some(entry => entry.id === id.trim())
  const invalid = (mode === 'selected' && !chosen.length) || (!client && (!label.trim() || (scope === 'client' && !id.trim()))) || duplicate
  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto">
      <DialogHeader>
        <DialogTitle>{client ? 'Edit permissions' : 'Create API Key'}</DialogTitle>
        <DialogDescription className="wrap-anywhere">{client ? `Edit permissions for ${client.label}.` : 'Create a managed key without affecting your master key.'} Inherited model access follows router visibility.</DialogDescription>
      </DialogHeader>
      <form className="grid gap-4" onSubmit={event => {
        event.preventDefault()
        if (invalid || busy) return
        const permissions = { models: mode === 'inherit' ? null : mode === 'deny' ? [] : chosen, agents, workflows }
        save(client ? { action: 'update', id: client.id, ...permissions } : { action: 'create', kind, label: label.trim(), scope, ...(scope === 'client' && { id: id.trim() }), ...permissions })
      }}>
        {!client && <>
          <div className="grid gap-2"><Label htmlFor="key-scope">Key scope</Label>
            <select id="key-scope" className={selectClass} value={scope} disabled={busy} onChange={event => setScope(event.target.value as Scope)}>
              <option value="shared">Shared</option><option value="client">Client</option>
            </select>
            <p className="text-sm text-muted-foreground">{scope === 'shared' ? 'The router assigns an ID. This key can be shared across installations.' : `Choose a unique ID for this ${CLIENT_TARGETS[kind].name} installation.`}</p>
          </div>
          {scope === 'client' && <div className="grid gap-2"><Label htmlFor="key-client-id">Client ID</Label><Input id="key-client-id" value={id} disabled={busy} required aria-invalid={duplicate} aria-describedby={duplicate ? 'key-id-error' : undefined} onChange={event => setId(event.target.value)} />{duplicate && <p id="key-id-error" className="text-sm text-destructive">This Client ID already exists.</p>}</div>}
          <div className="grid gap-2"><Label htmlFor="key-label">{scope === 'client' ? 'Client Name' : 'Key name'}</Label><Input id="key-label" value={label} disabled={busy} required onChange={event => setLabel(event.target.value)} /></div>
        </>}
        <div className="grid gap-2">
          <Label htmlFor="client-access">Model access</Label>
          <select id="client-access" className={selectClass} value={mode} disabled={busy} onChange={event => setMode(event.target.value)}>
            <option value="inherit">Inherit router access</option>
            <option value="selected">Allow selected models only</option>
            <option value="deny">Deny all models</option>
          </select>
        </div>
        {mode === 'selected' && <PermissionList legend="Allowed models" options={available.models} chosen={chosen} setChosen={setChosen} busy={busy} />}
        <PermissionList legend="Allowed agents" options={available.agents} chosen={agents} setChosen={setAgents} busy={busy} />
        <PermissionList legend="Allowed workflows" options={available.workflows} chosen={workflows} setChosen={setWorkflows} busy={busy} />
        <DialogFooter>
          <Button type="button" variant="outline" disabled={busy} onClick={close}>Cancel</Button>
          <Button disabled={busy || invalid}>{client ? 'Save permissions' : 'Create API Key'}</Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>
}

function PermissionList({ legend, options, chosen, setChosen, busy }: { legend: string; options: string[]; chosen: string[]; setChosen: React.Dispatch<React.SetStateAction<string[]>>; busy: boolean }) {
  const choices = [...new Set([...options, ...chosen])]
  return <fieldset className="grid min-w-0 max-h-40 gap-2 overflow-y-auto rounded-md border p-2" disabled={busy}>
    <legend className="px-1 text-sm">{legend}</legend>
    {choices.length === 0 && <p className="text-sm text-muted-foreground">None available.</p>}
    {choices.map(item => <label key={item} className="flex min-w-0 items-start gap-2 text-sm">
      <Checkbox disabled={busy} className="mt-0.5" checked={chosen.includes(item)} onCheckedChange={checked => setChosen(previous => checked === true ? [...new Set([...previous, item])] : previous.filter(value => value !== item))} />
      <span className="wrap-anywhere">{item}{!options.includes(item) && ' (currently unavailable)'}</span>
    </label>)}
  </fieldset>
}
