import type { RouteCandidate, RoutedProvider } from '@/api/types'
import { useConfig } from '@/state/config-context'

export const ROUTED_PROVIDERS: RoutedProvider[] = ['openai-codex', 'anthropic', 'opencode-go', 'opencode-console', 'openrouter']
export const ALL_PROVIDERS = [...ROUTED_PROVIDERS, 'claude-code'] as const

export const PROVIDER_LABELS: Record<string, string> = {
  'openai-codex': 'ChatGPT / Codex',
  anthropic: 'Claude',
  'claude-code': 'Claude Code',
  'opencode-go': 'OpenCode Go',
  'opencode-console': 'OpenCode Console',
  openrouter: 'OpenRouter',
}

/** Display name for any provider id; custom APIs show their configured name when known. */
export function providerLabel(provider: string, customLabels?: Record<string, string>): string {
  if (PROVIDER_LABELS[provider]) return PROVIDER_LABELS[provider]
  if (customLabels?.[provider]) return customLabels[provider]
  return provider.startsWith('custom-') ? provider.slice('custom-'.length) : provider
}

/** `providerLabel` that knows the configured custom API names (when the config is loaded). */
export function useProviderLabel(): (provider: string) => string {
  const config = useConfig().config
  const custom = Object.fromEntries((config?.custom_providers ?? []).map((c) => [c.id, c.label]))
  return (provider) => providerLabel(provider, custom)
}

export const isCustomProvider = (provider: string) => provider.startsWith('custom-')

export const MODEL_RE = /^[A-Za-z0-9][A-Za-z0-9._:/+-]{0,199}$/

/** Mirrors management.validate(): Claude ids only via anthropic/claude-code, GPT ids only via openai-codex. */
export function modelProblem(provider: string, model: string): string | null {
  if (!MODEL_RE.test(model)) return 'Letters, numbers and . _ : / + - only'
  // Custom gateways may serve any vendor's models.
  if (isCustomProvider(provider)) return null
  const low = model.toLowerCase()
  const bare = low.split('/').pop() ?? low
  if (low.includes('claude') && provider !== 'anthropic' && provider !== 'claude-code') return 'Claude models need the anthropic provider'
  if ((bare.startsWith('gpt-') || low.includes('/gpt-') || low.includes('chatgpt')) && provider !== 'openai-codex')
    return 'GPT models need the openai-codex provider'
  if (provider === 'openrouter' && !model.includes('/')) return 'OpenRouter models are vendor/model'
  return null
}

export function candidatesValid(items: RouteCandidate[]): boolean {
  return items.every((item) => modelProblem(item.provider, item.model) === null)
}
