import { useCallback, useEffect, useRef, useState } from 'react'

type PollUpdate<T> = T | ((current: T | null) => T | null)

export interface PollResult<T> {
  data: T | null
  error: string | null
  loading: boolean
  pending: boolean
  refresh: () => Promise<void>
  replace: (data: PollUpdate<T>) => void
}

/**
 * Polls `fetcher` every `intervalMs` while `paused` is false. `enabled=false`
 * skips requests entirely (e.g. management data before sign-in).
 */
export function usePolling<T>(
  fetcher: () => Promise<T>,
  intervalMs: number,
  paused: boolean,
  onUnauthorized?: () => void,
  enabled = true,
): PollResult<T> {
  const [data, setData] = useState<T | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [phase, setPhase] = useState<'initial' | 'refreshing' | 'idle'>('initial')
  const fetcherRef = useRef(fetcher)
  const onUnauthorizedRef = useRef(onUnauthorized)
  useEffect(() => {
    fetcherRef.current = fetcher
    onUnauthorizedRef.current = onUnauthorized
  }, [fetcher, onUnauthorized])

  const generation = useRef(0)
  useEffect(() => () => {
    // Late responses, including 401s, belong to the unmounted session.
    generation.current += 1
  }, [])
  const replace = useCallback((result: PollUpdate<T>) => {
    generation.current += 1
    setData(result)
    setError(null)
    setPhase('idle')
  }, [])
  const refresh = useCallback(async () => {
    const request = ++generation.current
    setPhase((current) => current === 'initial' ? current : 'refreshing')
    try {
      const result = await fetcherRef.current()
      if (request !== generation.current) return
      setData(result)
      setError(null)
    } catch (err) {
      if (request !== generation.current) return
      const status = (err as { status?: number } | undefined)?.status
      if (status === 401) {
        onUnauthorizedRef.current?.()
      }
      setError(err instanceof Error ? err.message : 'Request failed')
    } finally {
      if (request === generation.current) setPhase('idle')
    }
  }, [])

  useEffect(() => {
    if (!enabled) return
    // Starting an external read publishes its pending state, not derived props.
    // oxlint-disable-next-line react/set-state-in-effect
    void refresh()
    if (paused) return
    const id = window.setInterval(() => {
      void refresh()
    }, intervalMs)
    return () => window.clearInterval(id)
    // `fetcher` is a dependency so new arguments (e.g. changed filters) fetch at once.
  }, [refresh, intervalMs, paused, enabled, fetcher])

  // Existing callers use loading for the first read; pending includes later reads.
  return { data, error, loading: phase === 'initial', pending: phase !== 'idle', refresh, replace }
}
