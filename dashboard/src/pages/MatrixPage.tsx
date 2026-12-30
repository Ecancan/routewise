import { useCallback, useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { ArrowDown, ArrowUp } from 'lucide-react'
import { api } from '@/api/client'
import type { MatrixModel, MatrixResponse } from '@/api/types'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { Empty } from '@/components/app/Empty'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { useProviderLabel } from '@/components/app/providers'
import { StatusDot } from '@/components/app/StatusDot'
import { formatRelative, plural } from '@/lib/format'
import { cn } from '@/lib/utils'
import { useSession } from '@/state/session-context'
import { usePolling } from '@/state/usePolling'

type SortKey = 'model' | 'cost' | 'burn' | string
type Use = 'pool' | 'fallback' | 'idle' | 'blocked'

const SOURCE_LABELS: Record<string, string> = {
  openrouter: 'OpenRouter',
  'design-arena': 'Design Arena',
  'artificial-analysis': 'Artificial Analysis',
}

const USE_LABELS: Record<Use, string> = {
  pool: 'Pool',
  fallback: 'Free fallback',
  idle: 'Not routed',
  blocked: 'Blocked',
}

export function MatrixPage() {
  const session = useSession()
  const fetchMatrix = useCallback(() => api.matrix(), [])
  const matrix = usePolling<MatrixResponse>(fetchMatrix, 60_000, false, session.expire)
  const [provider, setProvider] = useState('all')
  const label = useProviderLabel()
  const [sort, setSort] = useState<{ key: SortKey; desc: boolean }>({ key: 'general', desc: true })

  const data = matrix.data
  const workloads = data?.workloads ?? []
  const models = useMemo(() => data?.models ?? [], [data])
  const providers = useMemo(() => Array.from(new Set(models.map((m) => m.provider))), [models])

  const usageOf = useCallback(
    (m: MatrixModel): Use => {
      if (!m.available) return 'blocked'
      if (data?.routing_mode === 'subscription_pool' && data.pool_providers.includes(m.provider)) return 'pool'
      if (m.provider === 'openrouter' && m.free && data?.fallback_free_only) return 'fallback'
      return 'idle'
    },
    [data],
  )

  const rows = useMemo(() => {
    const value = (m: MatrixModel): number | string => {
      if (sort.key === 'model') return m.model.toLowerCase()
      if (sort.key === 'cost') return m.blended_usd_per_m ?? Number.POSITIVE_INFINITY
      if (sort.key === 'burn') return m.quota_cost ?? Number.POSITIVE_INFINITY
      return m.quality?.[sort.key] ?? -1
    }
    return models
      .filter((m) => provider === 'all' || m.provider === provider)
      .sort((a, b) => {
        const x = value(a)
        const y = value(b)
        const order = x < y ? -1 : x > y ? 1 : 0
        return sort.desc ? -order : order
      })
  }, [models, provider, sort])

  const toggleSort = (key: SortKey) =>
    // Scores read best-first; names, prices and burn read smallest-first.
    setSort((prev) => (prev.key === key ? { key, desc: !prev.desc } : { key, desc: !['model', 'cost', 'burn'].includes(key) }))

  const free = models.filter((m) => m.free).length
  const blocked = models.filter((m) => !m.available).length

  return (
    <>
      <PageHeader
        title="Capability matrix"
        description="How every reachable model ranks on each workload, what it costs and where the router uses it. Pool mode scores plans from these numbers"
        actions={
          data?.generated_at ? (
            <StatusDot
              tone={data.matrix_stale ? 'warn' : 'live'}
              label={`Built ${formatRelative(data.generated_at)}${data.matrix_refresh_running ? ' · refreshing' : data.matrix_stale ? ' · stale' : ''}`}
            />
          ) : null
        }
      />
      <div className="grid gap-3">
        <Panel
          title="Models by workload"
          description={
            models.length
              ? `${plural(models.length, 'model')} · ${free} free · ${blocked} blocked. Scores are percentiles: 80 means better than 80% of benchmarked models`
              : undefined
          }
          actions={
            providers.length > 1 ? (
              <ToggleGroup
                type="single"
                size="sm"
                variant="outline"
                value={provider}
                onValueChange={(v) => v && setProvider(v)}
                aria-label="Provider"
                className="shrink-0"
              >
                <ToggleGroupItem value="all" className="px-3 text-[13px]">
                  All
                </ToggleGroupItem>
                {providers.map((p) => (
                  <ToggleGroupItem key={p} value={p} className="px-3 text-[13px]">
                    {label(p)}
                  </ToggleGroupItem>
                ))}
              </ToggleGroup>
            ) : null
          }
          bodyClassName="p-0 pt-4"
        >
          {matrix.loading ? (
            <Empty>Loading</Empty>
          ) : models.length === 0 ? (
            <Empty>{matrix.error ?? 'No matrix on this host yet. Rebuild it from System'}</Empty>
          ) : (
            <Table className="min-w-[1010px] sm:min-w-[1120px]">
              <TableHeader>
                <TableRow className="hover:bg-transparent">
                  <SortHead label="Model" k="model" sort={sort} onSort={toggleSort} className="sticky left-0 z-10 w-[150px] bg-card pl-5 sm:w-[260px]" align="left" />
                  {workloads.map((w) => (
                    <SortHead key={w} label={capitalize(w)} k={w} sort={sort} onSort={toggleSort} />
                  ))}
                  <SortHead label="$ / M tokens" k="cost" sort={sort} onSort={toggleSort} title="Blended price per million tokens" />
                  <SortHead label="Plan burn" k="burn" sort={sort} onSort={toggleSort} title="How fast it uses a plan's quota, 0 lightest to 1 heaviest" />
                  <TableHead className="pr-5">Used for</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map((m) => {
                  const use = usageOf(m)
                  return (
                    <TableRow key={`${m.provider}/${m.model}`} className="group">
                      <TableCell className="sticky left-0 z-10 max-w-[150px] bg-card pl-5 sm:max-w-[260px] group-hover:bg-[color-mix(in_oklab,var(--muted)_50%,var(--card))]">
                        <div className="min-w-0 font-mono text-[13px] break-all sm:truncate sm:break-normal" title={m.model}>
                          {m.model}
                        </div>
                        <div className="text-[12px] text-muted-foreground">{label(m.provider)}</div>
                      </TableCell>
                      {workloads.map((w) => (
                        <ScoreCell key={w} value={m.quality?.[w]} estimated={m.imputed?.includes(w) ?? false} active={sort.key === w} />
                      ))}
                      <TableCell className="text-right font-mono text-[13px] tabular">
                        <Price model={m} />
                      </TableCell>
                      <TableCell className="text-right font-mono text-[13px] text-subtle tabular">
                        {m.quota_cost === undefined ? '—' : m.quota_cost.toFixed(2)}
                      </TableCell>
                      <TableCell className="pr-5">
                        <StatusDot tone={use === 'pool' ? 'live' : use === 'blocked' ? 'warn' : 'off'} label={USE_LABELS[use]} className="whitespace-nowrap" />
                        {use === 'blocked' && m.probe_error ? (
                          <div className="max-w-[180px] truncate text-[12px] text-muted-foreground" title={m.probe_error}>
                            {m.probe_error}
                          </div>
                        ) : null}
                      </TableCell>
                    </TableRow>
                  )
                })}
              </TableBody>
            </Table>
          )}
        </Panel>

        {models.length ? (
          <Panel title="How to read it">
            <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,1.4fr)]">
              <dl className="grid content-start gap-3 text-[13px]">
                <Legend
                  term={
                    <span className="flex gap-0.5" aria-hidden="true">
                      {[0.1, 0.3, 0.5, 0.7, 0.9].map((v) => (
                        <span key={v} className="h-4 w-3 rounded-[2px]" style={{ backgroundColor: heat(v) }} />
                      ))}
                    </span>
                  }
                >
                  Darker green, higher rank for that workload
                </Legend>
                <Legend term={<span className="font-mono text-muted-foreground">~62</span>}>Estimated, no benchmark covers this model yet</Legend>
                <Legend term={<StatusDot tone="live" label="Pool" />}>Picked by the subscription pool for new prompts</Legend>
                <Legend term={<StatusDot tone="off" label="Free fallback" />}>Only used when every plan fails and free fallback is on</Legend>
                <Legend term={<StatusDot tone="warn" label="Blocked" />}>Failed its live probe at the last build</Legend>
              </dl>
              <Table>
                <TableHeader>
                  <TableRow className="hover:bg-transparent">
                    <TableHead>Workload</TableHead>
                    <TableHead>Benchmark</TableHead>
                    <TableHead className="text-right">Ranked</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {workloads.map((w) => {
                    const b = data?.benchmarks?.[w]
                    const src = b ? parseSource(b.source) : null
                    return (
                      <TableRow key={w}>
                        <TableCell>{capitalize(w)}</TableCell>
                        <TableCell className="text-subtle">
                          {src ? (
                            <>
                              {src.source} <span className="font-mono text-[12px] text-muted-foreground">{src.test}</span>
                            </>
                          ) : (
                            '—'
                          )}
                        </TableCell>
                        <TableCell className="text-right font-mono text-[13px] text-subtle tabular">{b ? b.population : '—'}</TableCell>
                      </TableRow>
                    )
                  })}
                </TableBody>
              </Table>
            </div>
          </Panel>
        ) : null}
      </div>
    </>
  )
}

function SortHead({
  label,
  k,
  sort,
  onSort,
  className,
  align = 'right',
  title,
}: {
  label: string
  k: SortKey
  sort: { key: SortKey; desc: boolean }
  onSort: (k: SortKey) => void
  className?: string
  align?: 'left' | 'right'
  title?: string
}) {
  const active = sort.key === k
  const Arrow = sort.desc ? ArrowDown : ArrowUp
  return (
    <TableHead aria-sort={active ? (sort.desc ? 'descending' : 'ascending') : 'none'} className={cn(align === 'right' && 'text-right', className)}>
      <button
        type="button"
        title={title}
        onClick={() => onSort(k)}
        className={cn(
          'inline-flex items-center gap-1 rounded-sm transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none',
          align === 'right' && 'flex-row-reverse',
          active ? 'text-foreground' : 'text-muted-foreground',
        )}
      >
        {label}
        <Arrow aria-hidden="true" className={cn('size-3.5', active ? 'opacity-100' : 'opacity-0')} />
      </button>
    </TableHead>
  )
}

function ScoreCell({ value, estimated, active }: { value: number | undefined; estimated: boolean; active: boolean }) {
  if (value === undefined) return <TableCell className="text-right text-muted-foreground">—</TableCell>
  const score = Math.round(value * 100)
  return (
    <TableCell
      className={cn('text-right font-mono text-[13px] tabular', estimated ? 'text-muted-foreground' : 'text-foreground', active && 'font-medium')}
      // One hue, depth by rank: the matrix is the page's only coloured surface.
      style={{ backgroundColor: heat(value) }}
      title={estimated ? `${score}, estimated: no benchmark covers this model` : String(score)}
    >
      {estimated ? `~${score}` : score}
    </TableCell>
  )
}

function Price({ model }: { model: MatrixModel }) {
  if (model.free) return <span className="text-signal">Free</span>
  const usd = model.blended_usd_per_m
  if (usd === null || usd === undefined) return <span className="text-muted-foreground">—</span>
  const text = usd < 1 ? usd.toFixed(2) : usd < 10 ? usd.toFixed(1) : usd.toFixed(0)
  return <span className={model.cost_imputed ? 'text-muted-foreground' : undefined}>{`${model.cost_imputed ? '~' : ''}$${text}`}</span>
}

function Legend({ term, children }: { term: ReactNode; children: ReactNode }) {
  return (
    <div className="grid grid-cols-[96px_minmax(0,1fr)] items-center gap-3 sm:grid-cols-[112px_minmax(0,1fr)]">
      <dt className="flex items-center">{term}</dt>
      <dd className="text-subtle">{children}</dd>
    </div>
  )
}

function heat(value: number): string {
  return `color-mix(in oklab, var(--signal) ${Math.round(value * 34)}%, transparent)`
}

function capitalize(s: string): string {
  return s.charAt(0).toUpperCase() + s.slice(1)
}

/** `source=openrouter&benchmark_type=gpqa_diamond` → OpenRouter, gpqa_diamond. */
function parseSource(raw: string): { source: string; test: string } {
  const q = new URLSearchParams(raw)
  const source = q.get('source') ?? ''
  return { source: SOURCE_LABELS[source] ?? source, test: q.get('benchmark_type') ?? q.get('task_type') ?? '' }
}
