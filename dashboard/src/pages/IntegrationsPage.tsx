import { useEffect, useRef, useState } from 'react'
import type { FormEvent } from 'react'
import { Copy, ExternalLink } from 'lucide-react'
import { toast } from 'sonner'
import { notifySaved, notifySaveError } from '@/lib/save-feedback'
import { api, ApiError, call } from '@/api/client'
import type { DeviceLogin, IntegrationId, IntegrationState, KeyProvider } from '@/api/types'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Empty } from '@/components/app/Empty'
import { Field } from '@/components/app/Field'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { StatusDot } from '@/components/app/StatusDot'
import { formatRelative } from '@/lib/format'
import { useSession } from '@/state/session-context'
import { useIntegrationStatus } from '@/state/useIntegrationStatus'

const ORDER: (IntegrationId | KeyProvider)[] = ['openai-codex', 'openai-api', 'claude-code', 'anthropic-api', 'opencode-go', 'openrouter']

const HOST_COMMAND: Partial<Record<IntegrationId, string>> = {
  'openai-codex': 'codex login --device-auth',
  'opencode-go': 'opencode-console login',
  'claude-code': 'claude auth login',
}

const STATE_LABEL: Record<string, string> = {
  signed_in: 'Signed in',
  signed_out: 'Signed out',
  key_verified: 'Key verified',
  configured: 'Key saved',
  missing: 'No key',
  cli_missing: 'CLI not installed',
}

function TransportPanel() {
  const session = useSession()
  const [data, setData] = useState<Awaited<ReturnType<typeof api.acp>>>()
  const [busy, setBusy] = useState(false)
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    let active = true
    api.acp().then(value => { if (active) setData(value) }).catch(() => { if (active) setFailed(true) })
    return () => { active = false }
  }, [])
  if (!data) return failed ? <p role="alert">Transport settings unavailable. Reload to retry.</p> : null
  const { policy, installed } = data
  async function save() {
    setBusy(true)
    try { setData(await api.acp(policy)); notifySaved('Transport settings apply to new requests') }
    catch (error) {
      if (error instanceof ApiError && error.status === 401) session.expire()
      notifySaveError(error)
    } finally { setBusy(false) }
  }
  return <Panel className="mb-4" title="Agent Client Protocol" description="Enable the IDE bridge and ACP adapters. Off keeps CLI subscriptions on native transport.">
    <fieldset disabled={busy} className="space-y-3 text-sm">
      <label className="flex items-center gap-2"><input type="checkbox" checked={policy.enabled} onChange={e => setData({installed, policy:{...policy, enabled:e.target.checked}})} /> Enable ACP</label>
      {(['openai-codex', 'claude-code'] as const).map(key => <label key={key} className="flex flex-wrap items-center gap-3">
        {key === 'openai-codex' ? 'Codex' : 'Claude Code'}
        <select className="rounded-md border bg-background p-2" disabled={!policy.enabled} value={policy[key]} onChange={e => setData({installed, policy:{...policy, [key]:e.target.value}})}>
          <option value="auto">Auto</option><option value="native">Native</option><option value="acp" disabled={!installed[key]}>ACP</option>
        </select>
        <span className="text-muted-foreground">{installed[key] ? 'Adapter detected' : 'Adapter missing'}</span>
      </label>)}
      <p className="text-muted-foreground">Auto prefers installed adapters for text chats. ACP requires one and never retries via native. API keys and OpenCode Go stay on API.</p>
      <Button onClick={save}>Save transports</Button>
    </fieldset>
  </Panel>
}

export function IntegrationsPage() {
  const status = useIntegrationStatus()
  return <IntegrationSettings status={status} />
}

export function IntegrationSettings({ status }: { status: ReturnType<typeof useIntegrationStatus> }) {
  const [device, setDevice] = useState<IntegrationId | null>(null)

  return (
    <>
      <PageHeader
        title="Integrations"
        description="Sign-ins and keys on the router host. Status reflects the CLI on the host, not a test request"
        actions={
          <Button variant="secondary" size="sm" onClick={() => void status.refresh()}>
            Check again
          </Button>
        }
      />
      <TransportPanel />
      {status.data && status.error && (
        <p role="status" className="mb-3 text-sm text-muted-foreground">Could not refresh integration status. Use Check again to retry</p>
      )}
      {status.loading ? (
        <Panel>
          <Empty>Checking each CLI</Empty>
        </Panel>
      ) : !status.data ? (
        <Panel>
          <Empty>{status.error ?? 'Status unavailable'}</Empty>
        </Panel>
      ) : (
        <div className="grid gap-3 lg:grid-cols-2">
          {ORDER.map((id) => {
            const info = status.data?.[id]
            if (!info) return null
            return id === 'openrouter' || id === 'openai-api' || id === 'anthropic-api' ? (
              <ProviderKeyCard provider={id} key={id} info={info} refresh={status.refresh} onSaved={(next) =>
                status.replace((current) => current && { ...current, [id]: next })
              } />
            ) : (
              <SubscriptionCard key={id} id={id} info={info} refresh={status.refresh} onSignIn={() => setDevice(id)} />
            )
          })}
        </div>
      )}
      <DeviceLoginDialog
        provider={device}
        label={device ? status.data?.[device]?.label ?? device : ''}
        onClose={() => {
          setDevice(null)
          void status.refresh()
        }}
      />
    </>
  )
}

function Head({ info }: { info: IntegrationState }) {
  const ok = info.signed_in || info.state === 'key_verified'
  return <StatusDot tone={ok ? 'live' : 'off'} label={STATE_LABEL[info.state] ?? info.state} />
}

function SubscriptionCard({ id, info, onSignIn, refresh }: { refresh: () => Promise<void>; id: IntegrationId; info: IntegrationState; onSignIn: () => void }) {
  return (
    <Panel title={info.label} description={info.note} actions={<Head info={info} />}>
      <div className="flex flex-wrap items-center gap-3">
        <span className="text-[13px] text-muted-foreground">
          Subscription
          {info.credentials && info.credentials.length ? ` · ${info.credentials.join(', ').replace('api_key', 'API key').replace('console', 'Console sign-in')}` : ''}
        </span>
        <div className="ml-auto">
          {info.device_login ? (
            id === 'openai-codex' && info.signed_in ? (
              <AlertDialog>
                <AlertDialogTrigger asChild>
                  <Button variant="secondary" size="sm">
                    Sign in again
                  </Button>
                </AlertDialogTrigger>
                <AlertDialogContent>
                  <AlertDialogHeader>
                    <AlertDialogTitle>Replace the Codex sign-in</AlertDialogTitle>
                    <AlertDialogDescription>
                      Codex drops the current sign-in as soon as a new one starts. If you do not finish, the previous one
                      is put back
                    </AlertDialogDescription>
                  </AlertDialogHeader>
                  <AlertDialogFooter>
                    <AlertDialogCancel>Keep current</AlertDialogCancel>
                    <AlertDialogAction onClick={onSignIn}>Start sign-in</AlertDialogAction>
                  </AlertDialogFooter>
                </AlertDialogContent>
              </AlertDialog>
            ) : (
              <Button variant={info.signed_in ? 'secondary' : 'default'} size="sm" onClick={onSignIn}>
                {info.signed_in ? 'Sign in again' : 'Sign in'}
              </Button>
            )
          ) : (
            <span className="text-[12px] text-muted-foreground">
              On the host: <code className="rounded-md bg-muted px-2 py-1 font-mono text-subtle">{HOST_COMMAND[id]}</code>
            </span>
          )}
        </div>
      </div>
      {id === 'claude-code' && !info.signed_in && (
        <div className="mt-3 space-y-2 text-sm">
          <p>Subscriptions require the Claude Code worker. For pay-per-token access, use Anthropic API instead. No worker is needed.</p>
          <details>
            <summary className="cursor-pointer font-medium">Set up a Claude subscription</summary>
            <ol className="mt-2 list-decimal space-y-2 pl-5 text-muted-foreground [overflow-wrap:anywhere]">
              <li>Open a terminal on the router host as the user running Routewise.</li>
              {info.state === 'cli_missing' && <li>Install or update Claude Code on macOS, Linux or WSL: <code>curl -fsSL https://claude.ai/install.sh | bash</code>. On Windows use <a className="underline" href="https://code.claude.com/docs/en/setup">the Windows installer</a>.</li>}
              <li>Run <code>claude --version</code>. Make sure the Routewise service can find <code>claude</code> on its PATH.</li>
              <li>Run <code>claude auth login</code> and select your Claude subscription in the browser, not Console billing.</li>
              <li>Run <code>claude auth status</code> to confirm the sign-in. Allow up to a minute, then select Check again above.</li>
              <li>Open Claude Code worker in the sidebar. Turn on Worker enabled and Claude picks run on Claude Code, review permissions and select Save changes.</li>
            </ol>
          </details>
        </div>
      )}
      {id === 'opencode-go' && info.manage_key && (
        <GoKeyForm key={info.key_revision} info={info} refresh={refresh} />
      )}
    </Panel>
  )
}

function GoKeyForm({ info, refresh }: { info: IntegrationState; refresh: () => Promise<void> }) {
  const [key, setKey] = useState('')
  const [usageOnly, setUsageOnly] = useState(info.usage_only ?? true)
  const [busy, setBusy] = useState(false)
  const [saved, setSaved] = useState(false)
  const update = async (remove: boolean) => {
    if (busy || (saved && !remove)) return
    setBusy(true)
    try {
      const body = remove ? { remove: true } : { api_key: key.trim() || undefined, usage_only: usageOnly }
      const result = await call<{ status: string }>('/api/integrations/opencode-go/key', { ...body, key_revision: info.key_revision })
      if (result.status !== (remove ? 'removed' : 'saved')) throw new Error('Unconfirmed key update')
      setKey('')
      setSaved(true)
      notifySaved(remove ? 'Go key removed from Routewise' : 'OpenCode Go settings saved')
      await refresh()
    } catch (error) {
      notifySaveError(error)
    } finally {
      setBusy(false)
    }
  }
  return <form className="mt-4 grid gap-3 border-t pt-4" onSubmit={e => { e.preventDefault(); void update(false) }}>
    <label className="grid gap-2 text-sm">OpenCode Go API key
      <Input type="password" autoComplete="new-password" value={key} disabled={busy}
        placeholder={info.key_present ? 'Saved · leave blank to keep' : 'Optional'}
        onChange={e => {
          const next = e.target.value
          if (next.trim() !== key.trim()) setUsageOnly(next.trim() ? true : (info.usage_only ?? true))
          setKey(next)
          setSaved(false)
        }} />
    </label>
    <label className="flex items-center gap-2 text-sm">
      <input type="checkbox" checked={usageOnly} disabled={busy}
        onChange={e => { setUsageOnly(e.target.checked); setSaved(false) }} />
      Use this key for usage only
    </label>
    <p className="text-xs text-muted-foreground">{usageOnly
      ? 'Only read quota with this key. Model requests require Console sign-in.'
      : 'Try this key for models first. On 401 or 403, retry with Console if signed in.'}
      {' '}Without a key, Console handles both. Saving a new key checks quota access only.</p>
    <div className="flex flex-wrap gap-2">
      <Button size="sm" disabled={busy || saved || (!key.trim() && (!info.key_present || usageOnly === info.usage_only))}>Save Go key</Button>
      {info.key_present && <Button type="button" size="sm" variant="outline" disabled={busy}
        onClick={() => { if (window.confirm('Remove the Go key from Routewise? Console sign-in will stay connected.')) { void update(true) } }}>Remove key</Button>}
    </div>
  </form>
}

function ProviderKeyCard({ provider, info, refresh, onSaved }: { provider: KeyProvider; info: IntegrationState; refresh: () => Promise<void>; onSaved: (next: IntegrationState) => void }) {
  const [key, setKey] = useState('')
  const [busy, setBusy] = useState(false)
  const inFlight = useRef(false)
  const run = async (action: () => Promise<void>, isSave = true) => {
    if (inFlight.current) return
    inFlight.current = true
    setBusy(true)
    try {
      await action()
    } catch (err) {
      if (isSave) notifySaveError(err)
      else toast.error(err instanceof ApiError ? err.message : 'Action failed')
      return
    } finally {
      inFlight.current = false
      setBusy(false)
    }
    void refresh()
  }
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!key) return
    void run(async () => {
      const result = await call<{ status: string; verified: boolean }>(`/api/integrations/${provider}`, { api_key: key })
      if (result?.status !== 'saved' || result.verified !== true) throw new Error('Unconfirmed key save')
      setKey('')
      onSaved({ ...info, signed_in: true, verified: true, state: 'key_verified', verified_at: null })
      notifySaved(`${info.label} key verified and saved`)
    })
  }
  const remove = () => void run(async () => {
    const result = await call<{ status: string }>(`/api/integrations/${provider}`, { remove: true })
    if (result?.status !== 'removed') throw new Error('Unconfirmed key removal')
    onSaved({ ...info, signed_in: false, verified: false, state: 'missing', verified_at: null })
    notifySaved(`${info.label} key removed`)
  })
  const verify = () => void run(async () => {
    if (!(await call<{ verified: boolean }>(`/api/integrations/${provider}/verify`, {}))?.verified) throw new Error('Unconfirmed verification')
    toast.success(`${info.label} accepted the key`)
  }, false)
  return (
    <Panel title={info.label} description={info.note} actions={<Head info={info} />}>
      <form data-provider={provider} onSubmit={save} className="grid gap-3">
        <Field label={info.signed_in ? 'Replace API key' : 'API key'} hint={info.verified_at ? `Last verified ${formatRelative(info.verified_at)}` : undefined}>
          {(id, describedBy) => (
            <div className="flex gap-2">
              <Input
                id={id}
                type="password"
                autoComplete="off"
                placeholder={provider === 'openrouter' ? 'sk-or-' : provider === 'anthropic-api' ? 'sk-ant-' : 'sk-'}
                className="font-mono"
                aria-describedby={describedBy}
                value={key}
                readOnly={busy}
                onChange={(e) => setKey(e.target.value.trim())}
              />
              <Button type="submit" disabled={busy || !key}>
                Verify and save
              </Button>
            </div>
          )}
        </Field>
        {info.signed_in ? (
          <div className="flex gap-2">
            <Button type="button" variant="secondary" size="sm" disabled={busy} onClick={verify}>
              Verify current key
            </Button>
            <AlertDialog>
              <AlertDialogTrigger asChild>
                <Button type="button" variant="ghost" size="sm" disabled={busy}>
                  Remove key
                </Button>
              </AlertDialogTrigger>
              <AlertDialogContent>
                <AlertDialogHeader>
                  <AlertDialogTitle>Remove the {info.label} key</AlertDialogTitle>
                  <AlertDialogDescription>
                    {provider === 'openrouter' ? 'Jev decisions, the budget route and free models stop until a key is saved again' : 'This API connection will stop. Subscription sign-ins are unaffected.'}
                  </AlertDialogDescription>
                </AlertDialogHeader>
                <AlertDialogFooter>
                  <AlertDialogCancel>Cancel</AlertDialogCancel>
                  <AlertDialogAction onClick={remove}>Remove</AlertDialogAction>
                </AlertDialogFooter>
              </AlertDialogContent>
            </AlertDialog>
          </div>
        ) : null}
      </form>
    </Panel>
  )
}

function DeviceLoginDialog({ provider, label, onClose }: { provider: IntegrationId | null; label: string; onClose: () => void }) {
  const [job, setJob] = useState<DeviceLogin | null>(null)
  const [prevProvider, setPrevProvider] = useState(provider)
  if (provider !== prevProvider) {
    setPrevProvider(provider)
    setJob(null)
  }

  useEffect(() => {
    if (!provider) return
    let alive = true
    api
      .startDeviceLogin(provider)
      .then((next) => alive && setJob(next))
      .catch((err) => {
        if (alive) setJob({ state: 'failed', message: err instanceof ApiError ? err.message : 'Could not start sign-in' })
      })
    return () => {
      alive = false
    }
  }, [provider])

  const waiting = job?.state === 'starting' || job?.state === 'waiting'
  useEffect(() => {
    if (!provider || !waiting) return
    const id = window.setInterval(() => {
      api.deviceLogin(provider).then(setJob).catch(() => undefined)
    }, 3000)
    return () => window.clearInterval(id)
  }, [provider, waiting])

  const close = () => {
    if (provider && waiting) void api.cancelDeviceLogin(provider)
    onClose()
  }

  return (
    <Dialog open={provider !== null} onOpenChange={(open) => !open && close()}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Sign in to {label}</DialogTitle>
          <DialogDescription>Open the link on any device, sign in and enter the code. This window updates when the host is signed in</DialogDescription>
        </DialogHeader>
        {!job || job.state === 'starting' ? (
          <p className="py-6 text-center text-[13px] text-muted-foreground">Starting the CLI on the router host</p>
        ) : job.state === 'waiting' ? (
          <div className="grid gap-4 py-2">
            <div className="rounded-lg border bg-muted/40 px-4 py-5 text-center">
              <p className="text-[12px] text-muted-foreground">One-time code</p>
              <p className="mt-1 font-mono text-[28px] leading-8 tracking-[0.08em]">{job.code}</p>
            </div>
            <div className="flex gap-2">
              <Button asChild className="flex-1">
                <a href={job.url ?? '#'} target="_blank" rel="noreferrer noopener">
                  <ExternalLink /> Open sign-in page
                </a>
              </Button>
              <Button
                variant="secondary"
                onClick={() => {
                  void navigator.clipboard?.writeText(job.code ?? '')
                  toast.success('Code copied')
                }}
              >
                <Copy /> Copy code
              </Button>
            </div>
            <p className="truncate font-mono text-[12px] text-muted-foreground">{job.url}</p>
          </div>
        ) : (
          <div className="py-4">
            <StatusDot tone={job.state === 'complete' ? 'live' : 'warn'} label={job.message ?? job.state} />
          </div>
        )}
        <DialogFooter>
          <Button variant={waiting ? 'ghost' : 'default'} onClick={close}>
            {waiting ? 'Cancel sign-in' : 'Done'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
