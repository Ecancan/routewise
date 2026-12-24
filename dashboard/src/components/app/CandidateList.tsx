import { ArrowDown, ArrowUp, Plus, X } from 'lucide-react'
import type { RouteCandidate, RoutedProvider } from '@/api/types'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { modelProblem, PROVIDER_LABELS } from './providers'

interface CandidateListProps {
  name: string
  items: RouteCandidate[]
  providers: readonly string[]
  onChange: (items: RouteCandidate[]) => void
  withCredential?: boolean
  withModel?: boolean
  min?: number
  max?: number
}

/** Ordered provider/model rows: first row is tried first. */
export function CandidateList({ name, items, providers, onChange, withCredential, withModel = true, min = 1, max = 10 }: CandidateListProps) {
  const set = (index: number, patch: Partial<RouteCandidate>) =>
    onChange(items.map((item, i) => (i === index ? { ...item, ...patch } : item)))
  const move = (index: number, delta: number) => {
    const next = items.slice()
    const [item] = next.splice(index, 1)
    next.splice(index + delta, 0, item)
    onChange(next)
  }
  return (
    <div className="grid gap-2">
      {items.map((item, index) => {
        const problem = withModel ? modelProblem(item.provider, item.model) : null
        return (
          <div key={index} className="grid gap-1">
            {/* Phones: provider + actions on one line, model/credential full width below. sm+: one row. */}
            <div className="grid grid-cols-[1.25rem_minmax(0,1fr)_auto] items-center gap-2 sm:flex">
              <span className="w-5 shrink-0 text-right font-mono text-[12px] text-muted-foreground tabular">{index + 1}</span>
              <Select value={item.provider} onValueChange={(value) => set(index, { provider: value as RoutedProvider })}>
                <SelectTrigger className="w-full sm:w-44 sm:shrink-0" aria-label={`${name} provider ${index + 1}`}>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {providers.map((p) => (
                    <SelectItem key={p} value={p}>
                      {PROVIDER_LABELS[p] ?? p}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              {withModel ? (
                <Input
                  aria-label={`${name} model ${index + 1}`}
                  className="col-span-2 col-start-2 min-w-0 font-mono text-[13px] sm:flex-1"
                  value={item.model}
                  placeholder="model id"
                  aria-invalid={problem ? true : undefined}
                  onChange={(e) => set(index, { model: e.target.value.trim() })}
                />
              ) : null}
              {withCredential ? (
                <Input
                  aria-label={`${name} credential ${index + 1}`}
                  className="col-span-2 col-start-2 font-mono text-[13px] sm:w-40 sm:shrink-0"
                  value={item.credential ?? ''}
                  placeholder="credential"
                  onChange={(e) => set(index, { credential: e.target.value.trim() || undefined })}
                />
              ) : null}
              <div className="col-start-3 row-start-1 flex shrink-0">
                <Button variant="ghost" size="icon-sm" aria-label="Move up" disabled={index === 0} onClick={() => move(index, -1)}>
                  <ArrowUp />
                </Button>
                <Button variant="ghost" size="icon-sm" aria-label="Move down" disabled={index === items.length - 1} onClick={() => move(index, 1)}>
                  <ArrowDown />
                </Button>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`Remove ${name} ${index + 1}`}
                  disabled={items.length <= min}
                  onClick={() => onChange(items.filter((_, i) => i !== index))}
                >
                  <X />
                </Button>
              </div>
            </div>
            {problem && item.model ? <p className="pl-7 text-[12px] text-destructive">{problem}</p> : null}
          </div>
        )
      })}
      {items.length < max ? (
        <div className="pl-7">
          <Button
            variant="ghost"
            size="sm"
            className="text-subtle"
            onClick={() => onChange([...items, { provider: providers[0] as RoutedProvider, model: '' }])}
          >
            <Plus /> Add
          </Button>
        </div>
      ) : null}
    </div>
  )
}
