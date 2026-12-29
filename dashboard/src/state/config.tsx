import { useCallback, useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { api } from '@/api/client'
import type { RouterConfig } from '@/api/types'
import { ConfigContext } from './config-context'
import type { ConfigValue } from './config-context'
import { useSession } from './session-context'
import { usePolling } from './usePolling'

export function ConfigProvider({ children }: { children: ReactNode }) {
  const session = useSession()
  // Config is unavailable until password rotation; that 401 must not end onboarding.
  const ready = session.status === 'signed_in' && session.user?.must_change_password === false
  const [override, setOverride] = useState<RouterConfig | null>(null)
  const fetchConfig = useCallback(async () => {
    const next = await api.config()
    setOverride(null)
    return next
  }, [])
  const poll = usePolling<RouterConfig>(fetchConfig, 30_000, !ready, session.expire, ready)
  const value = useMemo<ConfigValue>(
    () => ({
      config: override ?? poll.data,
      error: poll.error,
      loading: poll.loading,
      refresh: poll.refresh,
      replace: setOverride,
    }),
    [override, poll.data, poll.error, poll.loading, poll.refresh],
  )
  return <ConfigContext.Provider value={value}>{children}</ConfigContext.Provider>
}
