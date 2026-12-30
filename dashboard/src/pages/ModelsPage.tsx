import { useId, useState } from 'react'
import { ArrowRight } from 'lucide-react'
import { profiles } from '@/api/orchestration'
import type { Catalog, Options, Orchestration, Profiles } from '@/api/orchestration'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { Textarea } from '@/components/ui/textarea'
import { PageHeader } from '@/components/app/PageHeader'
import { useSession } from '@/state/session-context'
import { Remove, help, panel, summary } from './orchestration/Presentation'
import { ProfileDialog } from './models/ProfileDialog'
import { ProfilePools } from './models/ProfilePools'
import { useWorkspace } from './orchestration/useWorkspace'

export function ModelsPage() {
  const { user } = useSession()
  if (!user || user.must_change_password) return null
  return <Workspace key={user.email} />
}

function Workspace() {
  const { orchestration, options, busy, error, save, remove, run, load } = useWorkspace('Models')
  return <div className="min-w-0 space-y-4">
    <PageHeader title="Models" description="Manage Auto profiles, their active pools, and policy for direct model requests." />
    {error && <p role="alert" className="rounded-md border p-3 text-sm text-destructive">{error}</p>}
    {orchestration && options ? <ModelEditor {...{ orchestration, options, busy, save, remove }} />
      : error || busy ? <Button disabled={busy} onClick={() => void run(load)}>Reload Models</Button>
      : <div role="status" className="space-y-3"><span className="sr-only">Loading Models…</span><Skeleton className="h-20 w-full" /><Skeleton className="h-48 w-full" /></div>}
  </div>
}

type Editor = Pick<ReturnType<typeof useWorkspace>, 'busy' | 'save' | 'remove'>
const split = (s: string) => [...new Set(s.split(/\s+/).filter(Boolean))]
const check = 'size-4 shrink-0 accent-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring'

function ModelEditor({ orchestration, options, save, remove, busy }: Editor & { orchestration: Orchestration; options: Options }) {
  const [profileDraft, setProfileDraft] = useState<Profiles>()
  const [selected, setSelected] = useState(profiles[0])
  const draft = profileDraft ?? orchestration.profiles
  const aliases = [...new Set([...profiles, ...Object.keys(draft)])]
  const id = aliases.includes(selected) ? selected : profiles[0]
  const unsaved = JSON.stringify(draft) !== JSON.stringify(orchestration.profiles)
  const dialog = { orchestration, options, save, busy, unsaved }
  return <div className="space-y-6">
    {!options.administrator && <p className={help}>Instance policy is read-only for this account.</p>}
    <ProfilePools {...{ id, aliases, options, busy, save }} selectProfile={setSelected} saved={orchestration.profiles} draft={draft} setDraft={setProfileDraft}
      picker={<ProfileDialog key={id} {...dialog} id={id} />}
      newProfile={options.administrator && <ProfileDialog {...dialog} />}
      resetControl={Object.keys(orchestration.profiles).length > 0 && <Remove label="Reset all profiles and pools" action={() => void remove('profiles', () => setProfileDraft(undefined))} />} />
    <div className="grid items-start gap-4 xl:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
      <DirectCatalog saved={orchestration.catalog} admin={options.administrator} {...{ busy, save, remove }} />
      <section className={panel} aria-labelledby="client-discovery-heading">
        <h2 id="client-discovery-heading" className="text-base font-medium">Client discovery</h2>
        <dl className="divide-y text-sm">
          <div className="space-y-1 pb-3"><dt className="text-muted-foreground">Saved policy</dt><dd>Direct catalog {orchestration.catalog.enabled === false ? 'off' : 'on'}</dd></div>
          <div className="space-y-1 py-3"><dt className="text-muted-foreground">Base alias</dt><dd><code>auto</code> is separate from named profiles and the direct catalog.</dd></div>
          <div className="space-y-1 pt-3"><dt className="text-muted-foreground">Observed client discovery</dt><dd>Not observed in this dashboard</dd></div>
        </dl>
        <p className={help}>Check <code>GET /v1/models</code> with the client’s credentials. A saved setting or pool member does not prove discovery or execution.</p>
      </section>
    </div>
    <a href="#/orchestration" className="inline-flex items-center gap-2 rounded-sm text-sm underline underline-offset-4">Manage agent assignments in Orchestration <ArrowRight aria-hidden="true" className="size-4" strokeWidth={1.5} /></a>
  </div>
}

function DirectCatalog({ saved, admin, busy, save, remove }: Editor & { saved: Catalog; admin: boolean }) {
  const heading = useId()
  const [draft, setDraft] = useState<{ enabled: boolean; restricted: boolean; allow: string; deny: string }>()
  const baseline = { enabled: saved.enabled ?? true, restricted: saved.allow !== undefined, allow: saved.allow?.join('\n') ?? '', deny: saved.deny?.join('\n') ?? '' }
  const values = draft ?? baseline
  const { enabled, restricted, allow, deny } = values
  const dirty = JSON.stringify(values) !== JSON.stringify(baseline)
  return <form className={panel} aria-labelledby={heading} onSubmit={e => {
    e.preventDefault()
    if (admin && !busy && dirty) void save('catalog', { enabled, ...(restricted ? { allow: split(allow) } : {}), deny: split(deny) }, () => setDraft(undefined))
  }}>
    <header className="space-y-1"><h2 id={heading} className="text-base font-medium">Direct catalog</h2>
      <p className={help}>Turning this off hides direct IDs from discovery and rejects direct requests, including cached IDs. It does not disable <code>auto</code> or eligible named Auto profiles.</p></header>
    <fieldset className="min-w-0 space-y-3" disabled={!admin || busy}>
      <label className="flex min-h-10 items-center gap-2 text-sm"><input className={check} type="checkbox" checked={enabled} onChange={e => setDraft({ ...values, enabled: e.target.checked })} /> Enable direct catalog</label>
      <details key={String(baseline.restricted || !!baseline.deny)} open={baseline.restricted || !!baseline.deny} className="border-t pt-2">
        <summary className={summary}>Visibility lists</summary>
        <div className="space-y-3 pb-2">
          <label className="flex min-h-10 items-center gap-2 text-sm"><input className={check} type="checkbox" checked={restricted} onChange={e => setDraft({ ...values, restricted: e.target.checked })} /> Use explicit allowlist</label>
          <p className={help}>Enter one model ID per line. Deny wins, and an empty explicit allowlist admits no model IDs. These lists still constrain named Auto candidates when direct requests are off.</p>
          <div className="grid gap-3 lg:grid-cols-2">
            {restricted && <label className="grid min-w-0 gap-1 text-sm">Allowed model IDs<Textarea className="font-mono" value={allow} onChange={e => setDraft({ ...values, allow: e.target.value })} /></label>}
            <label className="grid min-w-0 gap-1 text-sm">Denied model IDs<Textarea className="font-mono" value={deny} onChange={e => setDraft({ ...values, deny: e.target.value })} /></label>
          </div>
        </div>
      </details>
      {admin && <div className="space-y-2 border-t pt-3">
        <p className={help} role="status">{dirty ? 'Unsaved catalog changes' : `Saved catalog: ${baseline.enabled ? 'on' : 'off'}`}</p>
        <div className="flex flex-wrap gap-2"><Button disabled={!dirty}>Save catalog</Button>
          {dirty && <Button type="button" variant="ghost" onClick={() => setDraft(undefined)}>Discard catalog changes</Button>}
          <Remove label="Reset catalog" action={() => void remove('catalog', () => setDraft(undefined))} /></div>
      </div>}
    </fieldset>
  </form>
}
