import type {
  ActivityFilters,
  ActivityResponse,
  ConfigPatch,
  ConfigUpdateResponse,
  CustomProvidersResponse,
  CustomSaveInput,
  CustomSaveResponse,
  DiscoverResponse,
  DashboardUser,
  DeviceLogin,
  EvolutionResponse,
  IntegrationId,
  IntegrationsStatus,
  LimitsResponse,
  MatrixResponse,
  MatrixStatus,
  RouterConfig,
  StatsResponse,
  SystemInfo,
} from './types'
import { ApiError } from './types'

// Thin fetch wrapper matching the server's contract: JSON body, cookie
// session, no-store, 401 means "sign in again". Never caches.
export async function call<T>(path: string, body?: unknown, method = body === undefined ? 'GET' : 'POST', signal?: AbortSignal): Promise<T> {
  const init: RequestInit = {
    method,
    cache: 'no-store',
    credentials: 'same-origin',
  }
  if (signal) init.signal = signal
  if (body !== undefined) {
    init.headers = { 'Content-Type': 'application/json' }
    init.body = JSON.stringify(body)
  }
  let response: Response
  try {
    response = await fetch(path, init)
  } catch {
    throw new ApiError(0, 'Could not reach the router')
  }
  let data: unknown = null
  try {
    data = await response.json()
  } catch {
    // Non-JSON body; fall through with a status-derived message.
  }
  if (!response.ok) {
    const message =
      data && typeof data === 'object' && 'error' in data
        ? (data as { error?: { message?: string } }).error?.message
        : undefined
    const hasErrorBody = typeof message === 'string' && message.length > 0
    throw new ApiError(response.status, hasErrorBody ? message : `Request failed (HTTP ${response.status})`, hasErrorBody)
  }
  return data as T
}

export const api = {
  signIn(email: string, password: string): Promise<DashboardUser> {
    return call('/api/session', { email, password })
  },
  signOut(): Promise<{ status: string }> {
    return call('/api/logout', {})
  },
  me(): Promise<DashboardUser> {
    return call('/api/me')
  },
  changePassword(currentPassword: string, newPassword: string): Promise<{ status: string; user: DashboardUser }> {
    return call('/api/account/password', { current_password: currentPassword, new_password: newPassword })
  },
  users(): Promise<{ users: DashboardUser[] }> {
    return call('/api/users')
  },
  addUser(email: string, password: string): Promise<{ users: DashboardUser[] }> {
    return call('/api/users', { action: 'add', email, password })
  },
  resetUserPassword(email: string, password: string): Promise<{ users: DashboardUser[] }> {
    return call('/api/users', { action: 'reset_password', email, password })
  },
  removeUser(email: string): Promise<{ users: DashboardUser[] }> {
    return call('/api/users', { action: 'remove', email })
  },
  activity(filters: ActivityFilters = {}): Promise<ActivityResponse> {
    const query = new URLSearchParams()
    for (const [key, value] of Object.entries(filters)) {
      if (value !== undefined && value !== null) query.set(key, String(value))
    }
    const qs = query.toString()
    return call(`/api/activity${qs ? `?${qs}` : ''}`)
  },
  stats(): Promise<StatsResponse> {
    return call('/api/stats')
  },
  limits(opts?: { refresh?: boolean }): Promise<LimitsResponse> {
    const qs = opts?.refresh ? '?refresh=1' : ''
    return call(`/api/limits${qs}`)
  },
  config(): Promise<RouterConfig> {
    return call('/api/config')
  },
  updateConfig(patch: ConfigPatch): Promise<ConfigUpdateResponse> {
    return call('/api/config', patch)
  },
  system(): Promise<SystemInfo> {
    return call('/api/system')
  },
  setMachineLabel(machine: string): Promise<SystemInfo> {
    return call('/api/system', { machine })
  },
  matrix(): Promise<MatrixResponse> {
    return call('/api/matrix')
  },
  refreshMatrix(): Promise<MatrixStatus & { started: boolean }> {
    return call('/api/matrix/refresh', {})
  },
  integrationsStatus(): Promise<IntegrationsStatus> {
    return call('/api/integrations/status')
  },
  deviceLogin(provider: IntegrationId): Promise<DeviceLogin> {
    return call(`/api/integrations/${provider}/device-login`)
  },
  startDeviceLogin(provider: IntegrationId): Promise<DeviceLogin> {
    return call(`/api/integrations/${provider}/device-login`, {})
  },
  cancelDeviceLogin(provider: IntegrationId): Promise<DeviceLogin> {
    return call(`/api/integrations/${provider}/device-login`, { cancel: true })
  },
  evolution(): Promise<EvolutionResponse> {
    return call('/api/evolution')
  },
  setOpenRouterKey(apiKey: string): Promise<{ status: string; verified: boolean }> {
    return call('/api/integrations/openrouter', { api_key: apiKey })
  },
  removeOpenRouterKey(): Promise<{ status: string; note: string }> {
    return call('/api/integrations/openrouter', { remove: true })
  },
  verifyOpenRouterKey(): Promise<{ verified: boolean }> {
    return call('/api/integrations/openrouter/verify', {})
  },
  customProviders(): Promise<CustomProvidersResponse> {
    return call('/api/custom-providers')
  },
  /** Lists the endpoint's models. Without `apiKey`, an existing provider's saved key is used. */
  discoverCustomModels(baseUrl: string, apiKey?: string, id?: string): Promise<DiscoverResponse> {
    return call('/api/custom-providers', { action: 'discover', base_url: baseUrl, api_key: apiKey || undefined, id })
  },
  /** `apiKey`: undefined keeps the saved key, '' removes it, a value replaces it. */
  saveCustomProvider(provider: CustomSaveInput, apiKey: string | undefined, targetShare?: number): Promise<CustomSaveResponse> {
    return call('/api/custom-providers', { action: 'save', provider, api_key: apiKey, target_share: targetShare })
  },
  deleteCustomProvider(id: string): Promise<CustomSaveResponse> {
    return call('/api/custom-providers', { action: 'delete', id })
  },
}

export { ApiError }
