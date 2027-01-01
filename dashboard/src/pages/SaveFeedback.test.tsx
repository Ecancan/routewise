import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { toast } from 'sonner'
import { Toaster } from '@/components/ui/sonner'
import { ConfigProvider } from '@/state/config'
import { SessionProvider } from '@/state/session'
import { useSession } from '@/state/session-context'
import { AccessPage } from './AccessPage'
import { AccountPage } from './AccountPage'
import { IntegrationsPage } from './IntegrationsPage'
import { PoolPage } from './PoolPage'
import { RoutingPage } from './RoutingPage'
import { SystemPage } from './SystemPage'
import { WorkerPage } from './WorkerPage'

const user = { email: 'operator@example.test', must_change_password: false }
const config = { routes: {}, decision_model: 'fixture/model', min_confidence: 0.6, allowed_hosts: [], premium_enabled: false, routing_mode: 'subscription_pool' }
const info = { machine: 'Fixture router', hostname: 'localhost', matrix: {}, session_hours: 8 }
const integrations = { openrouter: { label: 'OpenRouter', signed_in: true, state: 'key_verified' } }
const secret = 'fixture-private-message'

function fixture(matrixStarted = true, routingMode = config.routing_mode, routes: Record<string, unknown> = {}) {
  let saved = { ...config, routes, routing_mode: routingMode }
  let rejectWrite = true
  let readFails = false
  const writes: { path: string; body: Record<string, unknown> }[] = []
  const fetcher = vi.fn(async (path: string, init?: RequestInit) => {
    const body = init?.body && JSON.parse(String(init.body))
    const response = (data: unknown, status = 200) => new Response(JSON.stringify(data), { status })
    if (body) {
      writes.push({ path, body })
      if (rejectWrite) return response({ error: { message: secret } }, 422)
      if (path === '/api/config') {
        saved = { ...saved, ...body }
        return response({ status: 'updated', config: saved })
      }
      if (path === '/api/system') return response({ ...info, machine: body.machine })
      if (path === '/api/matrix/refresh') return response({ started: matrixStarted, matrix_refresh_running: matrixStarted })
      if (path === '/api/account/password') return response({ status: 'password_changed', user })
      if (path === '/api/users') return response({ users: body.action === 'remove' ? [user] : [user, { ...user, email: body.email }] })
      if (path.endsWith('/verify')) return response({ verified: true })
      if (path === '/api/integrations/openrouter') return response(body.remove ? { status: 'removed' } : { status: 'saved', verified: true })
    }
    if (path === '/api/me') return response(user)
    if (path === '/api/config') return response(saved)
    if (path === '/api/orchestration/options') return response({ administrator: true, models: ['opencode-go/family/first', 'opencode-go/family/second', 'openrouter/paid'], subscription_candidates: subscriptionChoices })
    if (readFails) return response({ error: { message: secret } }, 503)
    if (path === '/api/users') return response({ users: [user, { ...user, email: 'other@example.test' }] })
    if (path === '/api/system') return response(info)
    if (path === '/api/integrations/status') return response(integrations)
    return response({}, 404)
  })
  vi.stubGlobal('fetch', fetcher)
  return { writes, allow: () => { rejectWrite = false }, failReads: () => { readFails = true } }
}

beforeEach(() => {
  toast.dismiss()
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} })
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
  window.history.replaceState(null, '', 'http://localhost:3000/')
})
afterEach(() => vi.unstubAllGlobals())

function show(Page: React.ComponentType) {
  function SignedInPage() {
    return useSession().status === 'signed_in' ? <Page /> : null
  }
  return render(<SessionProvider><ConfigProvider><SignedInPage /></ConfigProvider><Toaster /></SessionProvider>)
}

const subscriptionChoices = [
  { provider: 'opencode-go', model: 'family/first', credential: 'opencode-go' },
  { provider: 'opencode-go', model: 'family/second', credential: 'opencode-go' },
]

it('saves exact catalog selections in priority order and retains unavailable entries across reload and mode changes', async () => {
  const scroll = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'scrollIntoView')
  Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', { configurable: true, value: vi.fn() })
  onTestFinished(() => {
    if (scroll) Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', scroll)
    else Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView')
  })
  const previous = { provider: 'anthropic', model: 'claude-older', credential: 'older-seat' }
  const api = fixture(true, 'legacy', { subscription: [previous] })
  api.allow()
  const user = userEvent.setup()
  const view = show(RoutingPage)
  const choose = async (label: string, name: string) => {
    const picker = await screen.findByRole('combobox', { name: label })
    await waitFor(() => expect(picker).toBeEnabled())
    picker.focus()
    await user.keyboard('{Enter}')
    expect(screen.queryByRole('option', { name: 'openrouter/paid' })).not.toBeInTheDocument()
    const option = await screen.findByRole('option', { name })
    option.focus()
    await user.keyboard('{Enter}')
  }
  await screen.findByRole('combobox', { name: 'Route 1' })
  expect(screen.getByRole('button', { name: 'Remove anthropic/claude-older' })).toBeDisabled()
  await choose('Add route', 'opencode-go/family/first')
  await choose('Route 2', 'opencode-go/family/second')
  expect(screen.getByRole('list', { name: 'Subscription priority' }).children).toHaveLength(2)
  await choose('Add route', 'opencode-go/family/first')
  await user.click(screen.getByRole('button', { name: 'Move opencode-go/family/second up' }))
  const changeMode = async (name: string) => {
    screen.getByRole('combobox', { name: 'Routing mode' }).focus()
    await user.keyboard('{Enter}')
    screen.getByRole('option', { name }).focus()
    await user.keyboard('{Enter}')
  }
  await changeMode('Subscription pool')
  expect(screen.queryByRole('heading', { name: 'Fixed routes' })).not.toBeInTheDocument()
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await outcome('Saved')
  const expected = [subscriptionChoices[1], previous, subscriptionChoices[0]]
  expect(api.writes[0].body).toMatchObject({ routing_mode: 'subscription_pool', routes: { subscription: expected } })
  view.unmount()
  show(RoutingPage)
  await screen.findByText('Subscription pool')
  await changeMode('Fixed routes')
  const priority = within(screen.getByRole('list', { name: 'Subscription priority' }))
  expect(priority.getAllByRole('listitem').map(row => row.querySelector('code')?.textContent)).toEqual(['opencode-go/family/second', 'anthropic/claude-older', 'opencode-go/family/first'])
  expect(priority.getByText('Not in eligible catalog')).toBeVisible()
})

async function outcome(title: string) {
  const notice = await waitFor(() => {
    const region = screen.getAllByRole('region', { name: /Notifications/ })
    expect(region).toHaveLength(1)
    return within(region[0]).getAllByText(title, { exact: true })
  })
  expect(notice).toHaveLength(1)
  expect(screen.queryByText(secret)).not.toBeInTheDocument()
}

it('shows Fixed routes for the legacy configuration value', async () => {
  fixture(true, 'legacy')
  show(RoutingPage)
  expect(await screen.findByRole('heading', { name: 'Fixed routes' })).toBeVisible()
})

it('validates and saves one shared inference timeout, without writing Codex overrides', async () => {
  const api = fixture()
  api.allow()
  show(RoutingPage)
  const input = await screen.findByLabelText('Inference timeout (seconds)')
  expect(input).toHaveValue('120')
  expect(screen.queryByText('Codex timeouts')).not.toBeInTheDocument()
  for (const value of ['0', '301', '1.5', '', '1e2', 'not a number']) {
    fireEvent.change(input, { target: { value } })
    expect(screen.getByRole('button', { name: 'Save changes' })).toBeDisabled()
    expect(input).toHaveAttribute('aria-invalid', 'true')
  }
  expect(api.writes).toHaveLength(0)
  fireEvent.change(input, { target: { value: '300' } })
  await userEvent.click(screen.getByRole('button', { name: 'Save changes' }))
  await outcome('Saved')
  expect(api.writes).toHaveLength(1)
  expect(api.writes[0].body).toHaveProperty('inference_timeout_seconds', 300)
  expect(api.writes[0].body).not.toHaveProperty('codex_first_seconds')
  expect(api.writes[0].body).not.toHaveProperty('codex_idle_seconds')
})

it.each([
  { Page: RoutingPage, key: 'simple_economy', label: 'Simple requests', role: 'switch' },
  { Page: RoutingPage, key: 'simple_reset_affinity', label: 'Reconsider previous model', role: 'switch' },
  { Page: RoutingPage, key: 'premium_enabled', label: 'Premium spending', role: 'switch' },
  { Page: RoutingPage, key: 'budget_enabled', label: 'Budget route', role: 'switch' },
  { Page: WorkerPage, key: 'claude_worker', label: 'Worker enabled', role: 'switch' },
  { Page: PoolPage, key: 'pool', label: 'Matrix file', role: 'textbox' },
  { Page: AccessPage, key: 'allowed_hosts', label: 'New host name', role: 'textbox' },
])('$key keeps a failed draft and saves only its section on retry', async ({ Page, key, label, role }) => {
  const api = fixture()
  show(Page)
  const field = await screen.findByRole(role, { name: label })
  if (role === 'switch') await userEvent.click(field)
  else await userEvent.type(field, key === 'allowed_hosts' ? 'panel.example.test' : 'fixture.json')
  if (key === 'allowed_hosts') await userEvent.click(screen.getByRole('button', { name: 'Add' }))
  const bar = screen.getByRole('region', { name: 'Unsaved changes' })
  const save = within(bar).getByRole('button', { name: 'Save changes' })
  await userEvent.click(save)
  await outcome('Error')
  expect(bar).toBeInTheDocument()
  expect(api.writes).toHaveLength(1)
  expect(api.writes[0].body).toHaveProperty(key)
  api.allow()
  await userEvent.click(save)
  await outcome('Saved')
  expect(api.writes).toEqual([api.writes[0], api.writes[0]])
  expect(bar).not.toBeInTheDocument()
})

it('System confirms one machine label write even when reload fails', async () => {
  const api = fixture()
  show(SystemPage)
  const input = await screen.findByRole('textbox', { name: 'Machine label' })
  const save = screen.getByRole('button', { name: 'Save' })
  await userEvent.clear(input)
  await userEvent.type(input, 'New fixture label')
  await userEvent.click(save)
  await outcome('Error')
  expect(input).toHaveValue('New fixture label')
  api.allow()
  api.failReads()
  const form = input.closest('form')!
  fireEvent.submit(form)
  fireEvent.submit(form)
  await outcome('Saved')
  expect(await screen.findByText(/could not refresh/i)).toBeInTheDocument()
  expect(save).toBeDisabled()
  expect(api.writes).toHaveLength(2)
})

it('Account retains the password draft on failure and clears it only after confirmation', async () => {
  const api = fixture()
  show(AccountPage)
  const current = await screen.findByLabelText('Current password')
  const next = screen.getByLabelText('New password', { exact: true })
  await userEvent.type(current, 'fixture-old')
  await userEvent.type(next, 'fixture-new')
  await userEvent.type(screen.getByLabelText('Repeat new password'), 'fixture-new')
  const save = screen.getByRole('button', { name: 'Change password' })
  await userEvent.click(save)
  await outcome('Error')
  expect(next).toHaveValue('fixture-new')
  api.allow()
  await userEvent.click(save)
  await outcome('Saved')
  expect(screen.getByLabelText('New password', { exact: true })).toHaveValue('')
  expect(api.writes).toHaveLength(2)
})

it('edits the stored key mode without re-entering or returning the secret', async () => {
  const api = fixture()
  api.allow()
  show(IntegrationsPage)
  const table = await screen.findByRole('table', { name: 'Provider API keys' })
  await userEvent.click(within(table).getByRole('button', { name: 'Edit' }))
  expect(screen.getByLabelText('Replace API key')).toHaveValue('')
  await userEvent.click(screen.getByLabelText('Use this key for usage only'))
  api.failReads()
  await userEvent.click(screen.getByRole('button', { name: 'Save changes' }))
  await outcome('Saved')
  expect(api.writes).toEqual([{ path: '/api/integrations/openrouter', body: { usage_only: true } }])
  expect(within(table).getByText('Usage only')).toBeVisible()
})

it.each(['save', 'remove'])('preserves a newer Claude disconnect during provider %s when refresh fails', async (action) => {
  const api = fixture()
  api.allow()
  const fetcher = vi.mocked(fetch)
  const status = (signed_in: boolean) => Response.json({
    ...integrations, 'claude-code': { label: 'Claude Code', signed_in },
  })
  const original = fetcher.getMockImplementation()!
  let connected = true
  let finish!: () => void
  const pending = new Promise<void>((resolve) => { finish = resolve })
  fetcher.mockImplementation(async (path, init) => {
    if (path === '/api/integrations/status' && connected) return status(true)
    if (path === '/api/integrations/openrouter') await pending
    return original(path, init)
  })
  show(IntegrationsPage)
  await screen.findByText('Claude Code')
  expect(screen.queryByText('Set up a Claude subscription')).not.toBeInTheDocument()
  if (action === 'save') {
    await userEvent.click(screen.getByRole('button', { name: 'Edit' }))
    await userEvent.type(screen.getByLabelText('Replace API key'), 'fixture-only')
    await userEvent.click(screen.getByRole('button', { name: 'Verify and save' }))
  } else {
    await userEvent.click(screen.getByRole('button', { name: 'Remove key' }))
    await userEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Remove' }))
  }
  connected = false
  fetcher.mockResolvedValueOnce(status(false))
  await userEvent.click(screen.getByRole('button', { name: 'Check again' }))
  const setup = await screen.findByText('Set up a Claude subscription')
  api.failReads()
  finish()
  await screen.findByText(/Could not refresh integration status/)
  expect(setup).toBeInTheDocument()
})

it('Integrations retains a rejected key and clears it after confirmed retry', async () => {
  const api = fixture()
  show(IntegrationsPage)
  await userEvent.click(await screen.findByRole('button', { name: 'Edit' }))
  const input = await screen.findByLabelText('Replace API key')
  await userEvent.type(input, 'fixture-only')
  const save = screen.getByRole('button', { name: 'Verify and save' })
  await userEvent.click(save)
  await outcome('Error')
  expect(input).toHaveValue('fixture-only')
  api.allow()
  api.failReads()
  await userEvent.click(save)
  await outcome('Saved')
  expect(screen.queryByLabelText('Replace API key')).not.toBeInTheDocument()
  expect(await screen.findByText(/could not refresh/i)).toBeInTheDocument()
  expect(api.writes).toHaveLength(2)
})

it('Access account writes apply the confirmed list and keep a failed dialog draft', async () => {
  const api = fixture()
  show(AccessPage)
  await userEvent.click(await screen.findByRole('button', { name: 'Add account' }))
  const dialog = within(screen.getByRole('dialog'))
  await userEvent.type(dialog.getByLabelText('E-mail'), 'new@example.test')
  await userEvent.type(dialog.getByLabelText('Temporary password'), 'fixture-draft')
  await userEvent.click(dialog.getByRole('button', { name: 'Add account' }))
  await outcome('Error')
  expect(dialog.getByLabelText('Temporary password')).toHaveValue('fixture-draft')
  api.allow()
  api.failReads()
  await userEvent.click(dialog.getByRole('button', { name: 'Add account' }))
  await outcome('Saved')
  expect(await screen.findByText('new@example.test')).toBeInTheDocument()
  await userEvent.click(screen.getByRole('button', { name: 'Set password' }))
  const reset = within(screen.getByRole('dialog'))
  await userEvent.type(reset.getByLabelText('Temporary password'), 'fixture-reset')
  await userEvent.click(reset.getByRole('button', { name: 'Set password' }))
  await screen.findByText('Temporary password updated')
  await userEvent.click(screen.getByRole('button', { name: 'Remove' }))
  await userEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Remove' }))
  await screen.findByText('Account removed')
  expect(screen.queryByText('new@example.test')).not.toBeInTheDocument()
  expect(api.writes.map(({ body }) => body.action)).toEqual(['add', 'add', 'reset_password', 'remove'])
})

it.each([true, false])('System matrix: only a confirmed schedule is Saved (started=%s)', async (started) => {
  const api = fixture(started)
  show(SystemPage)
  api.allow()
  const button = await screen.findByRole('button', { name: 'Rebuild now' })
  await userEvent.click(button)
  await outcome(started ? 'Saved' : 'Error')
  expect(api.writes).toEqual([{ path: '/api/matrix/refresh', body: {} }])
  if (started) expect(button).toBeDisabled()
  else expect(screen.queryByText('Saved')).not.toBeInTheDocument()
})

it('Integrations verification is not Saved; confirmed removal uses the shared toast', async () => {
  const api = fixture()
  show(IntegrationsPage)
  api.allow()
  await userEvent.click(await screen.findByRole('button', { name: 'Verify current key' }))
  await screen.findByText('OpenRouter accepted the key')
  expect(screen.queryByText('Saved')).not.toBeInTheDocument()
  api.failReads()
  await userEvent.click(screen.getByRole('button', { name: 'Remove key' }))
  await userEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Remove' }))
  await outcome('Saved')
  expect(screen.queryByRole('button', { name: 'Remove key' })).not.toBeInTheDocument()
  expect(api.writes).toHaveLength(2)
})
