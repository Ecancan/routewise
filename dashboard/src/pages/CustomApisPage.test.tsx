import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ConfigProvider } from '@/state/config'
import { SessionProvider } from '@/state/session'
import { CustomApisPage } from './CustomApisPage'

type Handler = (url: string, body: Record<string, unknown> | undefined) => { status: number; body: unknown }

function mockFetch(handler: Handler) {
  const fn = vi.fn(async (url: string, init?: RequestInit) => {
    const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : undefined
    const out = handler(url, body)
    return { ok: out.status < 400, status: out.status, json: async () => out.body }
  })
  vi.stubGlobal('fetch', fn)
  return fn
}

const posts = (fn: ReturnType<typeof mockFetch>) =>
  fn.mock.calls
    .filter(([url, init]) => url === '/api/custom-providers' && init?.method === 'POST')
    .map(([, init]) => JSON.parse(String(init?.body)) as Record<string, unknown>)

function renderPage() {
  return render(
    <SessionProvider>
      <ConfigProvider>
        <CustomApisPage />
      </ConfigProvider>
    </SessionProvider>,
  )
}

const LIMITS = { max_providers: 10, max_models: 200, default_share: 0.1 }
const GROQ = {
  id: 'custom-groq',
  label: 'Groq',
  base_url: 'https://api.groq.com/openai/v1',
  billing: 'per_token',
  enabled: true,
  models: [{ id: 'llama-3.3-70b-versatile', benchmark_slugs: ['meta-llama/llama-3.3-70b-instruct'] }],
  key_configured: true,
  in_pool: true,
  target_share: 0.2,
}

// Radix Switch/Checkbox measure themselves; jsdom has no ResizeObserver.
class NoopResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

describe('CustomApisPage', () => {
  beforeEach(() => vi.stubGlobal('ResizeObserver', NoopResizeObserver))
  afterEach(() => vi.unstubAllGlobals())

  it('adds an endpoint: fetches its models, keeps the suggested benchmark slug and saves the choice', async () => {
    const fetchMock = mockFetch((url, body) => {
      if (url === '/api/me') return { status: 200, body: { email: 'ops@example.com', must_change_password: false } }
      if (url === '/api/config') return { status: 200, body: { routes: {} } }
      if (url !== '/api/custom-providers') return { status: 404, body: {} }
      if (!body) return { status: 200, body: { providers: [], ...LIMITS } }
      if (body.action === 'discover')
        return {
          status: 200,
          body: {
            benchmarks_available: true,
            models: [
              { id: 'llama-3.3-70b-instruct', suggested_slugs: ['meta-llama/llama-3.3-70b-instruct'] },
              { id: 'whisper-large-v3', suggested_slugs: [] },
            ],
          },
        }
      return { status: 200, body: { status: 'saved', id: 'custom-groq', providers: [GROQ], matrix_refresh_started: true } }
    })
    renderPage()
    await waitFor(() => expect(fetchMock).toHaveBeenCalledWith('/api/config', expect.anything()))
    await userEvent.click((await screen.findAllByRole('button', { name: /Add custom API/ }))[0])
    const dialog = await screen.findByRole('dialog')
    await userEvent.type(within(dialog).getByLabelText('Name'), 'Groq')
    await userEvent.type(within(dialog).getByLabelText('Base URL'), 'https://api.groq.com/openai/v1')
    await userEvent.type(within(dialog).getByLabelText('API key'), 'gsk_test_key')
    const save = within(dialog).getByRole('button', { name: 'Add and rebuild matrix' })
    expect(save).toBeDisabled()
    await userEvent.click(within(dialog).getByRole('button', { name: /Fetch models/ }))
    expect(await within(dialog).findByLabelText('Benchmark slug for llama-3.3-70b-instruct')).toHaveValue('meta-llama/llama-3.3-70b-instruct')
    expect(posts(fetchMock)[0]).toEqual({ action: 'discover', base_url: 'https://api.groq.com/openai/v1', api_key: 'gsk_test_key' })
    await userEvent.click(within(dialog).getByRole('checkbox', { name: 'Use llama-3.3-70b-instruct' }))
    await userEvent.type(within(dialog).getByLabelText('Input price for llama-3.3-70b-instruct'), '0.59')
    await userEvent.click(save)
    expect(posts(fetchMock)[1]).toEqual({
      action: 'save',
      api_key: 'gsk_test_key',
      target_share: 0.1,
      provider: {
        label: 'Groq',
        base_url: 'https://api.groq.com/openai/v1',
        billing: 'per_token',
        enabled: true,
        models: [{ id: 'llama-3.3-70b-instruct', benchmark_slugs: ['meta-llama/llama-3.3-70b-instruct'], input_usd_per_m: 0.59 }],
      },
    })
  })

  it('edits without resending the saved key and removes a provider', async () => {
    const fetchMock = mockFetch((url, body) => {
      if (url === '/api/me') return { status: 200, body: { email: 'ops@example.com', must_change_password: false } }
      if (url === '/api/config') return { status: 200, body: { routes: {} } }
      if (!body) return { status: 200, body: { providers: [GROQ], ...LIMITS } }
      return { status: 200, body: { status: body.action === 'delete' ? 'deleted' : 'saved', id: 'custom-groq', providers: [], matrix_refresh_started: true } }
    })
    renderPage()
    await waitFor(() => expect(fetchMock).toHaveBeenCalledWith('/api/config', expect.anything()))
    expect(await screen.findByText('Groq')).toBeInTheDocument()
    expect(screen.getByText('20%')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Edit' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByLabelText('Benchmark slug for llama-3.3-70b-versatile')).toHaveValue('meta-llama/llama-3.3-70b-instruct')
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save changes' }))
    const saved = posts(fetchMock)[0]
    expect(saved.action).toBe('save')
    expect('api_key' in saved).toBe(false)
    expect(saved.target_share).toBe(0.2)
    expect((saved.provider as { id: string }).id).toBe('custom-groq')

    await userEvent.click(await screen.findByRole('button', { name: 'Remove' }))
    await userEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Remove' }))
    expect(posts(fetchMock).at(-1)).toEqual({ action: 'delete', id: 'custom-groq' })
  })
})
