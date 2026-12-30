import { Empty } from '@/components/app/Empty'
import { Button } from '@/components/ui/button'
import { useConfig } from '@/state/config-context'

// Used only while the editor has no configuration; background reads keep drafts visible.
export function ConfigLoadState() {
  const { loading, refresh } = useConfig()
  if (loading) return <div role="status"><Empty>Loading configuration</Empty></div>
  return (
    <div className="flex flex-col items-center gap-3 py-8 text-center">
      <p role="alert" className="text-[13px] text-destructive">Could not load configuration.</p>
      <Button type="button" variant="outline" onClick={() => void refresh()}>Retry</Button>
    </div>
  )
}