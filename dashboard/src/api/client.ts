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

let generation = 0
const expiryListeners = new Set<() => void>()

export function advanceSession() {
  return ++generation
}

export function watchSessionExpiry(listener: () => void) {
  expiryListeners.add(listener)
  return () => { expiryListeners.delete(listener) }
}

function isSessionDenial(url: string, method: string, message?: string) {
  const [path, query] = url.split('?')
  if (['/api/stats', '/api/activity/summary', '/api/me', '/api/session', '/api/logout'].includes(path)) return false
  if (path === '/api/limits' && !new URLSearchParams(query).has('refresh')) return false
  // Provider requests may report an upstream 401. Only dashboard auth errors
  // from these operations should send the operator to the account login.
  const providerOperation = path.startsWith('/api/integrations/') && path !== '/api/integrations/status'
    || path === '/api/custom-providers' && method !== 'GET'
  return !providerOperation || message === 'Sign in to continue' || message === 'invalid local bearer token'
}

// Scope responses to the session that issued them, including personalized public reads.
export async function call<T>(path: string, body?: unknown, method = body === undefined ? 'GET' : 'POST', signal?: AbortSignal): Promise<T> {
  const startedIn = generation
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
  if (signal?.aborted) throw new DOMException('Request aborted', 'AbortError')
  if (startedIn !== generation) throw new Error('Session changed')
  if (!response.ok) {
    const message =
      data && typeof data === 'object' && 'error' in data
        ? (data as { error?: { message?: string } }).error?.message
        : undefined
    const hasErrorBody = typeof message === 'string' && message.length > 0
    if (response.status === 401 && isSessionDenial(path, method, message)) {
      expiryListeners.forEach((listener) => listener())
    }
    throw new ApiError(response.status, hasErrorBody ? message : `Request failed (HTTP ${response.status})`, hasErrorBody)
  }
  return data as T
}

export type AcpToolsPolicy = { enabled: boolean; allowed: string[]; blocked: string[] }

export type AcpMcpServer = {
  name: string
  type?: 'stdio' | 'http' | 'sse'
  command?: string
  args?: string[]
  env?: Record<string, string>
  url?: string
  headers?: Record<string, string>
}

export type AcpStatus = {
  policy: { enabled: boolean; tools: AcpToolsPolicy; mcp: AcpMcpServer[] } & Record<'openai-codex' | 'claude-code', 'auto' | 'acp' | 'native'>
  installed: Record<'openai-codex' | 'claude-code', boolean>
  available: string[]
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
  activitySummary(days: number): Promise<{ total: number }> {
    return call(`/api/activity/summary?days=${days}`)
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
  acp(policy?: AcpStatus['policy']): Promise<AcpStatus> {
    return call('/api/acp', policy)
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
