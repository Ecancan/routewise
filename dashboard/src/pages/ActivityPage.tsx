import { useSession } from '@/state/session-context'
import { useCallback, useMemo, useState, type ReactNode } from 'react'
import { ChevronDown, CircleAlert, Laptop, Search, Server, X } from 'lucide-react'
import { visionCount } from '@/lib/vision'
import { api } from '@/api/client'
import type { ActivityFilters, ActivityResponse, ClientModelRow, RecentEvent } from '@/api/types'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { Empty } from '@/components/app/Empty'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { RoutePath } from '@/components/app/RoutePath'
import { StatusDot } from '@/components/app/StatusDot'
import { harnessLabel, machineLabel } from '@/components/app/clients'
import { PROVIDER_LABELS } from '@/components/app/providers'
import { formatCompact, formatNumber, formatRelative, formatTimestamp, formatUsd, plural } from '@/lib/format'
import { cn } from '@/lib/utils'
import { usePolling } from '@/state/usePolling'

const ALL = '__all__'
const UNKNOWN = '__unknown__'
const KIND_LABEL = { inference: 'Inference', decision: 'Decision', compaction: 'Compaction' } as const

type Filters = Required<Pick<ActivityFilters, 'days'>> & Omit<ActivityFilters, 'days' | 'limit' | 'before_id'>

export function ActivityPage() {
  const { user } = useSession()
  return user?.must_change_password === false ? <ActivityLog /> : <PublicActivity />
}

function PublicActivity() {
  const load = useCallback(() => api.activitySummary(7), [])
  const activity = usePolling(load, 30_000, false)
  return (
    <>
      <PageHeader title="Activity" description="Routing activity over the last seven days" />
      <Panel title="Events in the last seven days">
        {activity.loading || !activity.data ? (
          <Empty>{activity.error ?? 'Loading activity'}</Empty>
        ) : (
          <p className="text-2xl font-medium tabular">{formatNumber(activity.data.total)}</p>
        )}
        <p className="mt-3 text-sm text-muted-foreground">Sign in with an account that has changed its initial password to see the event log</p>
      </Panel>
    </>
  )
}

function ActivityLog() {
  const [filters, setFilters] = useState<Filters>({ days: 7 })
  const [query, setQuery] = useState('')
  const [older, setOlder] = useState<{ key: string; events: RecentEvent[]; next: number | null } | null>(null)
  const key = JSON.stringify(filters)

  const fetchActivity = useCallback(() => api.activity({ ...filters, limit: 200 }), [filters])
  const activity = usePolling<ActivityResponse>(fetchActivity, 30_000, false)
  const data = activity.data

  const set = (patch: Partial<Filters>) => {
    setOlder(null)
    setFilters((prev) => {
      const next = { ...prev, ...patch }
      for (const k of Object.keys(next) as (keyof Filters)[]) if (next[k] === undefined) delete next[k]
      return next
    })
  }

  const loaded = useMemo(() => {
    const extra = older && older.key === key ? older.events : []
    return [...(data?.events ?? []), ...extra]
  }, [data?.events, older, key])
  const nextId = older && older.key === key ? older.next : (data?.next_before_id ?? null)

  const rows = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return loaded
    return loaded.filter((e) =>
      [e.provider, e.model, e.reason, e.model_reason, e.route, e.workload, e.client_machine, e.client_harness, e.error_class, e.error_detail].some((v) =>
        v?.toLowerCase().includes(q),
      ),
    )
  }, [loaded, query])

  const [loadMoreError, setLoadMoreError] = useState<string | null>(null)
  const loadMore = async () => {
    setLoadMoreError(null)
    if (!nextId) return
    try {
      const page = await api.activity({ ...filters, limit: 200, before_id: nextId })
      setOlder({ key, events: [...(older && older.key === key ? older.events : []), ...page.events], next: page.next_before_id })
    } catch (err) {
      setLoadMoreError(err instanceof Error ? err.message : 'Could not load older events')
    }
  }

  const [details, setDetails] = useState<RecentEvent | null>(null)
  const active = Boolean(filters.machine !== undefined || filters.harness !== undefined || filters.provider || filters.kind || filters.status)

  return (
    <>
      <PageHeader
        title="Activity"
        description="Every routing decision and model call, with the machine and harness that sent it. Message content is never stored"
      />

      <ClientsPanel
        rows={data?.clients ?? []}
        loading={activity.loading}
        selected={{ machine: filters.machine, harness: filters.harness }}
        onSelect={(machine, harness) =>
          filters.machine === machine && filters.harness === harness ? set({ machine: undefined, harness: undefined }) : set({ machine, harness })
        }
      />

      <Panel bodyClassName="p-0" className="mt-3">
        <div className="flex flex-wrap items-center gap-2 border-b px-5 py-3">
          <div className="relative w-full max-w-48">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" strokeWidth={1.5} />
            <Input aria-label="Search" placeholder="Search" className="h-8 pl-8" value={query} onChange={(e) => setQuery(e.target.value)} />
          </div>
          <FacetSelect
            label="Machine"
            all="All machines"
            value={filters.machine}
            options={data?.facets.machine ?? []}
            render={machineLabel}
            onChange={(v) => set({ machine: v })}
          />
          <FacetSelect
            label="Harness"
            all="All harnesses"
            value={filters.harness}
            options={data?.facets.harness ?? []}
            render={harnessLabel}
            onChange={(v) => set({ harness: v })}
          />
          <FacetSelect
            label="Provider"
            all="All providers"
            value={filters.provider}
            options={(data?.facets.provider ?? []).filter((f) => f.value)}
            render={(v) => v}
            onChange={(v) => set({ provider: v || undefined })}
          />
          <PlainSelect
            label="Kind"
            value={filters.kind ?? ALL}
            options={[[ALL, 'All kinds'], ['inference', 'Inference'], ['decision', 'Decision'], ['compaction', 'Compaction']]}
            onChange={(v) => set({ kind: v === ALL ? undefined : (v as Filters['kind']) })}
          />
          <PlainSelect
            label="Status"
            value={filters.status ?? ALL}
            options={[[ALL, 'Any status'], ['complete', 'Complete'], ['error', 'Failed']]}
            onChange={(v) => set({ status: v === ALL ? undefined : (v as Filters['status']) })}
          />
          <PlainSelect
            label="Period"
            value={String(filters.days)}
            options={[['1', 'Last 24 hours'], ['7', 'Last 7 days'], ['30', 'Last 30 days'], ['90', 'Last 90 days']]}
            onChange={(v) => set({ days: Number(v) })}
          />
          {active ? (
            <Button
              variant="ghost"
              size="sm"
              className="text-subtle"
              onClick={() => set({ machine: undefined, harness: undefined, provider: undefined, kind: undefined, status: undefined })}
            >
              <X /> Clear
            </Button>
          ) : null}
          <span className="ml-auto font-mono text-[12px] text-muted-foreground tabular">
            {data ? `${formatNumber(rows.length)} of ${plural(data.total, 'event')}` : ''}
          </span>
        </div>
        {activity.loading ? (
          <Empty>Loading</Empty>
        ) : !data ? (
          <Empty>{activity.error ?? 'Activity unavailable'}</Empty>
        ) : rows.length === 0 ? (
          <Empty>{data.total === 0 && !active ? 'No calls recorded in this period' : 'Nothing matches these filters'}</Empty>
        ) : (
          <>
            {/* Fixed layout: long model, client or reason text truncates in its
                column instead of widening the table past the card. */}
            {/* Phones get a stacked one-column log; the wide table starts at md. */}
            <Table className="md:hidden" aria-label="Activity log">
              <TableBody>
                {rows.map((event, i) => (
                  <EventCard
                    key={event.id ?? `${event.ts}-${i}`}
                    event={event}
                    onClient={() => set({ machine: event.client_machine ?? '', harness: event.client_harness ?? '' })}
                    onDetails={() => setDetails(event)}
                  />
                ))}
              </TableBody>
            </Table>
            <Table className="hidden min-w-[880px] table-fixed md:table">
              <TableHeader>
                <TableRow className="hover:bg-transparent">
                  <TableHead className="w-32 pl-5">Time</TableHead>
                  <TableHead className="w-40">Client</TableHead>
                  <TableHead>Route</TableHead>
                  <TableHead className="w-28">Kind</TableHead>
                  <TableHead className="w-32">Reason</TableHead>
                  <TableHead className="w-36 text-right">Tokens in / out</TableHead>
                  <TableHead className="w-20 text-right">Cost</TableHead>
                  <TableHead className="w-32 pr-5">Status</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map((event, i) => (
                  <EventRow
                    key={event.id ?? `${event.ts}-${i}`}
                    event={event}
                    onClient={() => set({ machine: event.client_machine ?? '', harness: event.client_harness ?? '' })}
                    onDetails={() => setDetails(event)}
                  />
                ))}
              </TableBody>
            </Table>
            {nextId && !query ? (
              <div className="border-t px-5 py-3 text-center">
                <Button variant="ghost" size="sm" className="text-subtle" onClick={() => void loadMore()}>
                  Load older events
                </Button>
              </div>
            ) : null}
          </>
        )}
      </Panel>
      {loadMoreError && <p role="alert" className="mt-2 text-sm text-muted-foreground">{loadMoreError}</p>}
      <ErrorDetailsDialog event={details} locked={data?.details_visible === false} onClose={() => setDetails(null)} />
    </>
  )
}

const ERROR_CLASS_HINTS: Record<string, string> = {
  quota: 'Plan or rate limit reached; the credential is benched until its reset',
  auth: 'Sign-in or permission problem with this provider',
  timeout: 'The call did not finish in time',
  connection: 'Network connection to the provider failed',
  upstream_5xx: 'The provider answered with a server error',
  upstream_http: 'The provider rejected the request',
  stream_interrupted: 'The answer stream broke after it started',
  internal: 'Routewise could not use this route (see the message)',
}

function providerName(provider: string): string {
  const label = PROVIDER_LABELS[provider]
  return label && label.toLowerCase() !== provider ? `${label} (${provider})` : provider
}

function ErrorDetailsDialog({ event, locked, onClose }: { event: RecentEvent | null; locked: boolean; onClose: () => void }) {
  const rows: [string, ReactNode][] = event
    ? [
        ['Time', formatTimestamp(event.ts)],
        ['Client', <ClientLabel key="c" machine={event.client_machine} harness={event.client_harness} version={event.client_version} os={event.client_os} />],
        ['Provider', providerName(event.provider)],
        ['Model', <span key="m" className="font-mono">{event.model}</span>],
        ['Kind', KIND_LABEL[event.kind]],
        ['Lane', event.route || '—'],
        ['Workload', event.workload || '—'],
        ['Route reason', event.reason || '—'],
        ['Model reason', event.model_reason || '—'],
        ['Latency', event.latency_ms == null ? '—' : `${formatNumber(event.latency_ms)} ms`],
        ['Session', <span key="s" className="font-mono">{event.session}</span>],
      ]
    : []
  const cls = event?.error_class || ''
  return (
    <Dialog open={event !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogContent className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <CircleAlert className="size-4 text-warn" strokeWidth={1.75} aria-hidden="true" /> Call failed
          </DialogTitle>
          <DialogDescription>
            {event ? <RoutePath provider={event.provider} model={event.model} /> : null}
          </DialogDescription>
        </DialogHeader>
        {event ? (
          <div className="grid gap-4">
            <div className="rounded-md border bg-muted/30 p-3">
              <p className="text-[12px] font-medium tracking-wide text-muted-foreground uppercase">
                Error{cls ? ` · ${cls}` : ''}
              </p>
              {cls && ERROR_CLASS_HINTS[cls] ? <p className="mt-1 text-[13px] text-subtle">{ERROR_CLASS_HINTS[cls]}</p> : null}
              <pre className="mt-2 max-h-64 overflow-auto font-mono text-[12px] leading-relaxed break-words whitespace-pre-wrap" data-testid="error-detail">
                {event.error_detail ||
                  (locked
                    ? 'Sign in to see the error message.'
                    : 'No error message was recorded for this event (it predates error details, or the failure carried no message).')}
              </pre>
            </div>
            <dl className="grid grid-cols-[120px_minmax(0,1fr)] gap-x-4 gap-y-1.5 text-[13px]">
              {rows.map(([label, value]) => (
                <div key={label} className="contents">
                  <dt className="text-muted-foreground">{label}</dt>
                  <dd className="min-w-0 truncate">{value}</dd>
                </div>
              ))}
            </dl>
          </div>
        ) : null}
        <DialogFooter showCloseButton />
      </DialogContent>
    </Dialog>
  )
}

function ClientIcon({ os, className }: { os?: string; className?: string }) {
  const Icon = os && /mac|windows|ios/i.test(os) ? Laptop : Server
  return <Icon className={cn('size-4 shrink-0 text-muted-foreground', className)} strokeWidth={1.5} aria-hidden="true" />
}

function ClientLabel({ machine, harness, version, os }: { machine?: string; harness?: string; version?: string; os?: string }) {
  if (!machine && !harness) return <span className="text-[13px] text-muted-foreground">Not recorded</span>
  return (
    <span className="flex min-w-0 items-center gap-2" title={[machine, os, harness && `${harness} ${version ?? ''}`].filter(Boolean).join(' · ')}>
      <ClientIcon os={os} />
      <span className="min-w-0 truncate text-[13px]">
        {machineLabel(machine ?? '')}
        <span className="text-muted-foreground"> · {harnessLabel(harness ?? '')}</span>
      </span>
    </span>
  )
}

interface ClientGroup {
  machine: string
  os: string
  harness: string
  version: string
  calls: number
  tokens: number
  last: number
  models: ClientModelRow[]
}

function ClientsPanel({
  rows,
  loading,
  selected,
  onSelect,
}: {
  rows: ClientModelRow[]
  loading: boolean
  selected: { machine?: string; harness?: string }
  onSelect: (machine: string, harness: string) => void
}) {
  const [expanded, setExpanded] = useState(false)
  const groups = useMemo(() => {
    const map = new Map<string, ClientGroup>()
    for (const row of rows) {
      const id = `${row.machine}\u0000${row.harness}`
      const group = map.get(id) ?? { machine: row.machine, os: row.os, harness: row.harness, version: row.version, calls: 0, tokens: 0, last: 0, models: [] }
      group.calls += row.calls
      group.tokens += row.tokens
      group.last = Math.max(group.last, row.last_ts)
      if (row.version > group.version) group.version = row.version
      group.models.push(row)
      map.set(id, group)
    }
    return Array.from(map.values()).sort((a, b) => b.calls - a.calls)
  }, [rows])
  const top = Math.max(1, ...groups.map((g) => g.calls))
  const totalGroups = groups.length
  const totalCalls = groups.reduce((sum: number, g: ClientGroup) => sum + g.calls, 0)

  const selectedClient = selected.machine && selected.harness
    ? groups.find((g: ClientGroup) => g.machine === selected.machine && g.harness === selected.harness)
    : null

  return (
    <div className="rounded-lg border bg-card">
      <div className="flex items-center justify-between px-5 py-3">
        <button
          type="button"
          onClick={() => setExpanded(!expanded)}
          className="flex items-center gap-2 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          aria-expanded={expanded}
        >
          <ChevronDown
            className={`size-4 transition-transform ${expanded ? '' : '-rotate-90'}`}
            strokeWidth={1.5}
          />
          <span className="font-medium">Clients</span>
          <span className="text-sm text-muted-foreground">
            {plural(totalGroups, 'client')} · {formatNumber(totalCalls)} calls
          </span>
        </button>
        {selectedClient && (
          <span className="inline-flex items-center gap-1 rounded-full bg-signal/20 px-2 py-0.5 text-xs text-signal">
            {machineLabel(selectedClient.machine)} · {harnessLabel(selectedClient.harness)}
            <button
              type="button"
              onClick={(e: { stopPropagation: () => void }) => {
                e.stopPropagation()
                onSelect(selectedClient.machine, selectedClient.harness)
              }}
              className="ml-1 hover:text-signal/80"
              aria-label="Clear selection"
            >
              <X className="size-3" />
            </button>
          </span>
        )}
      </div>
      {expanded && (
        <div className="border-t">
          {loading ? (
            <div className="p-6">
              <Empty>Loading</Empty>
            </div>
          ) : groups.length === 0 ? (
            <div className="p-6">
              <Empty>No model calls in this period</Empty>
            </div>
          ) : (
            <ul className="divide-y">
              {groups.map((g) => {
                const isSelected = selected.machine === g.machine && selected.harness === g.harness
                return (
                  <li key={`${g.machine}/${g.harness}`}>
                    <button
                      type="button"
                      aria-pressed={isSelected}
                      onClick={() => onSelect(g.machine, g.harness)}
                      className={cn(
                        'grid w-full grid-cols-1 gap-3 px-5 py-3 text-left transition-colors hover:bg-muted/40 focus-visible:bg-muted/40 focus-visible:outline-none md:grid-cols-[minmax(220px,1fr)_minmax(0,2fr)_140px]',
                        isSelected && 'bg-muted/60 shadow-[inset_2px_0_0_var(--signal)]',
                      )}
                    >
                      <div className="min-w-0">
                        <div className="flex items-center gap-2">
                          <ClientIcon os={g.os} />
                          <span className="truncate">{machineLabel(g.machine)}</span>
                        </div>
                        <p className="mt-1 pl-6 text-[13px] text-muted-foreground">
                          {harnessLabel(g.harness)}
                          {g.version ? <span className="font-mono text-[12px]"> {g.version}</span> : null}
                          {g.os ? ` · ${g.os}` : ''}
                        </p>
                      </div>
                      <div className="flex min-w-0 flex-wrap content-center gap-x-4 gap-y-1">
                        {g.models.slice(0, 4).map((m) => (
                          <span key={`${m.provider}/${m.model}`} className="inline-flex min-w-0 max-w-full items-baseline gap-1.5">
                            <RoutePath provider={m.provider} model={m.model} className="min-w-0" />
                            <span className="shrink-0 font-mono text-[12px] text-muted-foreground tabular">{formatNumber(m.calls)}</span>
                          </span>
                        ))}
                        {g.models.length > 4 ? <span className="text-[12px] text-muted-foreground">+{g.models.length - 4} more</span> : null}
                      </div>
                      <div className="grid content-center gap-1.5 md:text-right">
                        <span className="font-mono text-[13px] tabular">
                          {formatNumber(g.calls)} <span className="text-muted-foreground">calls</span>
                        </span>
                        <div className="h-1 overflow-hidden rounded-full bg-muted">
                          <div className={cn('h-full rounded-full', isSelected ? 'bg-signal' : 'bg-chart-2')} style={{ width: `${Math.max(3, (g.calls / top) * 100)}%` }} />
                        </div>
                        <span className="text-[12px] text-muted-foreground">
                          {formatCompact(g.tokens)} tok · {formatRelative(g.last)}
                        </span>
                      </div>
                    </button>
                  </li>
                )
              })}
            </ul>
          )}
        </div>
      )}
    </div>
  )
}

function EventStatus({ event, onDetails }: { event: RecentEvent; onDetails: () => void }) {
  if (event.status === 'complete') return <StatusDot tone="live" label="Complete" />
  return (
    <span className="inline-flex items-center gap-2">
      <StatusDot tone="warn" label={event.status} />
      <Button
        variant="ghost"
        size="sm"
        className="h-8 px-2 text-[12px] text-subtle md:h-6 md:px-1.5"
        onClick={onDetails}
        aria-label="Show error details"
        title={event.error_detail || event.error_class || 'Show error details'}
      >
        Details
      </Button>
    </span>
  )
}

function CompactionDetails({ event }: { event: RecentEvent }) {
  const reason = event.reason === 'worker_rotation' ? 'Worker rotation'
    : event.reason === 'rolling' ? 'Rolling summary' : 'Initial summary'
  const method = event.compaction_method === 'extractive_fallback' ? 'Excerpt fallback' : null
  const before = event.compaction_before_tokens
  const after = event.compaction_after_tokens
  return (
    <div className="grid gap-1 whitespace-normal text-[12px] text-muted-foreground tabular">
      <span>{reason}{method ? ` · ${method}` : ''}</span>
      {event.compaction_method === 'model_summary' && <span className="break-all">Summarized by: {event.compaction_summarizer || 'Not recorded'}</span>}
      {event.compaction_threshold != null && <span>Threshold: {Number(`${event.compaction_threshold}e2`)}%</span>}
      {before != null && <span>Est. tokens: {formatNumber(before)}{after != null ? ` → ${formatNumber(after)}` : ' before'}</span>}
    </div>
  )
}

function EventCard({ event, onClient, onDetails }: { event: RecentEvent; onClient: () => void; onDetails: () => void }) {
  const images = visionCount(event.model_reason)
  const reason = images ? event.model_reason : event.reason || event.model_reason || ''
  const tokens = event.input_tokens === null ? null : `${formatNumber(event.input_tokens)} / ${formatNumber(event.output_tokens)} tok`
  const cost = event.cost_usd === null ? (event.cost_basis === 'subscription' ? 'plan' : null) : formatUsd(event.cost_usd)
  return (
    <TableRow className="hover:bg-transparent">
      <TableCell className="grid gap-1.5 px-5 py-3 whitespace-normal">
        <div className="flex min-h-8 items-center justify-between gap-3">
          <span className="font-mono text-[12px] text-muted-foreground tabular">{formatTimestamp(event.ts)}</span>
          <EventStatus event={event} onDetails={onDetails} />
        </div>
        <button
          type="button"
          onClick={onClient}
          className="flex min-h-8 max-w-full items-center overflow-hidden rounded-sm text-left focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
          title="Filter by this client"
        >
          <ClientLabel machine={event.client_machine} harness={event.client_harness} version={event.client_version} os={event.client_os} />
        </button>
        <div className="min-w-0 overflow-hidden">
          <RoutePath provider={event.provider} model={event.model} />
        </div>
        <div className="flex flex-wrap gap-x-3 gap-y-1 font-mono text-[12px] text-muted-foreground tabular">
          <span>{KIND_LABEL[event.kind]}</span>
          {images > 0 ? <span className="text-primary">Vision · {images}</span> : null}
          {tokens ? <span>{tokens}</span> : null}
          {cost ? <span>{cost}</span> : null}
        </div>
        {event.kind === 'compaction' ? <CompactionDetails event={event} /> : reason ? <p className="truncate text-[13px] text-subtle">{reason}</p> : null}
      </TableCell>
    </TableRow>
  )
}

function EventRow({ event, onClient, onDetails }: { event: RecentEvent; onClient: () => void; onDetails: () => void }) {
  const images = visionCount(event.model_reason)
  const reason = images ? event.model_reason : event.reason || event.model_reason || ''
  return (
    <TableRow>
      <TableCell className="pl-5 font-mono text-[12px] text-muted-foreground tabular">{formatTimestamp(event.ts)}</TableCell>
      <TableCell className="overflow-hidden">
        <button
          type="button"
          onClick={onClient}
          className="flex max-w-full rounded-sm text-left hover:underline focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
          title="Filter by this client"
        >
          <ClientLabel machine={event.client_machine} harness={event.client_harness} version={event.client_version} os={event.client_os} />
        </button>
      </TableCell>
      <TableCell className="overflow-hidden">
        <RoutePath provider={event.provider} model={event.model} />
      </TableCell>
      <TableCell className="text-[13px] text-subtle">{KIND_LABEL[event.kind]}</TableCell>
      <TableCell className="overflow-hidden">
        {event.kind === 'compaction' ? <CompactionDetails event={event} /> : reason ? (
          <Tooltip>
            <TooltipTrigger asChild>
              <span className="flex items-center gap-2 text-[13px] text-subtle">
                {images > 0 && (
                  <span className="shrink-0 rounded-full bg-primary/10 px-2 py-0.5 text-xs font-medium text-primary">
                    Vision · {images} {images === 1 ? 'image' : 'images'}
                  </span>
                )}
                <span className="min-w-0">
                  {images > 0 && event.reason && <span className="block truncate">{event.reason}</span>}
                  <span className="block truncate">{reason}</span>
                </span>
              </span>
            </TooltipTrigger>
            <TooltipContent className="max-w-sm">
              {event.route ? <p>Lane: {event.route}</p> : null}
              {event.reason ? <p>Route: {event.reason}</p> : null}
              {event.model_reason ? <p>Model: {event.model_reason}</p> : null}
            </TooltipContent>
          </Tooltip>
        ) : (
          <span className="text-muted-foreground">—</span>
        )}
      </TableCell>
      <TableCell className="text-right font-mono text-[12px] tabular">
        {event.input_tokens === null ? '—' : `${formatNumber(event.input_tokens)} / ${formatNumber(event.output_tokens)}`}
      </TableCell>
      <TableCell className="text-right font-mono text-[12px] tabular">
        {event.cost_usd === null ? <span className="text-muted-foreground">{event.cost_basis === 'subscription' ? 'plan' : '—'}</span> : formatUsd(event.cost_usd)}
      </TableCell>
      <TableCell className="pr-5">
        <EventStatus event={event} onDetails={onDetails} />
      </TableCell>
    </TableRow>
  )
}

function FacetSelect({
  label,
  all,
  value,
  options,
  render,
  onChange,
}: {
  label: string
  all: string
  value: string | undefined
  options: { value: string; count: number }[]
  render: (v: string) => string
  onChange: (v: string | undefined) => void
}) {
  const current = value === undefined ? ALL : value === '' ? UNKNOWN : value
  const known = options.some((o) => (o.value === '' ? UNKNOWN : o.value) === current)
  return (
    <Select value={current} onValueChange={(v) => onChange(v === ALL ? undefined : v === UNKNOWN ? '' : v)}>
      <SelectTrigger size="sm" aria-label={label} className="[&_[data-count]]:hidden">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={ALL}>{all}</SelectItem>
        {!known && current !== ALL ? <SelectItem value={current}>{render(value ?? '')}</SelectItem> : null}
        {options.map((o) => (
          <SelectItem key={o.value || UNKNOWN} value={o.value || UNKNOWN}>
            {render(o.value)}
            <span data-count className="ml-auto pl-4 font-mono text-[12px] text-muted-foreground tabular">
              {formatNumber(o.count)}
            </span>
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

function PlainSelect({ label, value, onChange, options }: { label: string; value: string; onChange: (v: string) => void; options: [string, string][] }) {
  return (
    <Select value={value} onValueChange={onChange}>
      <SelectTrigger size="sm" aria-label={label}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {options.map(([v, text]) => (
          <SelectItem key={v} value={v}>
            {text}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}
