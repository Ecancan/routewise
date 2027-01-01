import { useEffect, useState } from 'react'
import { orchestrationApi, type Profiles } from '@/api/orchestration'
import { Button } from '@/components/ui/button'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'

type State = { status: 'loading' | 'error' } | { status: 'ready'; profiles: Profiles }

/** Enabled `auto-*` profiles offered as the quick-action target. */
export function QuickActionProfile({ id, describedBy, value, disabled, onChange }: {
  id?: string
  describedBy?: string
  value: string
  disabled: boolean
  onChange: (profile: string) => void
}) {
  const [state, setState] = useState<State>({ status: 'loading' })
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    const controller = new AbortController()
    const { signal } = controller
    void orchestrationApi.get<{ profiles: Profiles }>('', signal).then(data => {
      if (signal.aborted) return
      setState({ status: 'ready', profiles: data.profiles ?? {} })
    }, () => {
      if (!signal.aborted) setState({ status: 'error' })
    })
    return () => controller.abort()
  }, [attempt])

  const enabled = state.status === 'ready'
    ? Object.entries(state.profiles).filter(([, profile]) => profile.enabled).map(([name]) => name).sort()
    : []
  const options = enabled.includes(value) ? enabled : [value, ...enabled]

  return (
    <div className="min-w-0 space-y-2">
      <Select value={value} disabled={disabled || state.status !== 'ready'} onValueChange={onChange}>
        <SelectTrigger id={id} aria-describedby={describedBy} aria-label="Quick-action profile" className="w-full">
          <SelectValue />
        </SelectTrigger>
        <SelectContent position="popper">
          {options.map(name => (
            <SelectItem key={name} value={name} className="font-mono">{name}</SelectItem>
          ))}
        </SelectContent>
      </Select>
      {state.status === 'loading' && (
        <div role="status"><span className="sr-only">Loading profiles</span><Skeleton className="h-9 w-full" /></div>
      )}
      {state.status === 'error' && (
        <div className="space-y-2">
          <p role="alert" className="text-sm text-destructive">Could not load profiles. The saved selection stays unchanged.</p>
          <Button type="button" variant="outline" size="sm" onClick={() => { setState({ status: 'loading' }); setAttempt(attempt + 1) }}>Retry profiles</Button>
        </div>
      )}
      {state.status === 'ready' && enabled.length === 0 && (
        <p role="status" className="text-sm text-muted-foreground">
          No enabled profile. <a href="#/models" className="underline underline-offset-4">Enable one in Models</a>
        </p>
      )}
    </div>
  )
}
