import { useState } from 'react'
import { Button } from '@/components/ui/button'
import type { ReactNode } from 'react'

export const panel = 'min-w-0 space-y-4 rounded-lg border bg-card p-4 sm:p-5'
export const selectClass = 'h-10 w-full min-w-0 rounded-md border border-input bg-background px-3 text-base outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:opacity-50 md:h-9 md:text-sm'
export const help = 'max-w-[70ch] text-sm text-subtle'
export const wrap = 'min-w-0 wrap-anywhere'
export const summary = 'w-fit max-w-full cursor-pointer rounded-sm py-2 text-sm font-medium wrap-anywhere hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring'

export function SectionTitle({ title, children }: { title: string; children: ReactNode }) {
  return <header className="space-y-1"><h2 className="text-base font-semibold">{title}</h2><p className={help}>{children}</p></header>
}

export function ModelPair({ assigned, actual }: { assigned?: string; actual?: string }) {
  return <dl className="grid min-w-0 gap-x-4 gap-y-1 text-sm sm:grid-cols-2">
    <div className={wrap}><dt className="text-xs text-subtle">Assigned model</dt><dd className="font-mono">{assigned || 'Not recorded'}</dd></div>
    <div className={wrap}><dt className="text-xs text-subtle">Actual model</dt><dd className="font-mono">{actual || 'Not recorded'}</dd></div>
  </dl>
}
export function Remove({ label, action }: { label: string; action: () => void }) {
  const [confirm, setConfirm] = useState(false)
  return confirm ? <span className="inline-flex flex-wrap gap-2"><Button type="button" variant="destructive" onClick={() => { setConfirm(false); action() }}>Confirm {label.toLowerCase()}</Button><Button type="button" variant="outline" onClick={() => setConfirm(false)}>Keep</Button></span> : <Button type="button" variant="outline" onClick={() => setConfirm(true)}>{label}</Button>
}
