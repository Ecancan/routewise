import { useCallback, useMemo, useRef, useState } from 'react'
import type { FormEvent, ReactNode } from 'react'
import { Plus, RefreshCw } from 'lucide-react'
import { toast } from 'sonner'
import { notifySaved, notifySaveError } from '@/lib/save-feedback'
import { api, ApiError } from '@/api/client'
import type { CustomBilling, CustomModel, CustomProvider, CustomProvidersResponse } from '@/api/types'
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
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { Empty } from '@/components/app/Empty'
import { Field, ToggleRow } from '@/components/app/Field'
import { NumberInput } from '@/components/app/NumberInput'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { StatusDot } from '@/components/app/StatusDot'
import { useConfig } from '@/state/config-context'
import { useSession } from '@/state/session-context'
import { usePolling } from '@/state/usePolling'

const BILLING_LABEL: Record<CustomBilling, string> = {
  per_token: 'Billed per token',
  subscription: 'Flat-rate plan',
}

const errorText = (err: unknown, fallback: string) => (err instanceof ApiError ? err.message : fallback)
const percent = (share: number) => `${Math.round(share * 1000) / 10}%`

export function CustomApisPage() {
  const session = useSession()
  const config = useConfig()
  const fetchList = useCallback(() => api.customProviders(), [])
  const list = usePolling<CustomProvidersResponse>(fetchList, 60_000, false, session.expire)
  const [editing, setEditing] = useState<CustomProvider | 'new' | null>(null)
  const providers = list.data?.providers ?? []
  const full = list.data ? providers.length >= list.data.max_providers : false

  const changed = (providers: CustomProvider[]) => {
    if (list.data) list.replace({ ...list.data, providers })
    void list.refresh()
    void config.refresh()
  }

  return (
    <>
      <PageHeader
        title="Custom APIs"
        description="Add any OpenAI-compatible endpoint. Its models are scored in the capability matrix, join the subscription pool and learn from live outcomes"
        actions={
          <Button size="sm" onClick={() => setEditing('new')} disabled={full || !list.data}>
            <Plus /> Add custom API
          </Button>
        }
      />
      {list.data && (list.error || config.error) && (
        <p role="status" className="mb-3 text-sm text-muted-foreground">Could not refresh custom APIs or router settings. Reopen Custom APIs to try again</p>
      )}
      {list.loading ? (
        <Panel>
          <Empty>Loading custom APIs</Empty>
        </Panel>
      ) : !list.data ? (
        <Panel>
          <Empty>{list.error ?? 'Custom APIs unavailable'}</Empty>
        </Panel>
      ) : providers.length === 0 ? (
        <Panel>
          <div className="grid gap-3 py-4 text-[13px] text-muted-foreground">
            <p className="text-foreground">No custom APIs yet</p>
            <ol className="list-decimal space-y-1 pl-5">
              <li>Give it a name, the base URL (the part before /chat/completions) and an API key if it needs one</li>
              <li>Fetch the model list and tick the models Routewise may use</li>
              <li>Save. The capability matrix is rebuilt and the models join the pool with the share you choose</li>
            </ol>
            <div>
              <Button size="sm" onClick={() => setEditing('new')}>
                <Plus /> Add custom API
              </Button>
            </div>
          </div>
        </Panel>
      ) : (
        <div className="grid gap-3 lg:grid-cols-2">
          {providers.map((p) => (
            <ProviderCard key={p.id} provider={p} onEdit={() => setEditing(p)} onChanged={changed} />
          ))}
        </div>
      )}
      <EditorDialog
        target={editing}
        maxModels={list.data?.max_models ?? 200}
        defaultShare={list.data?.default_share ?? 0.1}
        onClose={() => setEditing(null)}
        onSaved={(providers) => {
          setEditing(null)
          changed(providers)
        }}
      />
    </>
  )
}

function ProviderCard({ provider, onEdit, onChanged }: { provider: CustomProvider; onEdit: () => void; onChanged: (providers: CustomProvider[]) => void }) {
  const [busy, setBusy] = useState(false)
  const inFlight = useRef(false)
  const remove = async () => {
    if (inFlight.current) return
    inFlight.current = true
    setBusy(true)
    try {
      const result = await api.deleteCustomProvider(provider.id)
      if (result?.status !== 'deleted' || !Array.isArray(result.providers)) throw new Error('Unconfirmed provider removal')
      notifySaved(result.matrix_refresh_started ? 'Custom API removed. The capability matrix is rebuilding' : 'Custom API removed')
      onChanged(result.providers)
    } catch (err) {
      notifySaveError(err)
    } finally {
      inFlight.current = false
      setBusy(false)
    }
  }
  return (
    <Panel
      title={provider.label}
      description={
        <span className="grid gap-0.5 font-mono text-[12px]">
          <span>{provider.id}</span>
          <span className="break-all">{provider.base_url}</span>
        </span>
      }
      actions={<StatusDot tone={provider.enabled ? 'live' : 'off'} label={provider.enabled ? 'In use' : 'Disabled'} />}
    >
      <dl className="grid grid-cols-3 gap-x-6 gap-y-2 text-[13px]">
        <Fact term="Billing" value={BILLING_LABEL[provider.billing]} />
        <Fact term="Pool share" value={provider.in_pool ? percent(provider.target_share) : 'Not in pool'} />
        <Fact term="API key" value={provider.key_configured ? 'Saved' : 'None'} />
      </dl>
      <div className="mt-4 flex flex-wrap gap-1.5">
        {provider.models.slice(0, 12).map((m) => (
          <Badge key={m.id} variant="secondary" className="font-mono text-[11px]">
            {m.id}
          </Badge>
        ))}
        {provider.models.length > 12 ? (
          <Badge variant="outline" className="text-[11px]">
            +{provider.models.length - 12} more
          </Badge>
        ) : null}
      </div>
      <div className="mt-4 flex gap-2">
        <Button variant="secondary" size="sm" onClick={onEdit} disabled={busy}>
          Edit
        </Button>
        <AlertDialog>
          <AlertDialogTrigger asChild>
            <Button variant="ghost" size="sm" disabled={busy}>
              Remove
            </Button>
          </AlertDialogTrigger>
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>Remove {provider.label}</AlertDialogTitle>
              <AlertDialogDescription>
                Its models leave the pool and the matrix, its route entries are dropped and the saved key is deleted
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel>Cancel</AlertDialogCancel>
              <AlertDialogAction onClick={() => void remove()}>Remove</AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      </div>
    </Panel>
  )
}

function Fact({ term, value }: { term: string; value: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-[12px] text-muted-foreground">{term}</dt>
      <dd className="truncate">{value}</dd>
    </div>
  )
}

interface Row {
  id: string
  selected: boolean
  slug: string
  suggested: string[]
  input?: number
  output?: number
}

function rowsFrom(models: CustomModel[]): Row[] {
  return models.map((m) => ({
    id: m.id,
    selected: true,
    slug: (m.benchmark_slugs ?? []).join(', '),
    suggested: [],
    input: m.input_usd_per_m,
    output: m.output_usd_per_m,
  }))
}

function EditorDialog({
  target,
  maxModels,
  defaultShare,
  onClose,
  onSaved,
}: {
  target: CustomProvider | 'new' | null
  maxModels: number
  defaultShare: number
  onClose: () => void
  onSaved: (providers: CustomProvider[]) => void
}) {
  const existing = target && target !== 'new' ? target : null
  const [prevTarget, setPrevTarget] = useState(target)
  const [label, setLabel] = useState('')
  const [baseUrl, setBaseUrl] = useState('')
  const [apiKey, setApiKey] = useState('')
  const [forgetKey, setForgetKey] = useState(false)
  const [billing, setBilling] = useState<CustomBilling>('per_token')
  const [enabled, setEnabled] = useState(true)
  const [share, setShare] = useState<number | undefined>(defaultShare * 100)
  const [rows, setRows] = useState<Row[]>([])
  const [filter, setFilter] = useState('')
  const [fetching, setFetching] = useState(false)
  const [fetchError, setFetchError] = useState<string | null>(null)
  const [noBenchmarks, setNoBenchmarks] = useState(false)
  const [saving, setSaving] = useState(false)
  const inFlight = useRef(false)

  if (target !== prevTarget) {
    // Reset the form whenever the dialog opens for another provider.
    setPrevTarget(target)
    setLabel(existing?.label ?? '')
    setBaseUrl(existing?.base_url ?? '')
    setApiKey('')
    setForgetKey(false)
    setBilling(existing?.billing ?? 'per_token')
    setEnabled(existing?.enabled ?? true)
    setShare(Math.round((existing?.in_pool ? existing.target_share : defaultShare) * 1000) / 10)
    setRows(existing ? rowsFrom(existing.models) : [])
    setFilter('')
    setFetchError(null)
    setNoBenchmarks(false)
  }

  const selected = rows.filter((r) => r.selected)
  const shown = useMemo(() => {
    const q = filter.trim().toLowerCase()
    return q ? rows.filter((r) => r.id.toLowerCase().includes(q)) : rows
  }, [rows, filter])

  const setRow = (id: string, patch: Partial<Row>) => setRows((prev) => prev.map((r) => (r.id === id ? { ...r, ...patch } : r)))
  const selectShown = (value: boolean) => {
    const ids = new Set(shown.map((r) => r.id))
    setRows((prev) => prev.map((r) => (ids.has(r.id) ? { ...r, selected: value } : r)))
  }

  const discover = async () => {
    setFetching(true)
    setFetchError(null)
    try {
      const result = await api.discoverCustomModels(baseUrl.trim(), apiKey || undefined, existing?.id)
      setNoBenchmarks(!result.benchmarks_available)
      setRows((prev) => {
        const old = new Map(prev.map((r) => [r.id, r]))
        const fresh: Row[] = result.models.map((m) => {
          const before = old.get(m.id)
          return before
            ? { ...before, suggested: m.suggested_slugs, slug: before.slug || m.suggested_slugs.join(', ') }
            : { id: m.id, selected: false, slug: m.suggested_slugs.join(', '), suggested: m.suggested_slugs }
        })
        // Keep configured models the endpoint no longer lists, so nothing disappears silently.
        const missing = prev.filter((r) => !result.models.some((m) => m.id === r.id))
        return [...missing, ...fresh]
      })
      toast.success(`${result.models.length} models found`)
    } catch (err) {
      setFetchError(errorText(err, 'Could not reach the endpoint'))
    } finally {
      setFetching(false)
    }
  }

  const tooMany = selected.length > maxModels
  const shareInvalid = share !== undefined && (share < 0 || share > 90)
  const canSave = label.trim() !== '' && baseUrl.trim() !== '' && selected.length > 0 && !tooMany && !shareInvalid && !saving

  const save = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!canSave || inFlight.current) return
    inFlight.current = true
    setSaving(true)
    try {
      const models: CustomModel[] = selected.map((r) => {
        const slugs = r.slug
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean)
        return {
          id: r.id,
          ...(slugs.length ? { benchmark_slugs: slugs } : {}),
          ...(billing === 'per_token' && r.input !== undefined ? { input_usd_per_m: r.input } : {}),
          ...(billing === 'per_token' && r.output !== undefined ? { output_usd_per_m: r.output } : {}),
        }
      })
      const key = forgetKey ? '' : apiKey.trim() ? apiKey.trim() : existing ? undefined : ''
      const result = await api.saveCustomProvider(
        { id: existing?.id, label: label.trim(), base_url: baseUrl.trim(), billing, enabled, models },
        key,
        share === undefined ? undefined : share / 100,
      )
      if (result?.status !== 'saved' || !Array.isArray(result.providers)) throw new Error('Unconfirmed provider save')
      notifySaved(result.matrix_refresh_started
        ? 'Custom API updated. The capability matrix is rebuilding'
        : 'Custom API updated. Rebuild the capability matrix if the models do not appear')
      onSaved(result.providers)
    } catch (err) {
      notifySaveError(err)
    } finally {
      inFlight.current = false
      setSaving(false)
    }
  }

  return (
    <Dialog open={target !== null} onOpenChange={(open) => !open && !saving && onClose()}>
      <DialogContent className="max-h-[90svh] overflow-y-auto sm:max-w-3xl">
        <DialogHeader>
          <DialogTitle>{existing ? `Edit ${existing.label}` : 'Add a custom API'}</DialogTitle>
          <DialogDescription>
            Any endpoint that speaks the OpenAI Chat Completions API: a gateway, a cloud provider or your own vLLM, LM Studio or Ollama server
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={save} className="grid gap-6">
          <section className="grid gap-4">
            <h3 className="text-[13px] font-medium">1. Connection</h3>
            <div className="grid gap-4 sm:grid-cols-2">
              <Field label="Name" hint={existing ? `Id ${existing.id}` : 'Shown in the dashboard; the id is derived from it'}>
                {(id, describedBy) => (
                  <Input id={id} aria-describedby={describedBy} value={label} maxLength={64} placeholder="Groq" onChange={(e) => setLabel(e.target.value)} />
                )}
              </Field>
              <Field label="Base URL" hint="Everything before /chat/completions, e.g. https://api.groq.com/openai/v1">
                {(id, describedBy) => (
                  <Input
                    id={id}
                    aria-describedby={describedBy}
                    className="font-mono"
                    value={baseUrl}
                    placeholder="https://api.example.com/v1"
                    onChange={(e) => setBaseUrl(e.target.value.trim())}
                  />
                )}
              </Field>
            </div>
            <Field
              label="API key"
              hint={
                existing?.key_configured
                  ? 'A key is saved. Leave empty to keep it'
                  : 'Optional for keyless local servers. Stored on the router host only and never shown again'
              }
            >
              {(id, describedBy) => (
                <div className="flex flex-wrap items-center gap-3">
                  <Input
                    id={id}
                    aria-describedby={describedBy}
                    type="password"
                    autoComplete="off"
                    className="max-w-md flex-1 font-mono"
                    value={apiKey}
                    disabled={forgetKey}
                    onChange={(e) => setApiKey(e.target.value.trim())}
                  />
                  {existing?.key_configured ? (
                    <label className="flex items-center gap-2 text-[13px] text-muted-foreground">
                      <Checkbox checked={forgetKey} onCheckedChange={(v) => setForgetKey(v === true)} aria-label="Remove the saved key" />
                      Remove the saved key
                    </label>
                  ) : null}
                  <Button type="button" variant="secondary" onClick={() => void discover()} disabled={!baseUrl || fetching}>
                    <RefreshCw className={fetching ? 'animate-spin' : undefined} /> {rows.length ? 'Fetch models again' : 'Fetch models'}
                  </Button>
                </div>
              )}
            </Field>
            {fetchError ? (
              <p role="alert" className="text-[13px] text-destructive">
                {fetchError}
              </p>
            ) : null}
          </section>

          <section className="grid gap-3">
            <div className="flex flex-wrap items-end justify-between gap-3">
              <div>
                <h3 className="text-[13px] font-medium">2. Models</h3>
                <p className="text-[12px] text-muted-foreground">
                  {selected.length} of {rows.length} selected. The benchmark slug is the OpenRouter model whose scores this one inherits; leave it
                  empty and the model starts with a neutral score that evolution adjusts from real outcomes
                </p>
              </div>
              {rows.length ? (
                <div className="flex items-center gap-2">
                  <Input aria-label="Filter models" className="h-8 w-44" placeholder="Filter" value={filter} onChange={(e) => setFilter(e.target.value)} />
                  <Button type="button" variant="ghost" size="sm" onClick={() => selectShown(true)}>
                    Select shown
                  </Button>
                  <Button type="button" variant="ghost" size="sm" onClick={() => selectShown(false)}>
                    Clear
                  </Button>
                </div>
              ) : null}
            </div>
            {noBenchmarks ? (
              <p className="text-[12px] text-muted-foreground">No OpenRouter key on the router, so no slugs were suggested. The matrix also needs that key to score models</p>
            ) : null}
            {rows.length === 0 ? (
              <p className="rounded-lg border border-dashed px-4 py-6 text-center text-[13px] text-muted-foreground">Fetch models to choose which ones Routewise may use</p>
            ) : (
              <div className="max-h-80 overflow-y-auto rounded-lg border">
                <div
                  className="sticky top-0 grid items-center gap-3 border-b bg-card px-3 py-2 text-[12px] text-muted-foreground"
                  style={{ gridTemplateColumns: billing === 'per_token' ? '1.5rem 1.4fr 1.4fr 6rem 6rem' : '1.5rem 1fr 1fr' }}
                >
                  <span />
                  <span>Model</span>
                  <span>Benchmark slug</span>
                  {billing === 'per_token' ? (
                    <>
                      <span>In $/M</span>
                      <span>Out $/M</span>
                    </>
                  ) : null}
                </div>
                {shown.map((r) => (
                  <div
                    key={r.id}
                    className="grid items-center gap-3 border-b px-3 py-1.5 last:border-b-0"
                    style={{ gridTemplateColumns: billing === 'per_token' ? '1.5rem 1.4fr 1.4fr 6rem 6rem' : '1.5rem 1fr 1fr' }}
                  >
                    <Checkbox checked={r.selected} onCheckedChange={(v) => setRow(r.id, { selected: v === true })} aria-label={`Use ${r.id}`} />
                    <span className="truncate font-mono text-[12px]" title={r.id}>
                      {r.id}
                    </span>
                    <Input
                      aria-label={`Benchmark slug for ${r.id}`}
                      className="h-8 font-mono text-[12px]"
                      placeholder={r.suggested[0] ?? 'vendor/model (optional)'}
                      value={r.slug}
                      onChange={(e) => setRow(r.id, { slug: e.target.value })}
                    />
                    {billing === 'per_token' ? (
                      <>
                        <NumberInput aria-label={`Input price for ${r.id}`} value={r.input} min={0} onChange={(v) => setRow(r.id, { input: v })} />
                        <NumberInput aria-label={`Output price for ${r.id}`} value={r.output} min={0} onChange={(v) => setRow(r.id, { output: v })} />
                      </>
                    ) : null}
                  </div>
                ))}
              </div>
            )}
            {tooMany ? <p className="text-[12px] text-destructive">Pick at most {maxModels} models</p> : null}
          </section>

          <section className="grid gap-4">
            <h3 className="text-[13px] font-medium">3. Routing</h3>
            <div className="grid gap-4 sm:grid-cols-2">
              <Field
                label="Billing"
                hint={
                  billing === 'per_token'
                    ? 'Cost comes from the prices above, else from the benchmark model on OpenRouter'
                    : 'A flat plan: cost only steers which model of the plan is used'
                }
              >
                {(id, describedBy) => (
                  <Select value={billing} onValueChange={(v) => setBilling(v as CustomBilling)}>
                    <SelectTrigger id={id} aria-describedby={describedBy} className="w-full">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="per_token">{BILLING_LABEL.per_token}</SelectItem>
                      <SelectItem value="subscription">{BILLING_LABEL.subscription}</SelectItem>
                    </SelectContent>
                  </Select>
                )}
              </Field>
              <Field
                label="Pool share"
                hint="Share of daily traffic this API should carry; the other plans keep their proportions of the rest"
                error={shareInvalid ? 'Between 0% and 90%' : null}
              >
                {(id, describedBy) => <NumberInput id={id} aria-describedby={describedBy} value={share} min={0} max={90} suffix="%" onChange={setShare} />}
              </Field>
            </div>
            <ToggleRow
              title="Enabled"
              description="Disabled APIs keep their settings but receive no traffic"
              control={<Switch checked={enabled} onCheckedChange={setEnabled} aria-label="Enabled" />}
            />
          </section>

          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose} disabled={saving}>
              Cancel
            </Button>
            <Button type="submit" disabled={!canSave}>
              {saving ? 'Checking and saving' : existing ? 'Save changes' : 'Add and rebuild matrix'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
