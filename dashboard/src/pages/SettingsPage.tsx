import type { RouterConfig } from '@/api/types'
import { ConfigLoadState } from '@/components/app/ConfigLoadState'
import { Field, ToggleRow } from '@/components/app/Field'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { SaveBar } from '@/components/app/SaveBar'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { useConfigEditor } from '@/state/config-context'

type CompactionSettings = NonNullable<RouterConfig['context_compaction']>
const KEYS = ['context_compaction'] as const

export function SettingsPage() {
  const editor = useConfigEditor(KEYS)
  const saved = editor.draft?.context_compaction
  const enabled = saved?.enabled !== false
  const threshold = saved?.threshold ?? 0.6
  const valid = threshold > 0.05 && threshold < 1
  const set = (patch: CompactionSettings) => editor.update((prev) => ({
    context_compaction: {
      enabled: prev.context_compaction?.enabled ?? true,
      threshold: prev.context_compaction?.threshold ?? 0.6,
      ...patch,
    },
  }))
  return (
    <>
      <PageHeader title="Settings" description="Router settings that take effect on the next request" />
      <Panel className="max-w-2xl">
        {editor.draft ? (
          <div className="grid gap-4">
            <ToggleRow title="Auto Compress" description="Summarize older conversation history when it approaches the model’s context limit"
              control={<Switch aria-label="Auto Compress" checked={enabled} disabled={editor.saving} onCheckedChange={(value) => set({ enabled: value })} />} />
            <Field label="Threshold (%)" hint="Percentage of the model’s context window. Must be greater than 5 and less than 100.">
              {(id, describedBy) => <Input
                id={id}
                aria-describedby={describedBy}
                className="w-36 font-mono tabular"
                type="number"
                step="any"
                inputMode="decimal"
                aria-invalid={!valid || undefined}
                disabled={editor.saving}
                value={Number.isFinite(threshold) ? Number(`${threshold}e2`) : ''}
                onChange={(event) => set({ threshold: event.target.value === '' ? NaN : Number(`${event.target.valueAsNumber}e-2`) })}
              />}
            </Field>
          </div>
        ) : <ConfigLoadState />}
      </Panel>
      <SaveBar dirty={editor.dirty} saving={editor.saving} onSave={() => void editor.save()} onDiscard={editor.discard}
        invalid={valid ? null : 'Enter a threshold greater than 5% and less than 100%'} />
    </>
  )
}
