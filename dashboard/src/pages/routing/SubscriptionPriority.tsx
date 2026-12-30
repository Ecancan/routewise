import { useEffect, useRef, useState } from 'react'
import { ArrowDown, ArrowUp, X } from 'lucide-react'
import { orchestrationApi, type Options, type SubscriptionCandidate } from '@/api/orchestration'
import type { RouteCandidate } from '@/api/types'
import { Button } from '@/components/ui/button'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'

const modelId = (item: RouteCandidate) => `${item.provider}/${item.model}`
const pair = (item: RouteCandidate) => JSON.stringify([item.provider, item.model, item.credential ?? item.provider])

type Catalog = { status: 'loading' | 'error' } | { status: 'ready'; candidates: SubscriptionCandidate[] }

export function SubscriptionPriority({ items, disabled, onChange }: {
  items: RouteCandidate[]
  disabled: boolean
  onChange: (items: RouteCandidate[]) => void
}) {
  const [catalog, setCatalog] = useState<Catalog>({ status: 'loading' })
  const [attempt, setAttempt] = useState(0)
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    const controller = new AbortController()
    const { signal } = controller
    void orchestrationApi.get<Options>('options', signal).then(options => {
      if (signal.aborted) return
      setCatalog(Array.isArray(options.subscription_candidates)
        ? { status: 'ready', candidates: options.subscription_candidates }
        : { status: 'error' })
    }, () => {
      if (!signal.aborted) setCatalog({ status: 'error' })
    })
    return () => controller.abort()
  }, [attempt])

  const candidates = catalog.status === 'ready' ? catalog.candidates : []
  const eligible = new Set(candidates.map(pair))
  const selected = new Set(items.map(modelId))
  const available = candidates.filter(item => !selected.has(modelId(item)))
  function picker(index?: number) {
    const current = index === undefined ? undefined : items[index]
    const options = current ? [current, ...available] : available
    return (
      <Select value={current ? modelId(current) : ''} disabled={disabled || !available.length}
        onValueChange={id => {
          const choice = available.find(item => modelId(item) === id)
          if (!choice || disabled) return
          onChange(index === undefined ? [...items, choice] : items.map((item, i) => i === index ? choice : item))
        }}>
        <SelectTrigger aria-label={index === undefined ? 'Add route' : `Route ${index + 1}`} className="w-full min-w-0">
          <SelectValue placeholder="Add route">{current && <code className="truncate">{modelId(current)}</code>}</SelectValue>
        </SelectTrigger>
        <SelectContent position="popper" className="max-w-[calc(100vw-2rem)]">
          {options.map(option => (
            <SelectItem key={modelId(option)} value={modelId(option)} className="font-mono wrap-anywhere">
              {modelId(option)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    )
  }
  function move(index: number, delta: number) {
    const target = index + delta
    if (target < 0 || target >= items.length) return
    const next = items.slice()
    next[index] = items[target]
    next[target] = items[index]
    onChange(next)
  }

  return (
    <fieldset disabled={disabled} className="grid min-w-0 items-start gap-3">
      <div className="min-w-0 space-y-2">
        <h3 ref={heading} tabIndex={-1} className="text-sm font-medium">Priority order</h3>
        {items.length === 0 ? <p className="text-sm text-muted-foreground">No subscription models configured</p> : (
          <ol aria-label="Subscription priority" className="divide-y border-y">
            {items.map((item, index) => {
              const id = modelId(item)
              const key = pair(item)
              const occurrence = items.slice(0, index).filter(previous => pair(previous) === key).length
              return (
                <li key={`${key}:${occurrence}`} className="grid min-w-0 grid-cols-[1.5rem_minmax(0,1fr)] items-start gap-x-2 py-2 sm:grid-cols-[1.5rem_minmax(0,1fr)_auto] sm:items-center">
                  <span aria-hidden="true" className="text-sm text-muted-foreground tabular-nums">{index + 1}</span>
                  <div className="min-w-0">
                    {picker(index)}
                    {catalog.status === 'ready' && !eligible.has(key) && <p className="text-xs text-muted-foreground">Not in eligible catalog</p>}
                  </div>
                  <div className="col-start-2 flex sm:col-start-3">
                    <Button type="button" variant="ghost" size="icon-sm" className="size-10 aria-disabled:opacity-50 sm:size-8" aria-label={`Move ${id} up`} aria-disabled={index === 0} onClick={() => move(index, -1)}><ArrowUp /></Button>
                    <Button type="button" variant="ghost" size="icon-sm" className="size-10 aria-disabled:opacity-50 sm:size-8" aria-label={`Move ${id} down`} aria-disabled={index === items.length - 1} onClick={() => move(index, 1)}><ArrowDown /></Button>
                    <Button type="button" variant="ghost" size="icon-sm" className="size-10 sm:size-8" aria-label={`Remove ${id}`} disabled={items.length === 1} onClick={() => { onChange(items.filter((_, i) => i !== index)); heading.current?.focus() }}><X /></Button>
                  </div>
                </li>
              )
            })}
          </ol>
        )}
        {items.length === 1 && <p className="text-xs text-muted-foreground">Keep at least one model in the priority list</p>}
      </div>
      <div className="min-w-0 space-y-2">
        <p className="text-sm text-muted-foreground">Only subscription models in the saved Default pool are listed. <a href="#/models" className="underline underline-offset-4">Manage pools in Models</a></p>
        {catalog.status === 'loading' && <div role="status"><span className="sr-only">Loading subscription models</span><Skeleton className="h-9 w-full" /></div>}
        {catalog.status === 'error' && <div className="space-y-2">
          <p role="alert" className="text-sm text-destructive">Could not load the subscription catalog. Existing priorities are unchanged.</p>
          <Button type="button" variant="outline" size="sm" onClick={() => { setCatalog({ status: 'loading' }); setAttempt(attempt + 1) }}>Retry catalog</Button>
        </div>}
        {catalog.status === 'ready' && (available.length ? picker() : (
          <p role="status" className="text-sm text-muted-foreground">{candidates.length ? 'All eligible models are in the list' : 'No eligible subscription models in the saved Default pool'}</p>
        ))}
      </div>
    </fieldset>
  )
}
