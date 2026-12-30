import { useSession } from '@/state/session-context'
import { useCallback } from 'react'
import { RefreshCw } from 'lucide-react'
import { api } from '@/api/client'
import type { LimitsResponse, LimitWindow } from '@/api/types'
import { Button } from '@/components/ui/button'
import { Empty } from '@/components/app/Empty'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { PROVIDER_LABELS } from '@/components/app/providers'
import { StatusDot } from '@/components/app/StatusDot'
import { formatPercent, formatRelative } from '@/lib/format'
import { cn } from '@/lib/utils'
import { usePolling } from '@/state/usePolling'

export function LimitsPage() {
  const { user } = useSession()
  const fetchLimits = useCallback(() => api.limits(), [])
  const limits = usePolling<LimitsResponse>(fetchLimits, 300_000, false)
  const entries = Object.entries(limits.data ?? {}).filter(([, windows]) => windows && windows.length > 0)

  return (
    <>
      <PageHeader
        title="Limits"
        description="Usage windows each subscription reports right now. The pool steers away from a plan as it nears its limit"
        actions={user?.must_change_password === false ? (
          <Button variant="secondary" size="sm" onClick={() => void api.limits({ refresh: true }).then(() => limits.refresh()).catch(() => limits.refresh())}>
            <RefreshCw className="mr-1 h-3 w-3" /> Refresh
          </Button>
        ) : undefined}
      />
      {limits.loading ? (
        <Panel>
          <Empty>Loading</Empty>
        </Panel>
      ) : entries.length === 0 ? (
        <Panel>
          <Empty>{limits.error ?? 'No subscription reports limit windows yet'}</Empty>
        </Panel>
      ) : (
        <div className="grid gap-3 lg:grid-cols-2 2xl:grid-cols-3">
          {entries.map(([provider, windows]) => {
            const worst = Math.max(...windows.map((w) => w.used_percent ?? 0))
            return (
              <Panel
                key={provider}
                title={PROVIDER_LABELS[provider] ?? provider}
                actions={<StatusDot tone={worst >= 95 ? 'warn' : 'live'} label={worst >= 95 ? 'At limit' : 'Available'} />}
              >
                <ul className="grid gap-4">
                  {windows.map((w) => (
                    <WindowRow key={w.label} window={w} />
                  ))}
                </ul>
              </Panel>
            )
          })}
        </div>
      )}
    </>
  )
}

function WindowRow({ window: w }: { window: LimitWindow }) {
  const used = w.used_percent ?? 0
  return (
    <li className="grid gap-2">
      <div className="flex items-baseline justify-between gap-3">
        <span className="text-[13px]">{w.label}</span>
        <span className="font-mono text-[12px] text-muted-foreground tabular">
          {formatPercent(w.used_percent)}
          {w.reset_at ? ` · resets ${formatRelative(w.reset_at)}` : ''}
        </span>
      </div>
      <div className="h-1.5 overflow-hidden rounded-full bg-muted" role="meter" aria-valuenow={used} aria-valuemin={0} aria-valuemax={100} aria-label={w.label}>
        <div
          className={cn('h-full origin-left rounded-full', used >= 90 ? 'bg-warn' : used >= 60 ? 'bg-subtle' : 'bg-signal')}
          style={{ transform: `scaleX(${Math.min(100, Math.max(0, used)) / 100})` }}
        />
      </div>
    </li>
  )
}
