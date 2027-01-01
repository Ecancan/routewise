import type { RouteCandidate, RouteValue, RouterConfig } from '@/api/types'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Separator } from '@/components/ui/separator'
import { Switch } from '@/components/ui/switch'
import { CandidateList } from '@/components/app/CandidateList'
import { ConfigLoadState } from '@/components/app/ConfigLoadState'
import { Field, ToggleRow } from '@/components/app/Field'
import { NumberInput } from '@/components/app/NumberInput'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { MODEL_RE, ROUTED_PROVIDERS, candidatesValid } from '@/components/app/providers'
import { SaveBar } from '@/components/app/SaveBar'
import { useConfigEditor } from '@/state/config-context'
import { QuickActionProfile } from './routing/QuickActionProfile'
import { SubscriptionPriority } from './routing/SubscriptionPriority'

const KEYS = [
  'routing_mode',
  'decision_model',
  'decision_backends',
  'simple_economy',
  'simple_reset_affinity',
  'quick_action',
  'min_confidence',
  'routes',
  'budget_enabled',
  'premium_enabled',
  'allow_delegation',
  'fallback_free_only',
  'inference_timeout_seconds',
  'minimum_openrouter_balance_usd',
] as const satisfies readonly (keyof RouterConfig)[]

const list = (value: RouteValue | undefined): RouteCandidate[] => (value === undefined ? [] : Array.isArray(value) ? value : [value])

export function RoutingPage() {
  const editor = useConfigEditor(KEYS)
  const draft = editor.draft
  if (!draft) {
    return (
      <>
        <PageHeader title="Routes and decisions" />
        <Panel>
          <ConfigLoadState />
        </Panel>
      </>
    )
  }
  const set = <K extends (typeof KEYS)[number]>(key: K, value: RouterConfig[K]) => editor.update((prev) => ({ ...prev, [key]: value }))
  const setRoute = (name: string, items: RouteCandidate[], single: boolean) =>
    set('routes', { ...draft.routes, [name]: single ? items[0] : items })
  const quick = draft.quick_action ?? {}
  const quickEnabled = quick.enabled ?? true
  const quickProfile = quick.profile ?? 'auto-quick'
  const setQuick = (patch: Partial<{ enabled: boolean; profile: string }>) =>
    set('quick_action', { enabled: quickEnabled, profile: quickProfile, ...patch })

  const backends = (draft.decision_backends ?? [{ provider: 'openrouter', model: draft.decision_model }]) as RouteCandidate[]
  const subscription = list(draft.routes.subscription)
  const timeout = draft.inference_timeout_seconds ?? 120
  const timeoutError = !Number.isInteger(timeout) || timeout < 1 || timeout > 300
    ? 'Enter a whole number from 1 to 300' : null
  const invalid = timeoutError ?? (!MODEL_RE.test(draft.decision_model)
    ? 'Decision model id is not valid'
    : !candidatesValid(backends)
      ? 'Fix the highlighted model ids'
      : draft.min_confidence < 0 || draft.min_confidence > 1
        ? 'Minimum confidence is between 0 and 1'
        : null)

  return (
    <>
      <PageHeader
        title="Routes and decisions"
        description="How each new request is classified by Jev and where it may go. Saved changes apply to the next request, no restart"
      />
      <div className="grid gap-3 xl:grid-cols-2">
        <Panel title="Routing mode" description="Fixed routes follows your configured priorities. Subscription pool balances new prompts across eligible subscriptions.">
          <Select value={draft.routing_mode ?? 'legacy'} onValueChange={(v) => set('routing_mode', v)}>
            <SelectTrigger className="w-full" aria-label="Routing mode">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="subscription_pool">Subscription pool</SelectItem>
              <SelectItem value="legacy">Fixed routes</SelectItem>
            </SelectContent>
          </Select>
          <Separator className="my-4" />
          <ToggleRow
            title="Free-only fallback"
            description="When no subscription can serve, use live zero-price models only, never the paid budget model"
            control={<Switch checked={draft.fallback_free_only ?? false} onCheckedChange={(v) => set('fallback_free_only', v)} aria-label="Free-only fallback" />}
          />
          <ToggleRow
            title="Premium spending"
            description="Lift the OpenRouter price caps so quality decides on metered fallback, and allow metered direct OpenRouter model IDs. Leave off unless you want extra spend."
            control={<Switch checked={draft.premium_enabled} onCheckedChange={(v) => set('premium_enabled', v)} aria-label="Premium spending" />}
          />
          <ToggleRow
            title="Budget route"
            description="Weight the decision toward the cheapest adequate model: subscription ranking gives quota cost a strong weight, and the metered OpenRouter fallback shortlists the lowest-price model that clears the quality floor. Off keeps quality and stability first."
            control={<Switch checked={draft.budget_enabled ?? false} onCheckedChange={(v) => set('budget_enabled', v)} aria-label="Budget route" />}
          />
          <ToggleRow
            title="Delegation hints"
            description="Pass Jev's delegate or parallelise recommendation to the harness"
            control={<Switch checked={draft.allow_delegation ?? false} onCheckedChange={(v) => set('allow_delegation', v)} aria-label="Delegation hints" />}
          />
        </Panel>

        <Panel title="Decisions" description="The model that classifies prompts, and who answers when it is unavailable">
          <div className="grid gap-4">
            <div className="grid gap-4 sm:grid-cols-[1fr_160px]">
              <Field label="Jev decision model" error={MODEL_RE.test(draft.decision_model) ? null : 'Not a valid model id'}>
                {(id, describedBy) => (
                  <Input
                    id={id}
                    className="font-mono text-[13px]"
                    value={draft.decision_model}
                    aria-describedby={describedBy}
                    onChange={(e) => set('decision_model', e.target.value.trim())}
                  />
                )}
              </Field>
              <Field label="Minimum confidence" hint="Below this threshold, use the fallback policy">
                {(id, describedBy) => (
                  <NumberInput id={id} aria-describedby={describedBy} value={draft.min_confidence} step={0.05} onChange={(v) => set('min_confidence', v ?? 0)} />
                )}
              </Field>
            </div>
            <div className="grid gap-2">
              <p className="text-[13px] text-subtle">Decision backends, tried in order</p>
              <CandidateList
                name="Decision backend"
                items={backends}
                providers={ROUTED_PROVIDERS}
                onChange={(items) => set('decision_backends', items)}
              />
            </div>
          </div>
        </Panel>

        <Panel title="Subscription pool savings" description="Applies to Auto in Subscription pool mode. Fixed routes stay unchanged." className="xl:col-span-2">
          <ToggleRow
            title="Simple requests"
            description="Prefer lower quota use for greetings and test replies, and for simple general tasks when model confidence is low."
            control={<Switch checked={draft.simple_economy ?? true} onCheckedChange={(v) => set('simple_economy', v)} aria-label="Simple requests" />}
          />
          <ToggleRow
            title="Reconsider previous model"
            description="Let a new greeting or test reply switch models even in the same task. Requires Simple requests."
            control={<Switch checked={draft.simple_reset_affinity ?? true} onCheckedChange={(v) => set('simple_reset_affinity', v)} aria-label="Reconsider previous model" />}
          />
        </Panel>

        <Panel
          title="Quick actions"
          description="Applies to Auto in Subscription pool mode. A classified quick action — one direct action or fact such as switching something, reading a value or checking a status — is served by the fastest eligible model in the selected profile's active pool, chosen in one step without the second model-selection call. The request model stays auto; when the profile is off, empty or nothing in it is eligible, the request uses ordinary routing."
          className="xl:col-span-2"
        >
          <ToggleRow
            title="Quick actions"
            description="Let classified quick actions skip the quality-first ranking. Turn off to route them like any other request."
            control={<Switch checked={quickEnabled} onCheckedChange={(v) => setQuick({ enabled: v })} aria-label="Quick actions" />}
          />
          <Field
            label="Quick-action profile"
            hint="Enabled auto-* profiles. Change which models the profile serves in Models."
            className="max-w-sm pt-3"
          >
            {(id, describedBy) => (
              <QuickActionProfile id={id} describedBy={describedBy} value={quickProfile} disabled={editor.saving || !quickEnabled} onChange={(profile) => setQuick({ profile })} />
            )}
          </Field>
          <p className="pt-2 text-xs text-muted-foreground">
            Saved selection: <code>{quickEnabled ? quickProfile : 'off'}</code>. <a href="#/models" className="underline underline-offset-4">Manage profiles and pools in Models</a>
          </p>
        </Panel>

        {(draft.routing_mode ?? 'legacy') === 'legacy' && (
          <Panel
            title="Fixed routes"
            description="The first eligible model in this order serves the request. Each request is checked again for access, capabilities and limits."
            className="xl:col-span-2"
          >
            <SubscriptionPriority items={subscription} disabled={editor.saving} onChange={(items) => setRoute('subscription', items, false)} />
          </Panel>
        )}

        <Panel title="Inference timeout" description="Applies to every provider: the wait for the first meaningful response, then the maximum gap between progress updates. This is not a limit on total streaming time.">
          <Field label="Inference timeout (seconds)" hint="1–300 seconds. Default: 120. Connection setup has a separate limit." error={timeoutError} className="max-w-xs">
            {(id, describedBy) => <NumberInput id={id} integer strict min={1} max={300} value={timeout} aria-describedby={describedBy} onChange={(v) => set('inference_timeout_seconds', v ?? Number.NaN)} />}
          </Field>
        </Panel>

        <Panel title="OpenRouter balance floor" description="Below this balance the paid OpenRouter routes are skipped">
          <div className="max-w-48">
            <NumberInput
              aria-label="Minimum OpenRouter balance"
              value={draft.minimum_openrouter_balance_usd}
              step={0.01}
              suffix="USD"
              onChange={(v) => set('minimum_openrouter_balance_usd', v ?? 0)}
            />
          </div>
        </Panel>
      </div>
      <SaveBar dirty={editor.dirty} saving={editor.saving} onSave={() => void editor.save()} onDiscard={editor.discard} invalid={invalid} />
    </>
  )
}
