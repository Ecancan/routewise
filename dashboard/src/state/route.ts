import { useCallback, useSyncExternalStore } from 'react'

export const ROUTES = {
  overview: { label: 'Overview', access: 'public' },
  activity: { label: 'Activity', access: 'public' },
  'live-routing': { label: 'Live Routing', access: 'account' },
  limits: { label: 'Limits', access: 'public' },
  evolution: { label: 'Model evolution', access: 'account' },
  routing: { label: 'Routes and decisions', access: 'account' },
  models: { label: 'Models', access: 'account' },
  orchestration: { label: 'Orchestration', access: 'account' },
  pool: { label: 'Subscription pool', access: 'account' },
  matrix: { label: 'Capability matrix', access: 'account' },
  worker: { label: 'Claude Code worker', access: 'account' },
  integrations: { label: 'Integrations', access: 'account' },
  custom: { label: 'Custom APIs', access: 'account' },
  access: { label: 'Access', access: 'account' },
  system: { label: 'System', access: 'account' },
  account: { label: 'Account', access: 'account' },
  login: { label: 'Sign in', access: 'login' },
} as const
export type PageId = keyof typeof ROUTES

export function requiresAccount(page: PageId) {
  return ROUTES[page].access === 'account'
}

function read(): PageId {
  const raw = window.location.hash.replace(/^#\/?/, '').split('?')[0]
  if (raw === 'swarm') return 'orchestration'
  return Object.hasOwn(ROUTES, raw) ? (raw as PageId) : 'overview'
}

function subscribe(callback: () => void) {
  window.addEventListener('hashchange', callback)
  return () => window.removeEventListener('hashchange', callback)
}

/** Hash routing keeps every view under the single /dashboard document the proxy serves. */
export function useRoute(): [PageId, (page: PageId, replace?: boolean) => void] {
  const page = useSyncExternalStore(subscribe, read, () => 'overview' as PageId)
  const go = useCallback((next: PageId, replace = false) => {
    if (read() === next) return
    if (replace) {
      window.history.replaceState(window.history.state, '', `#/${next}`)
      window.dispatchEvent(new HashChangeEvent('hashchange'))
    } else {
      window.location.hash = `/${next}`
    }
  }, [])
  return [page, go]
}
