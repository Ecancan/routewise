import type { ProfilePool } from '@/api/orchestration'

export const maxPools = 32
export const maxModels = 2048
export const fullModelId = (id: string) => id.length <= 256 && /^[A-Za-z0-9_-]{1,64}(?:\/[A-Za-z0-9_.:@+-]+)+$/u.test(id) && !id.split('/').some(part => part === '.' || part === '..')
export const nameValid = (name: string) => /[^\p{White_Space}]/u.test(name) && new TextEncoder().encode(name).length <= 120 && !/\p{Cc}/u.test(name)

export function poolIssue(pool: ProfilePool) {
  if (!nameValid(pool.name)) return 'Enter a name of up to 120 UTF-8 bytes, without control characters.'
  if (!pool.models.length) return 'Add at least one model from the catalog.'
  if (pool.models.length > maxModels || new Set(pool.models).size !== pool.models.length || !pool.models.every(fullModelId)) return 'Use up to 2,048 distinct full model IDs.'
  return ''
}