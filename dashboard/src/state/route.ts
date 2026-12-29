import { useCallback, useSyncExternalStore } from 'react'

export const PAGES = [
  'overview',
  'activity',
  'limits',
  'evolution',
  'routing',
  'swarm',
  'pool',
  'matrix',
  'worker',
  'integrations',
  'custom',
  'access',
  'system',
  'account',
  'login',
] as const
export type PageId = (typeof PAGES)[number]

/** Pages anyone who can reach the router may read; everything else needs an account. */
export const PUBLIC_PAGES: ReadonlySet<PageId> = new Set(['overview', 'activity', 'limits', 'login'])

function read(): PageId {
  const raw = window.location.hash.replace(/^#\/?/, '').split('?')[0]
  return (PAGES as readonly string[]).includes(raw) ? (raw as PageId) : 'overview'
}

function subscribe(callback: () => void) {
  window.addEventListener('hashchange', callback)
  return () => window.removeEventListener('hashchange', callback)
}

/** Hash routing keeps every view under the single /dashboard document the proxy serves. */
export function useRoute(): [PageId, (page: PageId) => void] {
  const page = useSyncExternalStore(subscribe, read, () => 'overview' as PageId)
  const go = useCallback((next: PageId) => {
    if (read() !== next) window.location.hash = `/${next}`
  }, [])
  return [page, go]
}
