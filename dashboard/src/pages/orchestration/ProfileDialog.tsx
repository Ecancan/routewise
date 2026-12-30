import { useState } from 'react'
import { api } from '@/api/client'
import { profiles, type Options, type Orchestration, type Profile, type ProfilePool, type OrchestrationMatrixRow } from '@/api/orchestration'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Dialog, DialogTrigger, DialogContent, DialogTitle, DialogDescription } from '@/components/ui/dialog'
import { usePolling } from '@/state/usePolling'
import { useSession } from '@/state/session-context'
import { selectClass, help } from './Presentation'
import { fullModelId, maxModels, maxPools, poolIssue } from './profile-validation'

type Props = { id?: string; orchestration: Orchestration; options: Options; busy: boolean; unsaved: boolean; save: (path: string, body: unknown, after?: () => void) => Promise<void> }
const ranking: Record<string, string> = {
  'auto-fast':'Speed', 'auto-quality':'General quality', 'auto-economy':'Lower cost', 'auto-coding':'Coding',
  'auto-reasoning':'Reasoning', 'auto-worker':'Agent tasks, coding, speed and cost', 'auto-orchestrator':'Reasoning, agent tasks, quality and tools',
}
const scores = [['general', 'General'], ['coding', 'Coding'], ['reasoning', 'Reasoning'], ['agentic', 'Agentic']]
const columns = 'sm:grid-cols-[minmax(0,1fr)_repeat(6,3.5rem)] md:grid-cols-[minmax(0,1fr)_repeat(6,4.5rem)]'
const capability = (value?: boolean) => value === undefined ? '—' : value ? 'Yes' : 'No'

export function ProfileDialog(props: Props) {
  const [open,setOpen] = useState(false)
  const {id,orchestration,busy,unsaved}=props
  const p=id && orchestration.profiles[id] || undefined
  const pool=p?.active_pool && p.pools?.[p.active_pool]
  return <Dialog open={open} onOpenChange={setOpen}>
    <DialogTrigger asChild><Button type="button" size="sm" variant={id?'outline':'default'} disabled={busy||unsaved} aria-label={id?`Models for ${id}`:'New profile'} className="max-w-full">
      {id?<span className="truncate">{pool?`${pool.name} · ${pool.models.length}`:'Dynamic default'} · Models</span>:'New profile'}
    </Button></DialogTrigger>
    {open && <Picker {...props} close={()=>setOpen(false)} />}
  </Dialog>
}
function Picker({id,orchestration,options,busy,save,close}:Props & {close:()=>void}) {
  const session=useSession()
  const matrix=usePolling(api.matrix,60000,true,session.expire)
  const metrics=new Map<string, OrchestrationMatrixRow>(matrix.data?.models?.map(m=>[`${m.provider}/${m.model}`,m]))
  const original=id?orchestration.profiles[id]:undefined
  const custom=!id||!!original?.strategy
  const [alias,setAlias]=useState(id??'auto-')
  const [strategy,setStrategy]=useState(original?.strategy??'auto-quality')
  const [enabled,setEnabled]=useState(original?.enabled??!id)
  const savedPools=original?.pools??{}
  const savedPool=original?.active_pool ? savedPools[original.active_pool] : undefined
  let n=1
  while(Object.hasOwn(savedPools,`pool-${n}`))n++
  const newKey=`pool-${n}`
  const [key,setKey]=useState(original?.active_pool??(custom ? newKey : ''))
  const [pools,setPools]=useState(savedPools)
  const pool=pools[key]??{ name:'My pool', models:[] }
  const members=pool.models
  const writablePool=key ? pool : pools[newKey]??pool
  const [query,setQuery]=useState('')
  const [provider,setProvider]=useState('')
  const [only,setOnly]=useState(false)
  const [candidatesOnly,setCandidatesOnly]=useState(false)
  const [limit,setLimit]=useState(50)
  const [remove,setRemove]=useState(false)
  const [discard,setDiscard]=useState(false)
  const admin=options.administrator
  const duplicate=!id&&(profiles.includes(alias)||Object.hasOwn(orchestration.profiles,alias))
  const invalid=!/^auto-[a-z0-9]+(-[a-z0-9]+)*$/.test(alias)||alias.length>64
  const catalog=new Set(options.models.filter(fullModelId))
  const all=[...new Set([...catalog,...(savedPool?.models??[]),...members])]
  const providers=[...new Set(all.map(m=>m.split('/')[0]))].sort()
  const chosen=new Set(members)
  const savedMembers=new Set(savedPool?.models)
  const catalogIssue=(m: string) => !catalog.has(m) ? 'Not in current catalog' : orchestration.catalog.enabled===false || orchestration.catalog.deny?.includes(m) || (orchestration.catalog.allow&&!orchestration.catalog.allow.includes(m)) ? 'Blocked by catalog' : metrics.get(m)?.available===false ? 'Unavailable in matrix' : ''
  const preview=(m: string) => (!savedPool || savedMembers.has(m)) && !catalogIssue(m)
  const rows=all.filter(m=>(!provider||m.startsWith(`${provider}/`))&&(!only||chosen.has(m))&&(!candidatesOnly||preview(m))&&m.toLowerCase().includes(query.trim().toLowerCase()))
  const dynamic=!key
  const dirty=alias!==(id??'auto-') || strategy!==(original?.strategy??'auto-quality') || enabled!==(original?.enabled??!id) || key!==(original?.active_pool??(custom?newKey:'')) || JSON.stringify(pools)!==JSON.stringify(savedPools)
  const issue=duplicate?'This profile ID is already in use.':invalid?'Enter a valid profile ID.':Object.keys(pools).length>maxPools?'This profile has reached its 32-pool limit.':(!dynamic&&poolIssue(pool)) || Object.values(pools).map(poolIssue).find(Boolean) || ''
  const assigned=Object.values(orchestration.agents).some(a=>a.model===alias)
  function editPool(next: ProfilePool) {
    const target=key||newKey
    if(!key)setKey(target)
    setPools({...pools,[target]:next})
  }
  function requestClose() {
    if(busy)return
    if(dirty)setDiscard(true)
    else close()
  }
  function commit() {
    if(!admin||busy||issue||!dirty)return
    const next:Profile={...original,enabled}
    if(custom)next.strategy=strategy
    if(dynamic)delete next.active_pool
    else next.active_pool=key
    if(Object.keys(pools).length)next.pools=pools
    void save('profiles',{...orchestration.profiles,[alias]:next},close)
  }
  return <DialogContent showCloseButton={false} className="max-h-[92dvh] min-w-0 grid-cols-[minmax(0,1fr)] overflow-y-auto p-4 sm:max-w-4xl sm:p-6" onEscapeKeyDown={e=>{e.preventDefault();requestClose()}} onInteractOutside={e=>{e.preventDefault();requestClose()}}>
    <div className="space-y-1"><DialogTitle className="wrap-anywhere">{id?`${id} models`:'New profile'}</DialogTitle>
      <DialogDescription className="wrap-anywhere">{id?`Saved pool: ${savedPool?`${savedPool.name} (${savedPool.models.length} models)`:'Dynamic default'} · ${original?.enabled?'enabled':'disabled'}. `:''}Ranking: {ranking[!custom && id ? id : strategy]}. Access and capabilities are checked per request.</DialogDescription></div>
    {orchestration.catalog.enabled===false&&<p className="text-sm">Direct catalog is off. You can inspect models, but no model can serve this profile.</p>}
    <fieldset disabled={!admin||busy} className="grid min-w-0 items-end gap-3 text-sm sm:grid-cols-3">
      {!id&&<label className="grid gap-1">Profile ID<Input value={alias} placeholder="auto-team" onChange={e=>setAlias(e.target.value)} /></label>}
      {custom&&<label className="grid gap-1">Ranking strategy<select className={selectClass} value={strategy} onChange={e=>setStrategy(profiles.find(p=>p===e.target.value)??'auto-quality')}>{profiles.map(p=><option key={p}>{p}</option>)}</select></label>}
      <label className="flex min-h-9 items-center gap-2"><input type="checkbox" checked={enabled} onChange={e=>setEnabled(e.target.checked)} />Enable profile</label>
    </fieldset>
    {!id&&<p className={help}>{duplicate?'This profile ID is already in use.':'Use auto- followed by lowercase letters, digits or hyphen-separated words. Up to 64 characters.'}</p>}
    <div className="grid min-w-0 gap-3 text-sm sm:grid-cols-2">
      {id&&<label className="grid min-w-0 gap-1">{admin?'Active pool (draft)':'Active pool'}<select disabled={!admin||busy} className={selectClass} value={key} onChange={e=>{setKey(e.target.value);setOnly(false)}}>
        {!custom&&<option value="">Dynamic default</option>}
        {Object.entries(pools).map(([k,p])=><option key={k} value={k}>{p.name} ({k})</option>)}
      </select></label>}
      {!dynamic&&<label className="grid min-w-0 gap-1">Pool name<Input disabled={!admin||busy} value={pool.name} onChange={e=>editPool({...pool,name:e.target.value})}/></label>}
    </div>
    {dynamic&&<p className={help}>No fixed members. All eligible models compete. {admin&&(pools[newKey]?'Select a model below or choose the new pool above to resume that draft.':Object.keys(pools).length<maxPools?'Select a model below to start a restricted pool.':'Select an existing pool to edit it; this profile has reached its 32-pool limit.')}</p>}
    <div className="flex flex-wrap items-center gap-2 text-sm">
      <Input type="search" className="min-w-0 flex-1 basis-44" aria-label="Search models" placeholder="Search models" value={query} onChange={e=>{setQuery(e.target.value);setLimit(50)}}/>
      <select className={`${selectClass} sm:w-44`} aria-label="Provider" value={provider} onChange={e=>{setProvider(e.target.value);setLimit(50)}}><option value="">All providers</option>{providers.map(p=><option key={p}>{p}</option>)}</select>
      <label className="flex min-h-9 items-center gap-2"><input type="checkbox" checked={only} onChange={e=>setOnly(e.target.checked)}/>Selected only ({members.length})</label>
      {id&&<label className="flex min-h-9 items-center gap-2"><input type="checkbox" checked={candidatesOnly} onChange={e=>setCandidatesOnly(e.target.checked)}/>Saved candidates only</label>}
    </div>
    <div className="max-h-[38dvh] overflow-auto rounded-md border text-sm">
      <div className={`sticky top-0 z-10 grid ${columns} bg-muted px-3 py-2 text-right text-xs max-sm:hidden`} aria-hidden="true"><span className="text-left">Provider / model</span>{scores.map(([k,label])=><span key={k}>{label}</span>)}<span>Tools</span><span>Vision</span></div>
      {rows.slice(0,limit).map(m=>{
        const row=metrics.get(m)
        const status=catalogIssue(m) || (id && (preview(m)?'Saved candidate':'Outside saved pool'))
        const values=[...scores.map(([k,label])=>{
          const q=row?.quality?.[k]
          return [label, q==null?'—':`${row?.imputed?.includes(k)?'≈':''}${Math.round(q*100)}%`]
        }), ['Tools', capability(row?.tools)], ['Vision', capability(row?.vision)]]
        return <div key={m} className={`grid grid-cols-3 items-center gap-y-1 border-t px-3 py-2 hover:bg-muted/60 has-checked:bg-muted/50 ${columns}`}>
          <label className="col-span-3 flex min-w-0 cursor-pointer items-center gap-2 sm:col-span-1"><input type="checkbox" className="size-4 shrink-0 accent-primary" aria-label={`Select ${m}`} checked={chosen.has(m)} disabled={!admin||busy||(!chosen.has(m)&&(!catalog.has(m)||writablePool.models.length>=maxModels||(!key&&!pools[newKey]&&Object.keys(pools).length>=maxPools)))} onChange={e=>editPool({...writablePool,models:e.target.checked?[...new Set([...writablePool.models,m])]:members.filter(v=>v!==m)})}/><span className="wrap-anywhere">{m}{status&&<span className="block text-xs text-muted-foreground">{status}</span>}</span></label>
          {values.map(([label,value])=><span key={label} className="text-xs tabular-nums sm:text-right"><span className="text-muted-foreground sm:sr-only">{label}: </span>{value}</span>)}
        </div>
      })}
      {!rows.length&&<p className="p-3">No matching models</p>}
      {limit<rows.length&&<Button variant="ghost" onClick={()=>setLimit(limit+50)}>Show more</Button>}
    </div>
    <p className={help}>{matrix.loading?'Loading matrix…':matrix.error?'Matrix unavailable. Model selection still works.':'Quality percentiles · ≈ estimated · — not reported.'} {id?'Saved candidates reflect the saved pool and known catalog restrictions, not runtime eligibility.':'Pool membership does not grant provider access.'}</p>
    {admin&&dirty&&issue&&<p role="status" className="text-sm text-destructive">{issue}</p>}
    {discard&&<div role="group" aria-label="Unsaved profile changes" className="flex flex-wrap items-center gap-2 rounded-md border p-3 text-sm">
      <p className="grow">Discard unsaved profile changes?</p>
      <Button autoFocus variant="outline" onClick={()=>setDiscard(false)}>Keep editing</Button>
      <Button variant="destructive" onClick={close}>Discard changes</Button>
    </div>}
    <div className="flex flex-wrap justify-end gap-2">
      {admin&&id&&custom&&!assigned&&<Button variant="ghost" className="mr-auto" disabled={busy||dirty||discard} onClick={()=>{if(!remove)return setRemove(true);const next={...orchestration.profiles};delete next[id];void save('profiles',next,close)}}>{remove?'Confirm deletion':'Delete profile'}</Button>}
      <Button variant="outline" disabled={busy||discard} onClick={requestClose}>{admin?'Cancel':'Close'}</Button>
      {admin&&<Button disabled={busy||!!issue||!dirty||discard} onClick={commit}>Save profile</Button>}
    </div>
  </DialogContent>
}
