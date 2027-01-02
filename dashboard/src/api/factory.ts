import { call } from './client'

export type MergeMode = 'manual' | 'after_tests'
export const factoryRoles = ['plan', 'edit', 'fix', 'review'] as const
export type FactoryRole = typeof factoryRoles[number]
export type RoleOrder = Record<FactoryRole, string[]>
export type RoleTarget = { adapter: string; model: string; billing: 'free' | 'subscription'; roles: FactoryRole[] }

export type FactoryPolicy = {
  project: string
  merge_mode: MergeMode
  required_checks: string[]
  revision: number
  roles?: RoleOrder
  max_target_attempts?: number
  role_targets?: Record<string, RoleTarget>
}

type PolicyUpdate = Omit<FactoryPolicy, 'project' | 'role_targets'>
const path = '/api/factory/policies'
const sameOrder = (a: string[], b: string[]) => a.length === b.length && a.every((id, index) => id === b[index])

function validRoles(entry: Partial<FactoryPolicy>) {
  const { roles, role_targets: targets, max_target_attempts: limit } = entry
  if (roles === undefined && targets === undefined && limit === undefined) return true
  return roles && targets && typeof targets === 'object' && !Array.isArray(targets)
    && typeof limit === 'number' && Number.isInteger(limit) && limit >= 1 && limit <= 3
    && Object.values(targets).every(t => t && typeof t.adapter === 'string' && typeof t.model === 'string'
      && (t.billing === 'free' || t.billing === 'subscription') && Array.isArray(t.roles)
      && t.roles.every(role => factoryRoles.includes(role)))
    && factoryRoles.every(role => Array.isArray(roles[role]) && roles[role].every(id => typeof id === 'string'))
}

function isPolicy(value: unknown): value is FactoryPolicy {
  if (!value || typeof value !== 'object') return false
  const entry = value as Partial<FactoryPolicy>
  return typeof entry.project === 'string' && entry.project.length > 0
    && (entry.merge_mode === 'manual' || entry.merge_mode === 'after_tests')
    && Array.isArray(entry.required_checks) && entry.required_checks.every(check => typeof check === 'string')
    && typeof entry.revision === 'number' && Number.isSafeInteger(entry.revision) && entry.revision >= 0
    && Boolean(validRoles(entry))
}

export async function listFactoryPolicies(signal: AbortSignal) {
  const data = await call<{ policies?: unknown } | null>(path, undefined, 'GET', signal)
  const entries = data?.policies
  if (!Array.isArray(entries) || !entries.every(isPolicy)
    || new Set(entries.map(entry => entry.project)).size !== entries.length) throw new Error('Invalid policy list')
  return entries
}

export async function saveFactoryPolicy(project: string, update: PolicyUpdate, signal: AbortSignal) {
  const entry = await call<unknown>(`${path}/${encodeURIComponent(project)}`, update, 'PUT', signal)
  if (!isPolicy(entry) || entry.project !== project || entry.revision <= update.revision
    || entry.merge_mode !== update.merge_mode || entry.required_checks.length !== update.required_checks.length
    || entry.required_checks.some((check, index) => check !== update.required_checks[index])
    || (update.roles && (!entry.roles || entry.max_target_attempts !== update.max_target_attempts
      || factoryRoles.some(role => !sameOrder(entry.roles![role], update.roles![role]))))) {
    throw new Error('Invalid policy acknowledgement')
  }
  return entry
}
