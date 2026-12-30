import { createContext, useCallback, useContext, useRef, useState } from 'react'
import { notifySaved, notifySaveError } from '@/lib/save-feedback'
import { api } from '@/api/client'
import type { RouterConfig } from '@/api/types'

export interface ConfigValue {
  config: RouterConfig | null
  error: string | null
  loading: boolean
  refresh: () => Promise<void>
  replace: (config: RouterConfig) => void
}

export const ConfigContext = createContext<ConfigValue | null>(null)

export function useConfig(): ConfigValue {
  const value = useContext(ConfigContext)
  if (!value) throw new Error('useConfig must be used inside ConfigProvider')
  return value
}

type Section<K extends keyof RouterConfig> = Pick<RouterConfig, K>

export interface ConfigEditor<K extends keyof RouterConfig> {
  draft: Section<K> | null
  dirty: boolean
  saving: boolean
  update: (fn: (draft: Section<K>) => Section<K>) => void
  save: () => Promise<void>
  discard: () => void
}

function pick<K extends keyof RouterConfig>(config: RouterConfig, keys: readonly K[]): Section<K> {
  const out = {} as Section<K>
  for (const key of keys) {
    if (config[key] !== undefined) out[key] = structuredClone(config[key])
  }
  return out
}

/**
 * Local draft of a slice of routes.json. The saved config keeps polling in the
 * background; the draft only resyncs from it while nothing is being edited.
 * Save sends just this slice, so two pages never overwrite each other.
 */
export function useConfigEditor<K extends keyof RouterConfig>(keys: readonly K[]): ConfigEditor<K> {
  const { config, replace } = useConfig()
  const keysRef = useRef(keys)
  const [draft, setDraft] = useState<Section<K> | null>(config ? pick(config, keys) : null)
  const [source, setSource] = useState(config)
  const [dirty, setDirty] = useState(false)
  const inFlight = useRef(false)
  const revision = useRef(0)
  const [saving, setSaving] = useState(false)

  if (config !== source) {
    setSource(config)
    if (config && !dirty) setDraft(pick(config, keys))
  }

  const update = useCallback((fn: (draft: Section<K>) => Section<K>) => {
    revision.current += 1
    setDraft((prev) => (prev ? fn(prev) : prev))
    setDirty(true)
  }, [])

  const discard = useCallback(() => {
    if (config) setDraft(pick(config, keysRef.current))
    setDirty(false)
  }, [config])

  const save = useCallback(async () => {
    if (!draft || !dirty || inFlight.current) return
    inFlight.current = true
    const savedRevision = revision.current
    setSaving(true)
    try {
      const result = await api.updateConfig(draft)
      if (result?.status !== 'updated' || !result.config) throw new Error('Unconfirmed update')
      replace(result.config)
      if (revision.current === savedRevision) {
        setDraft(pick(result.config, keysRef.current))
        setDirty(false)
      }
      notifySaved('The router uses these settings from the next request')
    } catch (err) {
      notifySaveError(err)
    } finally {
      inFlight.current = false
      setSaving(false)
    }
  }, [dirty, draft, replace])

  return { draft, dirty, saving, update, save, discard }
}
