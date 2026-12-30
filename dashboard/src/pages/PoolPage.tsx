import type { PoolSettings, RouterConfig, RoutedProvider } from '@/api/types'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Plus, X } from 'lucide-react'
import { ConfigLoadState } from '@/components/app/ConfigLoadState'
import { Field } from '@/components/app/Field'
import { NumberInput } from '@/components/app/NumberInput'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { providerLabel } from '@/components/app/providers'
import { useConfig } from '@/state/config-context'
import { SaveBar } from '@/components/app/SaveBar'
import { useConfigEditor } from '@/state/config-context'

const KEYS = ['pool', 'matrix_refresh'] as const satisfies readonly (keyof RouterConfig)[]
const POOL_PROVIDERS: RoutedProvider[] = ['openai-codex', 'anthropic', 'opencode-go', 'opencode-console']

// Mirrors pool.DEFAULTS so an empty field shows what the router will use.
const DEFAULTS = {
  share_alpha: 0.6,
  share_prior_tokens: 20000,
  limit_used_soft: 0.6,
  limit_used_hard: 0.95,
  limit_alpha: 0.8,
  pace_alpha: 0.15,
  recency_window: 8,
  recency_penalty: 0.03,
  imputed_penalty: 0.05,
  shortlist_size: 5,
  per_subscription: 2,
} as const
const COST_DEFAULTS = { simple: 0.35, moderate: 0.15, hard: 0.03 } as const

const TUNING: { key: keyof typeof DEFAULTS; label: string; hint: string; integer?: boolean; percent?: boolean }[] = [
  { key: 'shortlist_size', label: 'Shortlist size', hint: 'Candidates Jev chooses from', integer: true },
  { key: 'per_subscription', label: 'Per subscription', hint: 'Shortlist slots one plan may take', integer: true },
  { key: 'limit_used_soft', label: 'Limit penalty starts', hint: 'Window usage where a plan starts losing score', percent: true },
  { key: 'limit_used_hard', label: 'Limit cut-off', hint: 'At or above this a plan is skipped', percent: true },
  { key: 'share_alpha', label: 'Share penalty', hint: 'Per unit of share above target' },
  { key: 'share_prior_tokens', label: 'Share smoothing', hint: 'Tokens of prior so a cold ledger stays calm', integer: true },
  { key: 'limit_alpha', label: 'Limit penalty', hint: 'Weight of real window usage' },
  { key: 'pace_alpha', label: 'Pace penalty', hint: 'Weight of burning faster than on pace' },
  { key: 'recency_window', label: 'Recency window', hint: 'Recent picks remembered', integer: true },
  { key: 'recency_penalty', label: 'Recency penalty', hint: 'Nudge away from the same model' },
  { key: 'imputed_penalty', label: 'Imputed score penalty', hint: 'Prefer measured benchmark scores' },
]

export function PoolPage() {
  const editor = useConfigEditor(KEYS)
  const draft = editor.draft
  const customProviders = useConfig().config?.custom_providers
  if (!draft) {
    return (
      <>
        <PageHeader title="Subscription pool" />
        <Panel>
          <ConfigLoadState />
        </Panel>
      </>
    )
  }
  const pool: PoolSettings = draft.pool ?? {}
  const setPool = (patch: Partial<PoolSettings>) => editor.update((prev) => ({ ...prev, pool: { ...prev.pool, ...patch } }))
  const subs = pool.subscriptions ?? []
  const shares = pool.target_share ?? {}
  // Custom APIs are added on their own page; here they can be re-weighted like any plan.
  const customLabels = Object.fromEntries((customProviders ?? []).map((c) => [c.id, c.label]))
  const poolOptions: RoutedProvider[] = [
    ...POOL_PROVIDERS,
    ...(customProviders ?? []).map((c) => c.id as RoutedProvider),
    ...subs.map((s) => s.provider).filter((p) => p.startsWith('custom-') && !(customProviders ?? []).some((c) => c.id === p)),
  ]
  const shareSum = Object.values(shares).reduce((sum, v) => sum + v, 0)
  const maxAge = draft.matrix_refresh?.max_age_seconds ?? 86400

  const setSubs = (next: typeof subs) => {
    const providers = new Set(next.map((s) => s.provider))
    const nextShares: Record<string, number> = {}
    for (const p of providers) nextShares[p] = shares[p] ?? 0
    setPool({ subscriptions: next, target_share: nextShares })
  }
  const evenSplit = () => {
    const providers = Array.from(new Set(subs.map((s) => s.provider)))
    const each = Math.floor((1 / providers.length) * 10000) / 10000
    const out: Record<string, number> = {}
    providers.forEach((p, i) => {
      out[p] = i === providers.length - 1 ? Number((1 - each * (providers.length - 1)).toFixed(4)) : each
    })
    setPool({ target_share: out })
  }

  const soft = pool.limit_used_soft ?? DEFAULTS.limit_used_soft
  const hard = pool.limit_used_hard ?? DEFAULTS.limit_used_hard
  const invalid =
    subs.length > 0 && Math.abs(shareSum - 1) > 0.01
      ? `Target shares add up to ${Math.round(shareSum * 100)}%, they must add up to 100%`
      : soft > hard
        ? 'Limit penalty must start below the cut-off'
        : null

  return (
    <>
      <PageHeader
        title="Subscription pool"
        description="In pool mode every new prompt is scored across these plans: quality, cost for the difficulty, share against target and live limit usage"
      />
      <div className="grid gap-3">
        <Panel
          title="Plans in the pool"
          description="Each plan and the share of traffic it should carry over a day"
          actions={
            <Button variant="ghost" size="sm" onClick={evenSplit} disabled={subs.length === 0}>
              Split evenly
            </Button>
          }
        >
          <div className="grid gap-2">
            {subs.map((sub, index) => (
              <div key={index} className="grid grid-cols-[minmax(0,1fr)_7rem_auto] items-center gap-2 pb-2 sm:flex sm:flex-wrap sm:pb-0">
                <Select value={sub.provider} onValueChange={(v) => setSubs(subs.map((s, i) => (i === index ? { ...s, provider: v as RoutedProvider } : s)))}>
                  <SelectTrigger className="col-span-2 w-full sm:w-48" aria-label={`Plan ${index + 1}`}>
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {poolOptions.map((p) => (
                      <SelectItem key={p} value={p}>
                        {providerLabel(p, customLabels)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                <Input
                  aria-label={`Credential ${index + 1}`}
                  className="row-start-2 font-mono text-[13px] sm:w-48"
                  placeholder="credential"
                  value={sub.credential ?? ''}
                  onChange={(e) => setSubs(subs.map((s, i) => (i === index ? { ...s, credential: e.target.value.trim() || undefined } : s)))}
                />
                <div className="row-start-2 sm:w-32">
                  <NumberInput
                    aria-label={`Target share ${index + 1}`}
                    value={shares[sub.provider] === undefined ? undefined : Math.round(shares[sub.provider] * 1000) / 10}
                    suffix="%"
                    onChange={(v) => setPool({ target_share: { ...shares, [sub.provider]: (v ?? 0) / 100 } })}
                  />
                </div>
                <Button variant="ghost" size="icon-sm" className="col-start-3 row-start-1" aria-label={`Remove plan ${index + 1}`} onClick={() => setSubs(subs.filter((_, i) => i !== index))}>
                  <X />
                </Button>
              </div>
            ))}
            <div className="flex items-center justify-between pt-1">
              <Button
                variant="ghost"
                size="sm"
                className="text-subtle"
                disabled={subs.length >= poolOptions.length}
                onClick={() => {
                  const free = poolOptions.find((p) => !subs.some((s) => s.provider === p)) ?? 'openai-codex'
                  setSubs([...subs, { provider: free, credential: free }])
                }}
              >
                <Plus /> Add plan
              </Button>
              <span className={shareSum && Math.abs(shareSum - 1) > 0.01 ? 'font-mono text-[12px] text-destructive' : 'font-mono text-[12px] text-muted-foreground'}>
                Total {Math.round(shareSum * 1000) / 10}%
              </span>
            </div>
          </div>
        </Panel>

        <Panel title="Scoring" description="Empty fields use the router default shown in grey">
          <div className="grid gap-x-6 gap-y-5 sm:grid-cols-2 xl:grid-cols-4">
            {TUNING.map((t) => (
              <Field key={t.key} label={t.label} hint={t.hint}>
                {(id, describedBy) => (
                  <NumberInput
                    id={id}
                    aria-describedby={describedBy}
                    integer={t.integer}
                    suffix={t.percent ? '%' : undefined}
                    placeholder={String(t.percent ? DEFAULTS[t.key] * 100 : DEFAULTS[t.key])}
                    value={pool[t.key] === undefined ? undefined : t.percent ? Math.round((pool[t.key] as number) * 1000) / 10 : (pool[t.key] as number)}
                    onChange={(v) => setPool({ [t.key]: v === undefined ? undefined : t.percent ? v / 100 : v })}
                  />
                )}
              </Field>
            ))}
          </div>
        </Panel>

        <div className="grid gap-3 lg:grid-cols-2">
          <Panel title="Cost weight by difficulty" description="How much plan burn matters; easy prompts should not spend expensive quota">
            <div className="grid gap-4 sm:grid-cols-3">
              {(['simple', 'moderate', 'hard'] as const).map((level) => (
                <Field key={level} label={level[0].toUpperCase() + level.slice(1)}>
                  {(id) => (
                    <NumberInput
                      id={id}
                      placeholder={String(COST_DEFAULTS[level])}
                      value={pool.cost_weight?.[level]}
                      onChange={(v) => {
                        const next = { ...pool.cost_weight }
                        if (v === undefined) delete next[level]
                        else next[level] = v
                        setPool({ cost_weight: next })
                      }}
                    />
                  )}
                </Field>
              ))}
            </div>
          </Panel>
          <Panel title="Capability matrix" description="Benchmark and price table the pool scores against">
            <div className="grid gap-4 sm:grid-cols-2">
              <Field label="Matrix file" hint="Relative to the var directory">
                {(id, describedBy) => (
                  <Input
                    id={id}
                    aria-describedby={describedBy}
                    className="font-mono text-[13px]"
                    value={pool.matrix ?? ''}
                    placeholder="capability_matrix.json"
                    onChange={(e) => setPool({ matrix: e.target.value.trim() || undefined })}
                  />
                )}
              </Field>
              <Field label="Rebuild when older than" hint="0 turns automatic rebuilds off">
                {(id, describedBy) => (
                  <NumberInput
                    id={id}
                    aria-describedby={describedBy}
                    value={Math.round((maxAge / 3600) * 10) / 10}
                    suffix="h"
                    onChange={(v) => editor.update((prev) => ({ ...prev, matrix_refresh: { max_age_seconds: Math.round((v ?? 0) * 3600) } }))}
                  />
                )}
              </Field>
            </div>
          </Panel>
        </div>
      </div>
      <SaveBar dirty={editor.dirty} saving={editor.saving} onSave={() => void editor.save()} onDiscard={editor.discard} invalid={invalid} />
    </>
  )
}
