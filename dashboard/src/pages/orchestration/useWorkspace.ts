import { useEffect, useRef, useState } from 'react'
import { ApiError } from '@/api/client'
import { orchestrationApi } from '@/api/orchestration'
import type { Options, Orchestration } from '@/api/orchestration'
import { notifySaved, notifySaveError } from '@/lib/save-feedback'
import { useSession } from '@/state/session-context'

type Operation = (signal: AbortSignal) => Promise<void>
export type Act = (operation: Operation, success?: string) => Promise<void>

export function useWorkspace(label: string) {
  const { expire } = useSession()
  const [orchestration, setOrchestration] = useState<Orchestration>()
  const [options, setOptions] = useState<Options>()
  const [error, setError] = useState('')
  const [status, setStatus] = useState('')
  const [busy, setBusy] = useState(false)
  const scope = useRef<AbortController>(null)
  const locked = useRef(false)
  const ready = useRef(false)
  async function load(signal: AbortSignal) {
    try {
      const [next, opts] = await Promise.all([orchestrationApi.get<Orchestration>('', signal), orchestrationApi.get<Options>('options', signal)])
      if (!signal.aborted) { ready.current = true; setOrchestration(next); setOptions(opts) }
    } catch (err) {
      if (signal.aborted) return
      // Drop locally initialized drafts as well as the stale snapshot.
      ready.current = false
      setOrchestration(undefined); setOptions(undefined)
      if (err instanceof ApiError && err.status === 401) throw err
      throw new Error(`Could not refresh ${label}: ${err instanceof Error ? err.message : 'Request failed'}`, { cause: err })
    }
  }
  useEffect(() => {
    const controller = new AbortController()
    scope.current = controller
    void Promise.resolve().then(() => load(controller.signal)).catch(err => {
      if (controller.signal.aborted) return
      if (err instanceof ApiError && err.status === 401) expire()
      else setError(err.message)
    })
    return () => controller.abort()
  }, [expire])
  const run = async (operation: Operation, success?: string) => {
    const signal = scope.current?.signal
    if (!signal || signal.aborted || locked.current) return
    locked.current = true
    setBusy(true); setError('')
    setStatus('')
    try {
      await operation(signal)
      if (!signal.aborted && success) setStatus(success)
    } catch (err) {
      if (signal.aborted) return
      if (err instanceof ApiError && err.status === 401) expire()
      else setError(err instanceof Error ? err.message : 'Request failed')
    } finally {
      locked.current = false
      if (!signal.aborted) setBusy(false)
    }
  }
  const act: Act = async (operation, success) => {
    if (ready.current) await run(operation, success)
  }
  const mutate = (write: Operation, description?: string, after?: () => void) => act(async signal => {
    try {
      await write(signal)
    } catch (err) {
      if (signal.aborted) return
      notifySaveError(err)
      if (err instanceof ApiError && err.status === 401) expire()
      return
    }
    if (signal.aborted) return
    notifySaved(description)
    await load(signal)
    if (!signal.aborted) after?.()
  })
  const save = (path: string, body: unknown, after?: () => void) =>
    mutate(async signal => { await orchestrationApi.put(path, body, signal) }, undefined, after)
  const remove = (path: string, after?: () => void) =>
    mutate(async signal => { await orchestrationApi.remove(path, signal) }, 'Removed or reset', after)
  return { orchestration, options, error, setError, status, setStatus, busy, run, load, act, save, remove }
}
