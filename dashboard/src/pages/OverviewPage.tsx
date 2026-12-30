import { useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { Area, AreaChart, Bar, BarChart, CartesianGrid, Cell, XAxis, YAxis } from 'recharts'
import type { StatsResponse } from '@/api/types'
import { ChartContainer, ChartTooltip, ChartTooltipContent } from '@/components/ui/chart'
import type { ChartConfig } from '@/components/ui/chart'
import { Skeleton } from '@/components/ui/skeleton'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { Empty } from '@/components/app/Empty'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { RoutePath } from '@/components/app/RoutePath'
import { formatCompact, formatDayLabel, formatNumber, formatRelative, formatUsd, isoDay } from '@/lib/format'
import type { PollResult } from '@/state/usePolling'

const chartConfig = {
  events: { label: 'Requests', color: 'var(--chart-2)' },
  known_cost: { label: 'Reported spend', color: 'var(--chart-1)' },
} satisfies ChartConfig

type Metric = 'events' | 'known_cost'

export function OverviewPage({ stats }: { stats: PollResult<StatsResponse> }) {
  const [metric, setMetric] = useState<Metric>('events')
  const [today] = useState(() => new Date())
  const data = stats.data
  const totals = data?.totals

  const series = useMemo(() => {
    const byDay = new Map((data?.daily ?? []).map((row) => [row.day, row]))
    const points: { day: string; events: number; known_cost: number; today: boolean }[] = []
    for (let i = 29; i >= 0; i -= 1) {
      const d = new Date(today)
      d.setDate(today.getDate() - i)
      const key = isoDay(d)
      const row = byDay.get(key)
      points.push({ day: key, events: row?.events ?? 0, known_cost: Number(row?.known_cost ?? 0), today: i === 0 })
    }
    return points
  }, [data?.daily, today])

  const models = useMemo(
    () => (data?.models ?? []).filter((m) => m.kind === 'inference').sort((a, b) => b.calls - a.calls).slice(0, 8),
    [data?.models],
  )
  const topCalls = Math.max(1, ...models.map((m) => m.calls))
  const periodTotal = series.reduce((sum, p) => sum + p[metric], 0)

  if (stats.loading) return <OverviewSkeleton />
  if (stats.error && !data) {
    return (
      <>
        <PageHeader title="Overview" />
        <Panel>
          <Empty>{stats.error}</Empty>
        </Panel>
      </>
    )
  }

  const identity = data?.identity
  const last = data?.latest_success

  return (
    <>
      <PageHeader
        title="Overview"
        description="What Routewise actually sent when a harness asked for auto, and what it reportedly cost"
      />

      <section aria-label="Totals" className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <Stat label="Model calls" value={formatNumber(totals?.calls)} sub="All time" />
        <Stat label="Reported spend" value={formatUsd(totals?.known_cost)} sub="Lower bound, plans report no price" />
        <Stat label="Jev decisions" value={formatNumber(totals?.decisions)} sub="Route and model choices" />
        <Stat
          label="Tokens"
          value={formatCompact((totals?.input_tokens ?? 0) + (totals?.output_tokens ?? 0))}
          sub={`${formatCompact(totals?.input_tokens)} in · ${formatCompact(totals?.output_tokens)} out`}
        />
      </section>

      <section className="mt-3 grid gap-3 xl:grid-cols-[minmax(0,2fr)_minmax(320px,1fr)]">
        <Panel
          title={metric === 'events' ? 'Requests per day' : 'Reported spend per day'}
          description={
            metric === 'events'
              ? `${formatNumber(periodTotal)} in the last 30 days`
              : `${formatUsd(periodTotal)} in the last 30 days`
          }
          actions={
            <ToggleGroup
              type="single"
              size="sm"
              variant="outline"
              value={metric}
              onValueChange={(v) => v && setMetric(v as Metric)}
              aria-label="Chart metric"
            >
              <ToggleGroupItem value="events" className="px-3 text-[13px]">
                Requests
              </ToggleGroupItem>
              <ToggleGroupItem value="known_cost" className="px-3 text-[13px]">
                Spend
              </ToggleGroupItem>
            </ToggleGroup>
          }
          bodyClassName="pt-4"
        >
          <ChartContainer config={chartConfig} className="aspect-auto h-[300px] w-full">
            {metric === 'events' ? (
              <BarChart data={series} margin={{ left: 0, right: 0, top: 8, bottom: 0 }}>
                <CartesianGrid vertical={false} strokeDasharray="0" stroke="var(--border)" />
                <XAxis
                  dataKey="day"
                  tickLine={false}
                  axisLine={false}
                  tickMargin={8}
                  minTickGap={32}
                  tickFormatter={formatDayLabel}
                  className="font-mono"
                />
                <YAxis width={40} tickLine={false} axisLine={false} tickFormatter={(v: number) => formatCompact(v)} className="font-mono" />
                <ChartTooltip cursor={{ fill: 'var(--muted)' }} content={<ChartTooltipContent labelFormatter={(v) => formatDayLabel(String(v))} />} />
                <Bar dataKey="events" radius={[3, 3, 0, 0]} maxBarSize={18}>
                  {series.map((point) => (
                    <Cell key={point.day} fill={point.today ? 'var(--chart-1)' : 'var(--chart-2)'} />
                  ))}
                </Bar>
              </BarChart>
            ) : (
              <AreaChart data={series} margin={{ left: 0, right: 0, top: 8, bottom: 0 }}>
                <defs>
                  <linearGradient id="spend-fill" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stopColor="var(--chart-1)" stopOpacity={0.22} />
                    <stop offset="100%" stopColor="var(--chart-1)" stopOpacity={0} />
                  </linearGradient>
                </defs>
                <CartesianGrid vertical={false} stroke="var(--border)" />
                <XAxis dataKey="day" tickLine={false} axisLine={false} tickMargin={8} minTickGap={32} tickFormatter={formatDayLabel} className="font-mono" />
                <YAxis width={56} tickLine={false} axisLine={false} tickFormatter={(v: number) => formatUsd(v, 2)} className="font-mono" />
                <ChartTooltip
                  content={
                    <ChartTooltipContent
                      labelFormatter={(v) => formatDayLabel(String(v))}
                      formatter={(value) => <span className="font-mono tabular">{formatUsd(Number(value))}</span>}
                    />
                  }
                />
                <Area dataKey="known_cost" type="monotone" stroke="var(--chart-1)" strokeWidth={1.5} fill="url(#spend-fill)" />
              </AreaChart>
            )}
          </ChartContainer>
        </Panel>

        <Panel title="Routed models" description="Completed calls, all time" bodyClassName="pt-4">
          {models.length === 0 ? (
            <Empty>No routed calls yet</Empty>
          ) : (
            <ol className="grid gap-3.5">
              {models.map((row, index) => (
                <li key={`${row.provider}/${row.model}`} className="grid min-w-0 gap-1.5">
                  <div className="flex min-w-0 items-baseline justify-between gap-3">
                    <RoutePath provider={row.provider} model={row.model} className="min-w-0 flex-1" />
                    <span className="shrink-0 font-mono text-[12px] text-muted-foreground tabular">{formatNumber(row.calls)}</span>
                  </div>
                  <div className="h-1 overflow-hidden rounded-full bg-muted">
                    <div
                      className={index === 0 ? 'h-full rounded-full bg-signal' : 'h-full rounded-full bg-chart-2'}
                      style={{ width: `${Math.max(2, (row.calls / topCalls) * 100)}%` }}
                    />
                  </div>
                </li>
              ))}
            </ol>
          )}
        </Panel>
      </section>

      <section aria-label="Router identity" className="mt-3 grid gap-px overflow-hidden rounded-xl border bg-border sm:grid-cols-2 lg:grid-cols-4">
        <Fact label="Machine" value={identity?.machine && identity.machine !== '—' ? identity.machine : identity?.hostname ?? '—'} />
        <Fact label="Routing mode" value={identity?.routing_mode === 'subscription_pool' ? 'Subscription pool' : 'Fixed routes'} />
        <Fact label="Visible model" value={<span className="font-mono">auto</span>} />
        <Fact
          label={last ? `Last completed ${formatRelative(last.ts)}` : 'Last completed'}
          value={last ? <RoutePath provider={last.provider} model={last.model} /> : 'Nothing yet'}
        />
      </section>

      <p className="mt-6 text-[12px] text-muted-foreground">
        Auto sends up to the first 4,000 characters of each new message to Jev on OpenRouter to choose a route. Keep
        confidential prompts off auto. Only metadata is stored: session hash, provider, model, tokens and cost
      </p>
    </>
  )
}

function Stat({ label, value, sub }: { label: string; value: string; sub: string }) {
  return (
    <div className="rounded-xl border bg-card px-5 py-4">
      <p className="text-[13px] text-subtle">{label}</p>
      <p className="mt-2 font-mono text-[28px] leading-8 font-medium tracking-[-0.02em] tabular">{value}</p>
      <p className="mt-2 text-[12px] leading-4 text-muted-foreground">{sub}</p>
    </div>
  )
}

function Fact({ label, value }: { label: string; value: ReactNode }) {
  return (
    <div className="min-w-0 bg-card px-5 py-4">
      <p className="text-[12px] text-muted-foreground">{label}</p>
      <div className="mt-1.5 truncate text-[14px]">{value}</div>
    </div>
  )
}

function OverviewSkeleton() {
  return (
    <div aria-busy="true">
      <Skeleton className="mb-8 h-9 w-48" />
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        {[0, 1, 2, 3].map((i) => (
          <Skeleton key={i} className="h-[116px] rounded-xl" />
        ))}
      </div>
      <Skeleton className="mt-3 h-[380px] rounded-xl" />
    </div>
  )
}
