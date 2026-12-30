import { useCallback, useMemo } from 'react'
import type { ReactNode } from 'react'
import { api } from '@/api/client'
import type { RouterConfig } from '@/api/types'
import { ConfigContext } from './config-context'
import type { ConfigValue } from './config-context'
import { useSession } from './session-context'
import { usePolling } from './usePolling'

export function ConfigProvider({ children }: { children: ReactNode }) {
  const session = useSession()
  return <ConfigScope key={session.generation}>{children}</ConfigScope>
}

function ConfigScope({ children }: { children: ReactNode }) {
  const session = useSession()
  // Config is unavailable until password rotation; that 401 must not end onboarding.
  const ready = session.status === 'signed_in' && session.user?.must_change_password === false
  const fetchConfig = useCallback(() => api.config(), [])
  const poll = usePolling<RouterConfig>(fetchConfig, 30_000, !ready, undefined, ready)
  const value = useMemo<ConfigValue>(
    () => ({
      config: poll.data,
      error: poll.error,
      loading: poll.pending,
      refresh: poll.refresh,
      replace: poll.replace,
    }),
    [poll.data, poll.error, poll.pending, poll.refresh, poll.replace],
  )
  return <ConfigContext.Provider value={value}>{children}</ConfigContext.Provider>
}
