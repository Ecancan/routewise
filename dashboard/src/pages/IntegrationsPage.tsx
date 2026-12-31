import { useEffect, useRef, useState } from 'react'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Copy, ExternalLink } from 'lucide-react'
import { toast } from 'sonner'
import { notifySaved, notifySaveError } from '@/lib/save-feedback'
import { api, ApiError, call } from '@/api/client'
import type { AcpMcpServer } from '@/api/client'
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
import { Textarea } from '@/components/ui/textarea'
import { Empty } from '@/components/app/Empty'
import { Field } from '@/components/app/Field'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { StatusDot } from '@/components/app/StatusDot'
import { useSession } from '@/state/session-context'
import { useIntegrationStatus } from '@/state/useIntegrationStatus'

const ORDER: IntegrationId[] = ['openai-codex', 'claude-code', 'opencode-go']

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
  const [mcpText, setMcpText] = useState('')
  useEffect(() => {
    let active = true
    api.acp().then(value => {
      if (!active) return
      setData(value)
      setMcpText(JSON.stringify(value.policy.mcp ?? [], null, 2))
    }).catch(() => { if (active) setFailed(true) })
    return () => { active = false }
  }, [])
  if (!data) return failed ? <p role="alert">Transport settings unavailable. Reload to retry.</p> : null
  const { policy, installed, available } = data
  const tools = policy.tools ?? { enabled: true, allowed: [], blocked: [] }
  const badTools = [...tools.allowed, ...tools.blocked].filter((t) => !TOOL_NAME.test(t))
  const invalid = badTools.length ? `Not an ACP tool name: ${badTools[0]}` : null
  let mcp: AcpMcpServer[] = []
  let mcpError: string | null = null
  try {
    const parsed = JSON.parse(mcpText.trim() || '[]')
    if (!Array.isArray(parsed)) throw new Error('must be a JSON array')
    const names = new Set<string>()
    for (const [index, entry] of parsed.entries()) {
      if (!entry || typeof entry !== 'object' || Array.isArray(entry)) throw new Error(`server ${index + 1} must be an object`)
      const server = entry as Record<string, unknown>
      if (typeof server.name !== 'string' || !/^[A-Za-z0-9][A-Za-z0-9_-]{0,31}$/.test(server.name)) {
        throw new Error(`server ${index + 1} needs a name like files (letters, numbers, _ or -)`)
      }
      if (names.has(server.name)) throw new Error(`duplicate MCP server name: ${server.name}`)
      names.add(server.name)
      const hasCommand = typeof server.command === 'string' && server.command.trim() !== ''
      const hasUrl = typeof server.url === 'string' && /^https?:\/\//.test(server.url)
      if (hasCommand === hasUrl) throw new Error(`MCP server ${server.name} needs exactly one of command or http(s) url`)
    }
    mcp = parsed as AcpMcpServer[]
  } catch (error) {
    mcpError = `MCP servers: ${error instanceof Error ? error.message : 'invalid JSON'}`
  }
  const setTools = (patch: Partial<typeof tools>) =>
    setData({ ...data, policy: { ...policy, tools: { ...tools, ...patch } } })
  async function save() {
    if (invalid || mcpError) return
    setBusy(true)
    try {
      setData(await api.acp({ ...policy, mcp }))
      notifySaved('Transport settings apply to new requests')
    }
    catch (error) {
      if (error instanceof ApiError && error.status === 401) session.expire()
      notifySaveError(error)
    } finally { setBusy(false) }
  }
  return <Panel className="mb-4" title="Agent Client Protocol" description="Enable the IDE bridge and ACP adapters. Off keeps CLI subscriptions on native transport.">
    <fieldset disabled={busy} className="space-y-3 text-sm">
      <label className="flex items-center gap-2"><input type="checkbox" checked={policy.enabled} onChange={e => setData({installed, available, policy:{...policy, enabled:e.target.checked}})} /> Enable ACP</label>
      {(['openai-codex', 'claude-code'] as const).map(key => <label key={key} className="flex flex-wrap items-center gap-3">
        {key === 'openai-codex' ? 'Codex' : 'Claude Code'}
        <select className="rounded-md border bg-background p-2" disabled={!policy.enabled} value={policy[key]} onChange={e => setData({installed, available, policy:{...policy, [key]:e.target.value}})}>
          <option value="auto">Auto</option><option value="native">Native</option><option value="acp" disabled={!installed[key]}>ACP</option>
        </select>
        <span className="text-muted-foreground">{installed[key] ? 'Adapter detected' : 'Adapter missing'}</span>
      </label>)}
      <p className="text-muted-foreground">Auto prefers installed adapters for text chats. ACP requires one and never retries via native. API keys and OpenCode Go stay on API.</p>
      <div className="space-y-3 border-t pt-3">
        <label className="flex items-center gap-2">
          <input type="checkbox" checked={tools.enabled} onChange={e => setTools({ enabled: e.target.checked })} /> Enable tools in the IDE bridge
        </label>
        <p className="text-muted-foreground">
          The model asks for tools through Routewise, and the installed adapter runs them on the machine that launched it, inside the folder the
          editor opened. Leave both lists empty to allow every tool. Blocked names win over the allowed list. Tools already enabled: {available.join(', ')}
        </p>
        <div className="grid gap-4 md:grid-cols-2">
          <ToolRuleList label="Allowed tools" hint="One tool name per line. Empty allows every tool." value={tools.allowed} onChange={v => setTools({ allowed: v })} />
          <ToolRuleList label="Blocked tools" hint="One tool name per line. Always removed." value={tools.blocked} onChange={v => setTools({ blocked: v })} />
        </div>
        {invalid && <p role="alert" className="text-destructive">{invalid}</p>}
        <Field
          label="MCP servers"
          hint="JSON array of Model Context Protocol servers the adapter connects to on the IDE machine. stdio uses command, args and env; remote uses url and headers. Their tools appear as mcp__<server>__<tool> and follow the allow and block lists (a server name or name* pattern matches its tools)."
        >
          {(id, describedBy) => (
            <Textarea
              id={id}
              aria-describedby={describedBy}
              rows={6}
              spellCheck={false}
              className="font-mono text-[12px]"
              placeholder={'[\n  { "name": "files", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/path"] },\n  { "name": "docs", "url": "https://example.test/mcp", "headers": { "Authorization": "Bearer ..." } }\n]'}
              value={mcpText}
              onChange={e => setMcpText(e.target.value)}
            />
          )}
        </Field>
        {mcpError && <p role="alert" className="text-destructive">{mcpError}</p>}
      </div>
      <Button onClick={save} disabled={!!invalid || !!mcpError}>Save transports</Button>
    </fieldset>
  </Panel>
}

const TOOL_NAME = /^[A-Za-z][A-Za-z0-9_]{0,63}$/

function ToolRuleList({ label, hint, value, onChange }: { label: string; hint: string; value: string[]; onChange: (v: string[]) => void }) {
  const [text, setText] = useState(value.join('\n'))
  const [prev, setPrev] = useState(value)
  if (value !== prev) {
    setPrev(value)
    if (text.split('\n').map((t) => t.trim()).filter(Boolean).join('\n') !== value.join('\n')) setText(value.join('\n'))
  }
  return (
    <Field label={label} hint={hint}>
      {(id, describedBy) => (
        <Textarea
          id={id}
          aria-describedby={describedBy}
          rows={4}
          spellCheck={false}
          className="font-mono text-[13px]"
          value={text}
          onChange={(e) => {
            setText(e.target.value)
            onChange(e.target.value.split('\n').map((t) => t.trim()).filter(Boolean))
          }}
        />
      )}
    </Field>
  )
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
        <div className="grid gap-3">
          <ProviderKeys status={status} />
          {ORDER.map(id => {
            const info = status.data?.[id]
            return info ? <SubscriptionCard key={id} id={id} info={info} onSignIn={() => setDevice(id)} /> : null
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

function SubscriptionCard({ id, info, onSignIn }: { id: IntegrationId; info: IntegrationState; onSignIn: () => void }) {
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

    </Panel>
  )
}

type Provider = KeyProvider | 'opencode-go'
const PROVIDERS: Provider[] = ['openai-api', 'anthropic-api', 'openrouter', 'opencode-go']
const hasKey = (id: Provider, info: IntegrationState) => info.key_present ?? (id !== 'opencode-go' && info.signed_in)

type Draft = { id: Provider; editing: boolean; revision?: string; key: string; usage: boolean }
function ProviderKeys({ status }: { status: ReturnType<typeof useIntegrationStatus> }) {
  const [draft, setDraft] = useState<Draft | null>(null)
  const [busy, setBusy] = useState(false)
  const flight = useRef(false)
  const data = status.data!
  const providers = PROVIDERS.filter(id => data[id] && (id !== 'opencode-go' || data[id].manage_key))
  const rows = providers.filter(id => hasKey(id, data[id]))
  const available = providers.filter(id => !rows.includes(id))
  const open = (id: Provider, editing: boolean) => {
    const info = data[id]
    setDraft({ id, editing, revision: info.key_revision, key: '', usage: editing ? !!info.usage_only : true })
  }
  const stale = draft && (!providers.includes(draft.id) || draft.revision !== data[draft.id].key_revision || draft.editing !== rows.includes(draft.id))
  async function update(id: Provider, action: 'save' | 'remove' | 'verify') {
    if (flight.current || status.error || (action === 'save' && (!draft || stale || draft.id !== id))) return
    flight.current = true
    setBusy(true)
    const info = data[id]
    const go = id === 'opencode-go'
    const path = `/api/integrations/${id}${go ? '/key' : ''}`
    try {
      if (action === 'verify') {
        const result = await call<{ verified: boolean; usage_summary?: string }>(`${path}/verify`, {})
        if (!result?.verified) throw new Error('Unconfirmed verification')
        toast.success(result.usage_summary || `${info.label} accepted the key`)
      } else {
        const remove = action === 'remove'
        const usage = !remove && !!draft?.usage
        const body = remove ? { remove: true } : { api_key: draft?.key.trim() || undefined, usage_only: usage }
        const result = await call<{ status: string; usage_summary?: string }>(path, { ...body, key_revision: info.key_revision })
        if (result?.status !== (remove ? 'removed' : 'saved')) throw new Error('Unconfirmed key update')
        status.replace(current => {
          if (!current || current[id]?.key_revision !== info.key_revision) return current
          const next = { ...current[id], key_present: !remove, usage_only: usage, usage_summary: result.usage_summary }
          if (!go) Object.assign(next, { signed_in: !remove, state: remove ? 'missing' : 'configured', verified_at: null })
          return { ...current, [id]: next }
        })
        setDraft(null)
        notifySaved(`${info.label} key ${remove ? 'removed' : 'saved'}`)
      }
      await status.refresh()
    } catch (error) {
      if (action === 'verify') toast.error(error instanceof ApiError ? error.message : 'Verification failed')
      else notifySaveError(error)
    } finally {
      flight.current = false
      setBusy(false)
    }
  }
  const locked = busy || !!status.error
  return <Panel title="Provider API keys" description="One key per provider. Edit a row to change access or replace its key."
    actions={!draft && available.length > 0 && <Button size="sm" disabled={locked} onClick={() => open(available[0], false)}>Add API key</Button>}>
    {draft && <form data-provider={draft.id} className="mb-4 grid gap-3 border-b pb-4" onSubmit={e => { e.preventDefault(); void update(draft.id, 'save') }}>
      <div className="grid gap-3 sm:grid-cols-[minmax(10rem,1fr)_2fr]">
        <label className="grid gap-2 text-sm">Provider
          <select className="h-9 rounded-md border bg-background px-3" value={draft.id} disabled={busy || draft.editing || !!stale}
            onChange={e => open(e.target.value as Provider, false)}>
            {(draft.editing || stale ? [draft.id] : available).map(id => <option key={id} value={id}>{data[id]?.label ?? id}</option>)}
          </select>
        </label>
        <label className="grid gap-2 text-sm">{draft.editing ? 'Replace API key' : 'API key'}
          <Input type="password" autoComplete="new-password" disabled={busy} value={draft.key} required={!draft.editing}
            placeholder={draft.editing ? 'Saved · leave blank to keep' : 'Paste API key'}
            onChange={e => {
              const key = e.target.value
              const reset = draft.editing && draft.id === 'opencode-go' && key.trim() !== draft.key.trim()
              setDraft({ ...draft, key, usage: reset ? !!key.trim() || !!data[draft.id]?.usage_only : draft.usage })
            }} />
        </label>
      </div>
      <label className="flex items-center gap-2 text-sm"><input type="checkbox" checked={draft.usage} disabled={busy}
        onChange={e => setDraft({ ...draft, usage: e.target.checked })} />Use this key for usage only</label>
      <p className="text-xs text-muted-foreground">{draft.usage ? 'Read usage or quota only. Routewise will not send model requests with this key.' : 'Allow model requests with this key. Provider charges may apply.'}
        {draft.usage && (draft.id === 'openai-api' || draft.id === 'anthropic-api') && ' Use a key with organization usage permissions.'}</p>
      {stale && <p role="alert">This key changed. Cancel and reopen the editor.</p>}
      <div className="flex gap-2">
        <Button size="sm" disabled={locked || !!stale || (!draft.key.trim() && (!draft.editing || draft.usage === !!data[draft.id]?.usage_only))}>{draft.key.trim() || !draft.editing ? 'Verify and save' : 'Save changes'}</Button>
        <Button size="sm" type="button" variant="outline" disabled={busy} onClick={() => setDraft(null)}>Cancel</Button>
      </div>
    </form>}
    <Table aria-label="Provider API keys">
      <TableHeader><TableRow><TableHead>Provider</TableHead><TableHead>Access</TableHead><TableHead className="text-right">Actions</TableHead></TableRow></TableHeader>
      <TableBody>
        {!rows.length && <TableRow><TableCell colSpan={3} className="py-5 text-center text-muted-foreground">No provider keys added</TableCell></TableRow>}
        {rows.map(id => {
          const info = data[id]
          return <TableRow key={id}>
            <TableCell className="whitespace-normal font-medium">{info.label}
              {info.usage_summary && <div className="text-xs font-normal text-muted-foreground">{info.usage_summary}</div>}
            </TableCell>
            <TableCell className="whitespace-normal">{info.usage_only ? 'Usage only' : 'Model requests'}</TableCell>
            <TableCell><div className="flex flex-wrap justify-end gap-1">
              <Button size="sm" variant="outline" disabled={locked || !!draft} onClick={() => open(id, true)}>Edit</Button>
              {id !== 'opencode-go' && <Button size="sm" variant="ghost" aria-label="Verify current key" disabled={locked || !!draft} onClick={() => void update(id, 'verify')}>Verify</Button>}
              <AlertDialog>
                <AlertDialogTrigger asChild><Button size="sm" variant="ghost" aria-label="Remove key" disabled={locked || !!draft}>Remove</Button></AlertDialogTrigger>
                <AlertDialogContent><AlertDialogHeader>
                  <AlertDialogTitle>Remove the {info.label} key?</AlertDialogTitle>
                  <AlertDialogDescription>Routewise will stop using this saved key. Subscription sign-ins are unaffected.</AlertDialogDescription>
                </AlertDialogHeader><AlertDialogFooter><AlertDialogCancel>Cancel</AlertDialogCancel>
                  <AlertDialogAction onClick={() => void update(id, 'remove')}>Remove</AlertDialogAction>
                </AlertDialogFooter></AlertDialogContent>
              </AlertDialog>
            </div></TableCell>
          </TableRow>
        })}
      </TableBody>
    </Table>
  </Panel>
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
