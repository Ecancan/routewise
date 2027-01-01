import { call } from './client'

export type MergeMode = 'manual' | 'after_tests'

export type FactoryPolicy = {
  project: string
  merge_mode: MergeMode
  required_checks: string[]
  revision: number
}

type PolicyUpdate = Omit<FactoryPolicy, 'project'>
const path = '/api/factory/policies'

function isPolicy(value: unknown): value is FactoryPolicy {
  if (!value || typeof value !== 'object') return false
  const entry = value as Partial<FactoryPolicy>
  return typeof entry.project === 'string' && entry.project.length > 0
    && (entry.merge_mode === 'manual' || entry.merge_mode === 'after_tests')
    && Array.isArray(entry.required_checks) && entry.required_checks.every(check => typeof check === 'string')
    && typeof entry.revision === 'number' && Number.isSafeInteger(entry.revision) && entry.revision >= 0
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
    || entry.required_checks.some((check, index) => check !== update.required_checks[index])) {
    throw new Error('Invalid policy acknowledgement')
  }
  return entry
}
