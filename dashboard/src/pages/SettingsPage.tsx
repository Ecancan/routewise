import { useEffect, useState } from 'react'
import { orchestrationApi, type Options } from '@/api/orchestration'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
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
  const choice = saved?.summarizer
  const [models, setModels] = useState<string[] | null>(null)
  const [failed, setFailed] = useState(false)
  const custom = Boolean(choice)
  useEffect(() => {
    if (!custom) return
    const controller = new AbortController()
    void orchestrationApi.get<Options>('options', controller.signal).then(data => {
      if (controller.signal.aborted) return
      setFailed(false)
      setModels([...new Set((data.subscription_candidates ?? [])
        .filter(c => ['openai-codex', 'opencode-go', 'opencode-console'].includes(c.provider))
        .map(c => `${c.provider}/${c.model}`))])
    }, () => { if (!controller.signal.aborted) setFailed(true) })
    return () => controller.abort()
  }, [custom])
  const selected = choice?.model ? `${choice.provider}/${choice.model}` : ''
  const valid = threshold > 0.05 && threshold < 1
  const set = (patch: CompactionSettings) => editor.update((prev) => ({
    context_compaction: {
      enabled: prev.context_compaction?.enabled ?? true,
      threshold: prev.context_compaction?.threshold ?? 0.6,
      ...(prev.context_compaction?.summarizer !== undefined ? { summarizer: prev.context_compaction.summarizer } : {}),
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
            <Field label="Summary mode" hint="Auto uses the conversation model when supported, otherwise the first compatible subscription. Custom sends older messages to the model you choose.">
              {(id, hint) => <Select value={custom ? 'custom' : 'auto'} disabled={editor.saving}
                onValueChange={mode => set({ summarizer: mode === 'auto' ? null : { provider: '', model: '' } })}>
                <SelectTrigger id={id} aria-describedby={hint} className="w-full"><SelectValue /></SelectTrigger>
                <SelectContent><SelectItem value="auto">Auto</SelectItem><SelectItem value="custom">Custom</SelectItem></SelectContent>
              </Select>}
            </Field>
            {custom && <Field label="Summary model" hint="Codex and OpenCode subscriptions in the Default pool. If summarization fails, Routewise keeps excerpts instead.">
              {(id, hint) => <Select value={selected} disabled={editor.saving || !models?.length || failed}
                onValueChange={key => set({ summarizer: { provider: key.split('/')[0], model: key.slice(key.indexOf('/') + 1) } })}>
                <SelectTrigger id={id} aria-describedby={hint} className="w-full min-w-0"><SelectValue placeholder="Choose a model" /></SelectTrigger>
                <SelectContent>
                  {selected && !models?.includes(selected) && <SelectItem value={selected} disabled>{selected}</SelectItem>}
                  {models?.map(key => <SelectItem key={key} value={key}>{key}</SelectItem>)}
                </SelectContent>
              </Select>}
            </Field>}
            {custom && (failed || !models || !models.length || (selected && !models.includes(selected))) &&
              <p role="status" className="text-sm text-muted-foreground">{failed ? 'Could not load models. Switch to Auto or reload to retry.' : !models ? 'Loading models…' : !models.length ? 'No eligible subscription models. Use Auto or check the Default pool.' : 'Saved model unavailable. Choose a replacement or use Auto.'}</p>}
          </div>
        ) : <ConfigLoadState />}
      </Panel>
      <SaveBar dirty={editor.dirty} saving={editor.saving} onSave={() => void editor.save()} onDiscard={editor.discard}
        invalid={custom && !selected ? 'Choose a summary model or switch to Auto' : valid ? null : 'Enter a threshold greater than 5% and less than 100%'} />
    </>
  )
}
