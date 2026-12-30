import { api } from '@/api/client'
import type { IntegrationsStatus } from '@/api/types'
import { useSession } from './session-context'
import { usePolling } from './usePolling'

export function useIntegrationStatus(enabled = true) {
  const session = useSession()
  return usePolling<IntegrationsStatus>(api.integrationsStatus, 60_000, false, session.expire, enabled)
}
