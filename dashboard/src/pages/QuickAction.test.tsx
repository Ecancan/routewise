import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { onTestFinished } from 'vitest'
import { toast } from 'sonner'
import { Toaster } from '@/components/ui/sonner'
import { ConfigProvider } from '@/state/config'
import { SessionProvider } from '@/state/session'
import { useSession } from '@/state/session-context'
import { RoutingPage } from './RoutingPage'

const user = { email: 'operator@example.test', must_change_password: false }
const profiles = {
  'auto-quick': { enabled: true, strategy: 'auto-fast', active_pool: 'p1', pools: { p1: { name: 'quick', models: ['opencode-go/flash'] } } },
  'auto-speed': { enabled: true, strategy: 'auto-fast', active_pool: 'p2', pools: { p2: { name: 'speed', models: ['openai-codex/gpt-luna'] } } },
  'auto-resting': { enabled: false, strategy: 'auto-fast', active_pool: 'p3', pools: { p3: { name: 'resting', models: ['openai-codex/gpt-a'] } } },
}

function fixture() {
  let saved: Record<string, unknown> = {
    routes: {}, decision_model: 'fixture/model', min_confidence: 0.6, allowed_hosts: [],
    premium_enabled: false, routing_mode: 'subscription_pool',
  }
  const writes: Record<string, unknown>[] = []
  const fetcher = vi.fn(async (path: string, init?: RequestInit) => {
    const body = init?.body && JSON.parse(String(init.body))
    const response = (data: unknown, status = 200) => new Response(JSON.stringify(data), { status })
    if (body) {
      if (path === '/api/config') { writes.push(body); saved = { ...saved, ...body }; return response({ status: 'updated', config: saved }) }
      return response({ error: { message: 'unexpected write' } }, 422)
    }
    if (path === '/api/me') return response(user)
    if (path === '/api/config') return response(saved)
    if (path === '/api/orchestration') return response({ profiles })
    if (path === '/api/orchestration/options') return response({ administrator: true, models: [], subscription_candidates: [] })
    return response({}, 404)
  })
  vi.stubGlobal('fetch', fetcher)
  return { writes }
}

beforeEach(() => {
  toast.dismiss()
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} })
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
  window.history.replaceState(null, '', 'http://localhost:3000/')
})
afterEach(() => vi.unstubAllGlobals())

function show() {
  function SignedInPage() {
    return useSession().status === 'signed_in' ? <RoutingPage /> : null
  }
  return render(<SessionProvider><ConfigProvider><SignedInPage /></ConfigProvider><Toaster /></SessionProvider>)
}

it('saves the selected quick-action profile from the decision settings', async () => {
  const scroll = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'scrollIntoView')
  Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', { configurable: true, value: vi.fn() })
  onTestFinished(() => {
    if (scroll) Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', scroll)
    else Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView')
  })
  const api = fixture()
  const event = userEvent.setup()
  show()
  const switchControl = await screen.findByRole('switch', { name: 'Quick actions' })
  expect(switchControl).toHaveAttribute('aria-checked', 'true')
  const picker = await screen.findByRole('combobox', { name: 'Quick-action profile' })
  await waitFor(() => expect(picker).toBeEnabled())
  expect(picker).toHaveTextContent('auto-quick')
  picker.focus()
  await event.keyboard('{Enter}')
  expect(screen.queryByRole('option', { name: 'auto-resting' })).not.toBeInTheDocument()
  const option = await screen.findByRole('option', { name: 'auto-speed' })
  option.focus()
  await event.keyboard('{Enter}')
  await event.click(screen.getByRole('button', { name: 'Save changes' }))
  await waitFor(() => expect(api.writes).toHaveLength(1))
  expect(api.writes[0]).toMatchObject({ quick_action: { enabled: true, profile: 'auto-speed' } })
  // Toggling the shortcut off keeps the selected profile but disables it.
  await event.click(screen.getByRole('switch', { name: 'Quick actions' }))
  expect(screen.getByRole('combobox', { name: 'Quick-action profile' })).toBeDisabled()
  await event.click(screen.getByRole('button', { name: 'Save changes' }))
  await waitFor(() => expect(api.writes).toHaveLength(2))
  expect(api.writes[1]).toMatchObject({ quick_action: { enabled: false, profile: 'auto-speed' } })
})
