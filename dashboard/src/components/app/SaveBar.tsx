import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'

interface SaveBarProps {
  dirty: boolean
  saving: boolean
  onSave: () => void
  onDiscard: () => void
  invalid?: string | null
}

/** Sticky footer that exists only while the page has unsaved edits. */
export function SaveBar({ dirty, saving, onSave, onDiscard, invalid }: SaveBarProps) {
  if (!dirty) return null
  return (
    <div role="region" aria-label="Unsaved changes" aria-busy={saving} className="enter sticky bottom-4 z-10 mt-6 flex items-center justify-between gap-4 rounded-xl border bg-popover/95 px-4 py-3 backdrop-blur">
      <p className={cn('text-[13px]', invalid ? 'text-destructive' : 'text-subtle')}>{invalid || 'Unsaved changes'}</p>
      <div className="flex gap-2">
        <Button type="button" variant="ghost" size="sm" onClick={onDiscard} disabled={saving}>
          Discard
        </Button>
        <Button type="button" size="sm" onClick={onSave} disabled={saving || Boolean(invalid)}>
          {saving ? 'Saving' : 'Save changes'}
        </Button>
      </div>
    </div>
  )
}
