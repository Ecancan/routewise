import { useState } from 'react'
import type { ClaudeWorkerSettings, RouterConfig } from '@/api/types'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Separator } from '@/components/ui/separator'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { ConfigLoadState } from '@/components/app/ConfigLoadState'
import { Field, ToggleRow } from '@/components/app/Field'
import { NumberInput } from '@/components/app/NumberInput'
import { PageHeader } from '@/components/app/PageHeader'
import { Panel } from '@/components/app/Panel'
import { SaveBar } from '@/components/app/SaveBar'
import { useConfigEditor } from '@/state/config-context'

const KEYS = ['claude_worker', 'anthropic_direct'] as const satisfies readonly (keyof RouterConfig)[]
const WORKLOADS = ['coding', 'agentic', 'science', 'engineering', 'multilingual', 'finance', 'legal', 'medical', 'general', 'creative']
const TOOL_RE = /^[A-Za-z][A-Za-z0-9_]{0,63}(\([^()\n]{1,120}\))?$/
const PERMISSION_MODES: { value: NonNullable<ClaudeWorkerSettings['permission_mode']>; label: string }[] = [
  { value: 'default', label: 'Ask (default)' },
  { value: 'acceptEdits', label: 'Accept edits' },
  { value: 'plan', label: 'Plan only' },
  { value: 'bypassPermissions', label: 'Full permissions' },
]

export function WorkerPage() {
  const editor = useConfigEditor(KEYS)
  const draft = editor.draft
  if (!draft) {
    return (
      <>
        <PageHeader title="Claude Code worker" />
        <Panel>
          <ConfigLoadState />
        </Panel>
      </>
    )
  }
  const worker: ClaudeWorkerSettings = draft.claude_worker ?? {}
  const set = (patch: Partial<ClaudeWorkerSettings>) =>
    editor.update((prev) => ({ ...prev, claude_worker: { ...prev.claude_worker, ...patch } }))
  const badTools = [...(worker.allowed_tools ?? []), ...(worker.disallowed_tools ?? [])].filter((t) => !TOOL_RE.test(t))
  const invalid = badTools.length ? `Not a tool rule: ${badTools[0]}` : null

  return (
    <>
      <PageHeader
        title="Claude Code worker"
        description="Hands medium and hard coding or agentic prompts to the signed-in Claude Code CLI on this host, which works with its own tools and returns the result"
      />
      <div className="grid gap-3 xl:grid-cols-2">
        <Panel title="Claude access" description="How the pool reaches Claude when Jev picks a Claude model" className="xl:col-span-2">
          <ToggleRow
            title="Claude picks run on Claude Code"
            description={
              <>
                Pool picks of a Claude model go to the Claude Code CLI with that model, also when the harness sent tools. Claude Code then
                works with its own tools on this host and answers in text{worker.enabled ? '' : ' (needs the worker enabled)'}
              </>
            }
            control={
              <Switch
                checked={worker.pool_with_tools ?? false}
                onCheckedChange={(v) => set({ pool_with_tools: v })}
                aria-label="Claude picks run on Claude Code"
              />
            }
          />
          <Separator className="my-1" />
          <ToggleRow
            title="Anthropic direct"
            description={
              <>
                Sends Claude picks to the anthropic provider instead of Claude Code. Its subscription transport is not supported yet and
                rejects every call, so keep this off until a supported Anthropic integration is configured
              </>
            }
            control={
              <Switch
                checked={draft.anthropic_direct ?? false}
                onCheckedChange={(v) => editor.update((prev) => ({ ...prev, anthropic_direct: v }))}
                aria-label="Anthropic direct"
              />
            }
          />
        </Panel>
        <Panel title="When to delegate">
          <ToggleRow
            title="Worker enabled"
            description="Off sends every prompt through the normal routes"
            control={<Switch checked={worker.enabled ?? false} onCheckedChange={(v) => set({ enabled: v })} aria-label="Worker enabled" />}
          />
          <Separator className="my-3" />
          <div className="grid gap-5">
            <Field label="Workloads" hint="Jev's workload label for the prompt">
              {() => (
                <ToggleGroup
                  type="multiple"
                  variant="outline"
                  size="sm"
                  spacing={1.5}
                  className="flex flex-wrap justify-start"
                  value={worker.workloads ?? []}
                  onValueChange={(v) => set({ workloads: v })}
                  aria-label="Workloads"
                >
                  {WORKLOADS.map((w) => (
                    <ToggleGroupItem key={w} value={w} className="px-2.5 text-[13px] text-subtle data-[state=on]:border-signal/40 data-[state=on]:bg-signal-soft data-[state=on]:text-foreground">
                      {w}
                    </ToggleGroupItem>
                  ))}
                </ToggleGroup>
              )}
            </Field>
            <Field label="Minimum difficulty">
              {(id) => (
                <Select value={worker.min_difficulty ?? 'medium'} onValueChange={(v) => set({ min_difficulty: v as ClaudeWorkerSettings['min_difficulty'] })}>
                  <SelectTrigger id={id} className="w-48">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="simple">Simple and up</SelectItem>
                    <SelectItem value="medium">Medium and up</SelectItem>
                    <SelectItem value="hard">Hard only</SelectItem>
                  </SelectContent>
                </Select>
              )}
            </Field>
          </div>
        </Panel>

        <Panel title="Run">
          <div className="grid gap-5 sm:grid-cols-2">
            <Field label="Permission mode" hint="Full permissions suits a dedicated VM only">
              {(id, describedBy) => (
                <Select value={worker.permission_mode ?? 'acceptEdits'} onValueChange={(v) => set({ permission_mode: v as ClaudeWorkerSettings['permission_mode'] })}>
                  <SelectTrigger id={id} aria-describedby={describedBy} className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {PERMISSION_MODES.map((m) => (
                      <SelectItem key={m.value} value={m.value}>
                        {m.label}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            </Field>
            <Field label="Model" hint="Empty uses the account default">
              {(id, describedBy) => (
                <Input id={id} aria-describedby={describedBy} className="font-mono text-[13px]" placeholder="claude-sonnet-5-5" value={worker.model ?? ''} onChange={(e) => set({ model: e.target.value.trim() })} />
              )}
            </Field>
            <Field label="Working directory" hint="Empty uses ~/claude-workspace">
              {(id, describedBy) => (
                <Input id={id} aria-describedby={describedBy} className="font-mono text-[13px]" value={worker.workdir ?? ''} onChange={(e) => set({ workdir: e.target.value.trim() })} />
              )}
            </Field>
            <Field label="Claude binary" hint="Empty finds it on PATH">
              {(id, describedBy) => (
                <Input id={id} aria-describedby={describedBy} className="font-mono text-[13px]" value={worker.binary ?? ''} onChange={(e) => set({ binary: e.target.value.trim() })} />
              )}
            </Field>
            <Field label="Max turns">
              {(id) => <NumberInput id={id} integer placeholder="25" value={worker.max_turns} onChange={(v) => set({ max_turns: v })} />}
            </Field>
            <Field label="Timeout" hint="Clients stay connected through heartbeats">
              {(id, describedBy) => (
                <NumberInput
                  id={id}
                  aria-describedby={describedBy}
                  suffix="min"
                  placeholder="60"
                  value={worker.timeout_seconds === undefined ? undefined : Math.round(worker.timeout_seconds / 60)}
                  onChange={(v) => set({ timeout_seconds: v === undefined ? undefined : Math.round(v * 60) })}
                />
              )}
            </Field>
            <Field label="Transcript sent" hint="Characters of the conversation">
              {(id, describedBy) => <NumberInput id={id} aria-describedby={describedBy} integer placeholder="24000" value={worker.max_transcript_chars} onChange={(v) => set({ max_transcript_chars: v })} />}
            </Field>
            <Field label="Result kept" hint="Characters returned to the harness">
              {(id, describedBy) => <NumberInput id={id} aria-describedby={describedBy} integer placeholder="60000" value={worker.max_result_chars} onChange={(v) => set({ max_result_chars: v })} />}
            </Field>
          </div>
        </Panel>

        <Panel title="Tools" description="One rule per line, like Read or Bash(git:*). Empty allowed list means every tool the mode permits" className="xl:col-span-2">
          <div className="grid gap-5 md:grid-cols-2">
            <ToolList label="Allowed" value={worker.allowed_tools ?? []} onChange={(v) => set({ allowed_tools: v })} />
            <ToolList label="Blocked" value={worker.disallowed_tools ?? []} onChange={(v) => set({ disallowed_tools: v })} />
          </div>
        </Panel>
      </div>
      <SaveBar dirty={editor.dirty} saving={editor.saving} onSave={() => void editor.save()} onDiscard={editor.discard} invalid={invalid} />
    </>
  )
}

function ToolList({ label, value, onChange }: { label: string; value: string[]; onChange: (v: string[]) => void }) {
  const [text, setText] = useState(value.join('\n'))
  const [prev, setPrev] = useState(value)
  if (value !== prev) {
    setPrev(value)
    if (text.split('\n').map((t) => t.trim()).filter(Boolean).join('\n') !== value.join('\n')) setText(value.join('\n'))
  }
  return (
    <Field label={label}>
      {(id) => (
        <Textarea
          id={id}
          rows={6}
          spellCheck={false}
          className="font-mono text-[13px]"
          value={text}
          onChange={(e) => {
            setText(e.target.value)
            onChange(e.target.value.split('\n').map((t) => t.trim()).filter(Boolean))
          }}
        />
      )}
    </Field>
  )
}
