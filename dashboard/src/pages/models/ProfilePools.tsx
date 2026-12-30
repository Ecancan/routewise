import { useId, useState } from 'react'
import type { ReactNode } from 'react'
import { ArrowRight } from 'lucide-react'
import type { Options, Profile, ProfilePool, Profiles } from '@/api/orchestration'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { help, panel, selectClass, wrap } from '../orchestration/Presentation'
import { fullModelId, maxModels, maxPools, nameValid, poolIssue } from './profile-validation'

const defaultLabel = 'Dynamic default'
const pageSize = 12
const count = (n: number) => `${n} ${n === 1 ? 'model' : 'models'}`

interface Props {
  id: string
  aliases: string[]
  selectProfile: (id: string) => void
  picker: ReactNode
  newProfile: ReactNode
  saved: Profiles
  draft: Profiles
  setDraft: (next?: Profiles) => void
  options: Options
  busy: boolean
  resetControl: ReactNode
  save: (path: string, body: unknown, after?: () => void) => Promise<void>
}

export function ProfilePools({ saved, draft, setDraft, options, busy, save, resetControl, id, aliases, selectProfile, picker, newProfile }: Props) {
  const [selection, setSelection] = useState<Record<string, string>>({})
  const [query, setQuery] = useState('')
  const [limit, setLimit] = useState(pageSize)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [discard, setDiscard] = useState(false)
  const titleId = useId()
  const issueId = useId()
  const nameId = useId()
  const editorId = useId()
  const profile = draft[id] ?? { enabled: false }
  const pools = profile.pools ?? {}
  const poolIds = Object.keys(pools)
  const poolNames = poolIds.map(key => pools[key].name.trim() || 'Unnamed pool')
  const poolOptions = poolIds.map((key, index) => {
    const name = poolNames[index]
    const ambiguous = name === defaultLabel || poolNames.indexOf(name) !== poolNames.lastIndexOf(name)
    return <option key={key} value={key}>{name}{ambiguous ? ` (${key})` : ''}</option>
  })
  const selected = selection[id] && Object.hasOwn(pools, selection[id]) ? selection[id] : selection[id] === '' && !profile.strategy ? '' : profile.active_pool ?? ''
  const edited = Object.hasOwn(pools, selected) ? pools[selected] : undefined
  const active = saved[id]?.active_pool
  const savedPool = active ? saved[id]?.pools?.[active] : undefined
  const catalog = [...new Set(options.models.filter(fullModelId))]
  const matching = catalog.filter(model => model.toLowerCase().includes(query.trim().toLowerCase()))
  const members = new Set(edited?.models)
  const catalogIds = new Set(catalog)
  const dirty = JSON.stringify(saved) !== JSON.stringify(draft)
  const invalidProfile = Object.keys(draft).find(key => Object.values(draft[key]?.pools ?? {}).some(poolIssue))
  const admin = options.administrator

  function update(next: Profile) {
    if (admin && !busy) setDraft({ ...draft, [id]: next })
  }
  function updatePool(pool: ProfilePool) {
    update({ ...profile, pools: { ...pools, [selected]: pool } })
  }
  function clearSearch() {
    setQuery(''); setLimit(pageSize); setConfirmDelete(false)
  }
  function inspect(key: string) {
    setSelection({ ...selection, [id]: key })
    clearSearch()
  }
  function create(copy: boolean) {
    let number = 1
    while (Object.hasOwn(pools, `pool-${number}`)) number++
    const key = `pool-${number}`
    const base = copy ? 'Default copy' : 'Untitled pool'
    const names = new Set(Object.values(pools).map(pool => pool.name.trim()))
    let name = base
    for (let suffix = 2; names.has(name); suffix++) name = `${base} ${suffix}`
    update({ ...profile, pools: { ...pools, [key]: { name, models: copy ? catalog : [] } } })
    inspect(key)
    requestAnimationFrame(() => document.getElementById(nameId)?.focus())
  }
  function activate(key: string) {
    const { active_pool: previous, ...rest } = profile
    if (key !== (previous ?? '')) update(key ? { ...rest, active_pool: key } : rest)
  }
  function deletePool() {
    const nextPools = Object.fromEntries(Object.entries(pools).filter(([key]) => key !== selected))
    const { active_pool: previous, pools: _pools, ...rest } = profile
    update({ ...rest, ...(Object.keys(nextPools).length ? { pools: nextPools } : {}), ...(previous && previous !== selected ? { active_pool: previous } : {}) })
    inspect('')
    requestAnimationFrame(() => document.getElementById(editorId)?.focus())
  }

  return <form className={panel} aria-label="Profile model pools" onSubmit={e => {
    e.preventDefault()
    if (!admin || busy || !dirty || invalidProfile) return
    void save('profiles', draft, () => { setDraft(); setDiscard(false) })
  }}>
    <header className="flex flex-wrap items-start justify-between gap-3">
      <div className="space-y-1"><h2 className="text-lg font-medium">Auto profiles</h2><p className={help}>Choose a routing profile, then manage which models it can consider. Enabled profiles still need an eligible model.</p></div>
      {newProfile}
    </header>
    <fieldset disabled={busy} className="min-w-0 space-y-4">
      <div className="grid min-w-0 items-center gap-3 rounded-md border bg-muted/35 p-4 sm:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)_auto]">
        <label className="grid min-w-0 gap-1 text-sm">{admin ? 'Profile to edit' : 'Profile to inspect'}<select className={`${selectClass} font-mono`} value={id} onChange={e => { selectProfile(e.target.value); clearSearch() }}>{aliases.map(key => <option key={key}>{key}</option>)}</select></label>
        <ArrowRight aria-hidden="true" className="size-4 text-signal max-sm:rotate-90" strokeWidth={1.5} />
        <div className="min-w-0 space-y-1 text-sm"><p className="text-muted-foreground">Saved active pool</p><p aria-label="Saved active pool" role="status" className="font-medium wrap-anywhere">{savedPool ? `${savedPool.name} · ${count(savedPool.models.length)}` : defaultLabel}</p><p className={help}>{saved[id]?.enabled ? 'Enabled in saved policy' : 'Disabled in saved policy'}</p></div>
        <div className="min-w-0">{picker}</div>
      </div>
      {dirty && <p className={help}>Save or discard the profile draft before opening the model inspector.</p>}
      {admin && <label className="flex min-h-10 w-fit items-center gap-2 text-sm"><input type="checkbox" className="size-4 shrink-0 accent-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring" checked={profile.enabled} onChange={e => update({ ...profile, enabled: e.target.checked })} /> Enable {id}</label>}
      <div className="grid items-start gap-3 border-t pt-4 sm:grid-cols-2">
        <label className="grid min-w-0 gap-1 text-sm">Pool to {admin ? 'edit' : 'inspect'}<select id={editorId} className={selectClass} value={edited ? selected : ''} onChange={e => inspect(e.target.value)}>
          {!profile.strategy && <option value="">{defaultLabel}</option>}
          {poolOptions}
        </select></label>
        {admin && <label className="grid min-w-0 gap-1 text-sm">Draft active pool<select className={selectClass} value={profile.active_pool ?? ''} onChange={e => activate(e.target.value)}>
          {!profile.strategy && <option value="">{defaultLabel}</option>}
          {poolOptions}
        </select></label>}
      </div>
      <p className={help}>The dynamic default considers all eligible models at request time. Custom pools limit which models can be considered; they do not grant access.</p>
      {admin && <div className="flex flex-wrap gap-2">
        <Button type="button" variant="outline" disabled={poolIds.length >= maxPools} onClick={() => create(false)}>New pool</Button>
        <Button type="button" variant="outline" disabled={poolIds.length >= maxPools || !catalog.length || catalog.length > maxModels} onClick={() => create(true)}>Customize default</Button>
        {profile.active_pool && !profile.strategy && <Button type="button" variant="outline" onClick={() => activate('')}>Use dynamic default</Button>}
      </div>}
      {admin && <p className={help}>{poolIds.length >= maxPools ? 'This profile has reached its 32-pool limit.' : !catalog.length ? 'The model inventory is empty; there are no models to copy.' : catalog.length > maxModels ? 'The model inventory is too large to copy. Create a pool and select up to 2,048 models.' : 'Customize default copies the current model inventory into a new draft. It does not change the active pool.'}</p>}
      {edited && <div className="min-w-0 space-y-4 border-t pt-4">
        {admin ? <label className="grid max-w-sm gap-1 text-sm">Pool name<Input id={nameId} value={edited.name} aria-invalid={!nameValid(edited.name)} aria-describedby={poolIssue(edited) ? issueId : undefined} onChange={e => updatePool({ ...edited, name: e.target.value })} /></label> : <h3 className="text-sm font-medium wrap-anywhere">{edited.name}</h3>}
        {admin && poolIssue(edited) && <p id={issueId} className="text-sm text-destructive">{poolIssue(edited)}</p>}
        <div className="grid items-start gap-4 lg:grid-cols-2">
          <div className="min-w-0 space-y-2">
            <h3 id={titleId} className="text-sm font-medium">{admin ? 'Draft pool models' : 'Pool models'} · <span className="tabular-nums">{count(edited.models.length)}</span></h3>
            {edited.models.length ? <ul aria-label="Selected pool models" aria-describedby={titleId} className="max-h-80 divide-y overflow-y-auto border-y">{edited.models.map(model => <li key={model} className="flex min-w-0 items-center justify-between gap-2 py-2 text-sm">
              <span className={wrap}><code>{model}</code>{!catalogIds.has(model) && <span className="block text-xs text-subtle">Not in model inventory</span>}</span>
              {admin && <Button type="button" variant="ghost" size="sm" className="h-10 shrink-0 sm:h-8" aria-label={`Remove ${model}`} onClick={() => updatePool({ ...edited, models: edited.models.filter(m => m !== model) })}>Remove</Button>}
            </li>)}</ul> : <p className={help}>No models in this pool</p>}
          </div>
          {admin && <div className="min-w-0 space-y-2">
            <label className="grid gap-1 text-sm">Search model catalog<Input type="search" value={query} onChange={e => { setQuery(e.target.value); setLimit(pageSize) }} onKeyDown={e => { if (e.key === 'Enter') e.preventDefault() }} /></label>
            {matching.length ? <ul aria-label="Matching catalog models" className="max-h-80 divide-y overflow-y-auto border-y">{matching.slice(0, limit).map(model => <li key={model} className="flex min-w-0 items-center justify-between gap-2 py-2 text-sm">
              <code className={wrap}>{model}</code><Button type="button" variant="outline" size="sm" className="h-10 shrink-0 sm:h-8" aria-label={`Add ${model}`} disabled={members.has(model) || members.size >= maxModels} onClick={() => { if (!members.has(model)) updatePool({ ...edited, models: [...edited.models, model] }) }}>{members.has(model) ? 'Added' : 'Add'}</Button>
            </li>)}</ul> : <p role="status" className={help}>{catalog.length ? 'No matching models' : 'The model catalog is empty'}</p>}
            {matching.length > limit && <Button type="button" size="sm" variant="outline" onClick={() => setLimit(limit + pageSize)}>Show more models</Button>}
          </div>}
        </div>
        {admin && !(profile.strategy && profile.active_pool === selected) && (confirmDelete ? <div className="space-y-2"><p className={help}>{profile.active_pool === selected ? 'Deleting this pool returns the profile to the dynamic default when you save.' : 'This pool is removed when you save.'}</p><div className="flex flex-wrap gap-2"><Button type="button" variant="destructive" onClick={deletePool}>Confirm delete pool</Button><Button type="button" variant="outline" onClick={() => setConfirmDelete(false)}>Keep pool</Button></div></div> : <Button type="button" variant="outline" onClick={() => setConfirmDelete(true)}>Delete pool</Button>)}
      </div>}
      {admin && <div className="space-y-2 border-t pt-4">
        <p role="status" className={help}>{dirty ? 'Unsaved changes across Auto profiles' : 'No unsaved changes'}</p>
        {invalidProfile && <p className="text-sm text-destructive">Resolve invalid pools in {invalidProfile} before saving.</p>}
        <div className="flex flex-wrap gap-2"><Button disabled={!dirty || !!invalidProfile}>Save profiles</Button>
          {dirty && (discard ? <><Button type="button" variant="outline" onClick={() => { setDraft(); setSelection({}); clearSearch(); setDiscard(false) }}>Confirm discard changes</Button><Button type="button" variant="ghost" onClick={() => setDiscard(false)}>Keep changes</Button></> : <Button type="button" variant="outline" onClick={() => setDiscard(true)}>Discard changes</Button>)}
          {resetControl}
        </div>
      </div>}
    </fieldset>
  </form>
}
