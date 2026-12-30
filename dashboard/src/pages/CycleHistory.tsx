import { Button } from '@/components/ui/button'
import { summary, type Trace } from './routingCycles'

export function CycleHistory({rows,selected,choose}:{rows:Trace[];selected:string;choose:(id:string)=>void}) {
  const turns=new Map<string,Trace[]>()
  for(const row of rows){
    const key=row.turn_ref || ''
    const group=turns.get(key) ?? []
    group.push(row)
    turns.set(key,group)
  }
  return <div className="max-h-80 overflow-auto rounded-md border tabular-nums">
    {[...turns].map(([key,cycles])=><section key={key}>
      <h4 className="bg-muted px-3 py-2 text-xs font-medium wrap-anywhere">{key?`Turn ${key}`:'Turn not recorded'} · {cycles.length} {cycles.length===1?'cycle':'cycles'}</h4>
      {cycles.map(row=><Button key={row.id} variant={selected===row.id?'secondary':'ghost'} aria-pressed={row.id===selected}
        className="h-auto w-full justify-start rounded-none py-2 text-left whitespace-normal" onClick={()=>choose(row.id)}>
        <span className="min-w-0 wrap-anywhere">{new Date(row.started*1000).toLocaleString()} · {row.id} · {row.requested}
          <span className="block text-xs text-muted-foreground">{summary(row)}</span>
        </span>
      </Button>)}
    </section>)}
  </div>
}
