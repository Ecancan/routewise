import { act, cleanup, render, renderHook, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import App from './App'
import { usePolling } from '@/state/usePolling'
import { api } from '@/api/client'
import { ConfigProvider } from '@/state/config'
import { SessionProvider } from '@/state/session'
import { TooltipProvider } from '@/components/ui/tooltip'

const user = { email: 'operator@example.test', must_change_password: false }
const response = (body: unknown, status = 200) => Response.json(body, { status })
function mount(hash: string, signedIn = false, intercept?: (path: string) => Promise<Response> | Response | undefined) {
  window.history.replaceState(null, '', hash)
  const fetcher = vi.fn(async (url: string) => intercept?.(url) ?? (
    url === '/api/integrations/status' ? response({}) :
    url === '/api/session' || (url === '/api/me' && signedIn) ? response(user) : response({}, 401)
  ))
  vi.stubGlobal('fetch', fetcher)
  render(<SessionProvider><ConfigProvider><TooltipProvider><App /></TooltipProvider></ConfigProvider></SessionProvider>)
  return fetcher
}

beforeEach(() => vi.stubGlobal('matchMedia', vi.fn(() => ({ matches: false, addEventListener() {}, removeEventListener() {} }))))
afterEach(() => { cleanup(); vi.unstubAllGlobals() })

function mountWorker(status: () => Response | Promise<Response>) {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] })
  mount('#/worker', true, path => {
    if (path === '/api/config') return response({})
    if (path === '/api/integrations/status') return status()
  })
}

afterEach(() => vi.useRealTimers())

const connected = () => response({ 'claude-code': { signed_in: true } })

it('keeps the worker draft through a transient poll failure', async () => {
  const status = vi.fn(connected).mockImplementationOnce(connected).mockImplementationOnce(() => response({}, 503))
  mountWorker(status)
  const model = await screen.findByPlaceholderText('claude-sonnet-5-5')
  await userEvent.type(model, 'draft')
  await act(() => vi.advanceTimersByTimeAsync(60_000))
  expect(status).toHaveBeenCalledTimes(2)
  expect(screen.queryByDisplayValue('draft')).toBe(model)
  await act(() => vi.advanceTimersByTimeAsync(60_000))
  expect(screen.queryByDisplayValue('draft')).toBe(model)
})

it('retries an initial worker status error without leaving the route', async () => {
  mountWorker(vi.fn(connected).mockImplementationOnce(() => response({}, 503)))
  await userEvent.click(await screen.findByRole('button', { name: 'Retry' }))
  await screen.findByPlaceholderText('claude-sonnet-5-5')
})

it('waits for changed worker status after reauthentication', async () => {
  let resolveStatus!: (value: Response) => void
  const next = new Promise<Response>(resolve => { resolveStatus = resolve })
  mountWorker(vi.fn<() => Response | Promise<Response>>(() => next)
    .mockImplementationOnce(connected).mockImplementationOnce(() => response({}, 401)))
  await screen.findByPlaceholderText('claude-sonnet-5-5')
  await act(() => vi.advanceTimersByTimeAsync(60_000))
  await userEvent.type(await screen.findByLabelText('E-mail'), user.email)
  await userEvent.type(screen.getByLabelText('Password'), 'fixture-only')
  await userEvent.click(screen.getByRole('button', { name: 'Sign in' }))
  expect(screen.queryByPlaceholderText('claude-sonnet-5-5')).toBeNull()
  expect(screen.getByText('Checking Claude Code connection')).toBeTruthy()
  expect(screen.queryByRole('link', { name: /worker/i })).toBeNull()
  await act(async () => resolveStatus(response({ 'claude-code': { signed_in: false } })))
  expect(window.location.hash).toBe('#/integrations')
})

it('ignores a pending worker status 401 after unmount', async () => {
  let finish!: (value: Response) => void
  const pending = new Promise<Response>(resolve => { finish = resolve })
  const expire = vi.fn()
  const { unmount } = renderHook(() => usePolling(() => pending.then(async res => {
    if (!res.ok) throw { status: res.status }
    return res.json()
  }), 60_000, false, expire))
  unmount()
  await act(async () => finish(response({}, 401)))
  expect(expire).not.toHaveBeenCalled()
})

it.each(['#/limits', '#/models'])('protects Models from %s and resumes after sign-in', async hash => {
  const requests = mount(hash, false, path => {
    if (path === '/api/config') return response({})
    if (path === '/api/orchestration') return response({ catalog: {}, profiles: {}, agents: {}, clients: {}, workflows: {}, scheduler: {} })
    if (path === '/api/orchestration/options') return response({ models: [], administrator: false })
  })
  if (hash === '#/limits') await userEvent.click(await screen.findByRole('link', { name: 'Models, sign-in required' }))
  await screen.findByText('Sign in to continue to Models')
  expect(requests.mock.calls.some(([path]) => path.startsWith('/api/orchestration'))).toBe(false)
  await userEvent.type(screen.getByLabelText('E-mail'), user.email)
  await userEvent.type(screen.getByLabelText('Password'), 'fixture-only')
  await userEvent.click(screen.getByRole('button', { name: 'Sign in' }))
  await screen.findByRole('heading', { name: 'Direct catalog' })
  expect(screen.getByRole('link', { name: 'Models' })).toHaveAttribute('aria-current', 'page')
  const orchestration = screen.getByRole('link', { name: 'Orchestration' })
  expect(orchestration).toHaveAccessibleDescription('Beta')
  await userEvent.click(orchestration)
  await screen.findByRole('button', { name: 'Agents', pressed: true })
  expect(screen.queryByRole('button', { name: 'Models' })).not.toBeInTheDocument()
  expect(screen.queryByRole('heading', { name: 'Direct catalog' })).not.toBeInTheDocument()
})

it('marks protected navigation and uses the same destination-aware login on click and direct hash', async () => {
  mount('#/limits')
  const link = await screen.findByRole('link', { name: 'Orchestration, sign-in required' })
  expect(link).toHaveTextContent('Beta')
  expect(link).toHaveAccessibleDescription('Beta')
  const custom = screen.getByRole('link', { name: 'Custom APIs, sign-in required' })
  expect(custom).not.toHaveTextContent('Beta')
  expect(custom).not.toHaveAccessibleDescription()
  expect(link).toHaveAttribute('href', '#/orchestration')
  expect(screen.getByRole('link', { name: 'Limits' })).toHaveAttribute('aria-current', 'page')
  await userEvent.click(link)
  await screen.findByText('Sign in to continue to Orchestration')
  expect(window.location.hash).toBe('#/orchestration')
  cleanup()
  mount('#/swarm')
  await screen.findByText('Sign in to continue to Orchestration')
})

it.each(['#/orchestration', '#/swarm'])('loads only the canonical API after signing in at %s', async hash => {
  const requests = mount(hash, false, path => {
    if (path === '/api/config') return response({})
    if (path === '/api/orchestration') return response({ catalog: {}, profiles: {}, agents: {}, clients: {}, workflows: {}, scheduler: {} })
    if (path === '/api/orchestration/options') return response({ models: [], administrator: false })
  })
  await screen.findByText('Sign in to continue to Orchestration')
  expect(requests.mock.calls.some(([path]) => /^\/api\/(orchestration|swarm)/.test(path))).toBe(false)
  await userEvent.type(screen.getByLabelText('E-mail'), user.email)
  await userEvent.type(screen.getByLabelText('Password'), 'fixture-only')
  await userEvent.click(screen.getByRole('button', { name: 'Sign in' }))
  await screen.findByRole('button', { name: 'Workflows' })
  expect(requests.mock.calls.map(([path]) => path).filter(path => /^\/api\/(orchestration|swarm)/.test(path)))
    .toEqual(['/api/orchestration', '/api/orchestration/options'])
})

it('does not let a late sign-in navigate away from the newer hash', async () => {
  let release!: (result: Response) => void
  mount('#/swarm', false, (path) => {
    if (path === '/api/session') return new Promise((resolve) => { release = resolve })
    if (path === '/api/config') return response({})
  })
  await userEvent.type(await screen.findByLabelText('E-mail'), user.email)
  await userEvent.type(screen.getByLabelText('Password'), 'fixture-only')
  await userEvent.click(screen.getByRole('button', { name: 'Sign in' }))
  await userEvent.click(screen.getByRole('link', { name: 'Continue to the public overview' }))
  await screen.findByRole('link', { name: 'Overview' })
  await act(async () => release(response(user)))
  expect(window.location.hash).toBe('#/overview')
  expect(screen.getByRole('button', { name: user.email })).toBeInTheDocument()
})

it('returns a private 401 to login without treating 403 or provider credentials as session expiry', async () => {
  let status = 403
  mount('#/limits', true, (path) => {
    if (path === '/api/config' || path === '/api/limits') return response({})
    if (path === '/api/integrations/openrouter/verify') return response({ error: { message: 'Provider credentials rejected' } }, 401)
    if (path === '/api/system') return response({ error: { message: 'Request refused' } }, status)
  })
  await screen.findByRole('button', { name: user.email })
  await act(async () => {
    await expect(api.system()).rejects.toMatchObject({ status: 403 })
    await expect(api.verifyOpenRouterKey()).rejects.toMatchObject({ status: 401 })
  })
  expect(screen.getByRole('button', { name: user.email })).toBeInTheDocument()
  await act(async () => { window.location.hash = '/system' })
  await screen.findByText('Request refused')
  status = 401
  await act(async () => { await expect(api.system()).rejects.toMatchObject({ status: 401 }) })
  await screen.findByText('Sign in to continue to System')
  expect(window.location.hash).toBe('#/system')
})

it('keeps the requested hash while requiring an initial password change', async () => {
  const fetcher = mount('#/swarm', true, (path) => path === '/api/me' ? response({ ...user, must_change_password: true }) : undefined)
  await screen.findByRole('heading', { name: 'Account' })
  expect(screen.getByLabelText('Current password')).toBeVisible()
  expect(window.location.hash).toBe('#/swarm')
  expect(fetcher.mock.calls.some(([path]) => (/^\/api\/(orchestration|swarm)/.test(path) || path === '/api/config'))).toBe(false)
})

it('drops late private success and unauthorized responses from before logout', async () => {
  let releaseSuccess!: (result: Response) => void
  let releaseDenied!: (result: Response) => void
  mount('#/limits', true, (path) => {
    if (path === '/api/config' || path === '/api/limits' || path === '/api/logout') return response({})
    if (path === '/api/system') return new Promise((resolve) => { releaseSuccess = resolve })
    if (path === '/api/users') return new Promise((resolve) => { releaseDenied = resolve })
  })
  const menu = await screen.findByRole('button', { name: user.email })
  const success = expect(api.system()).rejects.toThrow('Session changed')
  const denied = expect(api.users()).rejects.toThrow('Session changed')
  await userEvent.click(menu)
  await userEvent.click(await screen.findByRole('menuitem', { name: 'Sign out' }))
  await userEvent.click(await screen.findByRole('button', { name: 'Sign in' }))
  await userEvent.type(await screen.findByLabelText('E-mail'), user.email)
  await userEvent.type(screen.getByLabelText('Password'), 'fixture-only')
  await userEvent.click(screen.getByRole('button', { name: 'Sign in' }))
  await screen.findByRole('button', { name: user.email })
  await act(async () => {
    releaseSuccess(response({ hostname: 'private-old-host' }))
    releaseDenied(response({}, 401))
    await Promise.all([success, denied])
  })
  expect(screen.getByRole('button', { name: user.email })).toBeInTheDocument()
  expect(screen.queryByText('private-old-host')).not.toBeInTheDocument()
})
