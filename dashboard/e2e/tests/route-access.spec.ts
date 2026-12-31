import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'
import path from 'node:path'
import { ARTIFACTS_DIR, BASE_URL, EMAIL, PASSWORD } from '../fixtures/paths'

const publicRoutes = [['overview', 'Overview'], ['activity', 'Activity'], ['limits', 'Limits']] as const
const protectedRoutes = [
  ['evolution', 'Model evolution'], ['routing', 'Routes and decisions'], ['models', 'Models'], ['orchestration', 'Orchestration'],
  ['pool', 'Subscription pool'], ['matrix', 'Capability matrix'], ['worker', 'Claude Code worker'],
  ['integrations', 'Integrations'], ['custom', 'Custom APIs'], ['access', 'Access'], ['system', 'System'],
  ['account', 'Account'],
] as const

const route = (id: string) => `/dashboard#/${id}`
const title = (page: Page, name: string) => page.getByRole('heading', { level: 1, name, exact: true })
const toggle = (page: Page) => page.getByRole('button', { name: 'Toggle Sidebar' })
const workflows = (page: Page) => page.getByRole('button', { name: 'Workflows', exact: true })
const machineLabel = (page: Page) => page.getByRole('textbox', { name: 'Machine label', exact: true })
const apiResponse = (page: Page, path: string, method: string) =>
  page.waitForResponse((response) => response.url() === `${BASE_URL}${path}` && response.request().method() === method)

async function login(page: Page) {
  await page.getByLabel('E-mail').fill(EMAIL)
  await page.getByLabel('Password').fill(PASSWORD)
  // Start UI assertions after the real server has verified the password.
  const [session] = await Promise.all([
    apiResponse(page, '/api/session', 'POST'),
    page.getByRole('button', { name: 'Sign in', exact: true }).click(),
  ])
  expect(session.status()).toBe(200)
  expect(await session.json()).toMatchObject({ email: EMAIL, must_change_password: false })
}

// Restrict the browser itself to the real Rust fixture, not provider URLs.
test.beforeEach(async ({ page }) => {
  await page.route('**/*', (r) => new URL(r.request().url()).origin === BASE_URL ? r.continue() : r.abort())
})

test('worker visibility follows Claude Code only', async ({ page }) => {
  let connected = false
  await page.route('**/api/integrations/status', route => route.fulfill({ json: {
    'claude-code': { label: 'Claude Code', signed_in: connected, state: connected ? 'signed_in' : 'cli_missing' },
    'anthropic-api': { label: 'Anthropic API', signed_in: true, state: 'configured' },
    'openai-api': { label: 'OpenAI API', signed_in: false, state: 'missing' },
  } }))
  await page.goto(route('worker'))
  await login(page)
  await expect(title(page, 'Integrations')).toBeVisible()
  await expect(page.locator('a[href="#/worker"]')).toHaveCount(0)
  await page.getByText('Set up a Claude subscription').click()
  await expect(page.getByText('claude auth status', { exact: true })).toBeVisible()
  for (const [id, prefix] of [['openai-api', 'sk-'], ['anthropic-api', 'sk-ant-']]) {
    await page.route(`**/api/integrations/${id}`, route => route.fulfill({ json: { status: 'saved', verified: true } }))
    if (id === 'openai-api') {
      await page.getByRole('button', { name: 'Add API key' }).click()
      await page.getByRole('combobox', { name: 'Provider', exact: true }).selectOption(id)
    } else {
      await page.getByRole('row').filter({ hasText: 'Anthropic API' }).getByText('Edit').click()
    }
    const form = page.locator(`form[data-provider="${id}"]`)
    const input = form.locator('input[type=password]')
    await input.fill(prefix + 'fixture')
    const request = page.waitForRequest(`**/api/integrations/${id}`)
    await form.getByText('Verify and save').click()
    expect((await request).postDataJSON()).toEqual({ api_key: prefix + 'fixture', usage_only: id === 'openai-api' })
    await expect(input).toHaveCount(0)
  }
  connected = true
  await page.getByText('Check again', { exact: true }).first().click()
  if (await toggle(page).isVisible()) await toggle(page).click()
  await page.getByRole('link', { name: 'Claude Code worker', exact: true }).click()
  await expect(title(page, 'Claude Code worker')).toBeVisible()
  connected = false
  await page.reload()
  await expect(title(page, 'Integrations')).toBeVisible()
})

test('all dashboard routes obey the same access policy', async ({ page }, info) => {
  test.setTimeout(90_000)
  const screenshots = path.join(ARTIFACTS_DIR, 'screenshots')
  const shot = (name: string) => page.screenshot({ path: path.join(screenshots, `${info.project.name}-${name}.png`), animations: 'disabled' })
  const faults: string[] = []
  page.on('pageerror', (error) => faults.push(error.message))
  const requested: string[] = []
  page.on('request', (request) => requested.push(new URL(request.url()).pathname))

  for (const [id, label] of publicRoutes) {
    await page.goto(route(id))
    await expect(title(page, label)).toBeVisible()
    await shot(`public-${id}`)
  }
  await page.goto(route('overview'))
  if (await toggle(page).isVisible()) await toggle(page).click()
  await expect(page.locator('a[href="#/worker"]')).toHaveCount(0)
  for (const [id, label] of protectedRoutes.filter(([id]) => id !== 'account' && id !== 'worker')) {
    const link = page.getByRole('link', { name: `${label}, sign-in required`, exact: true })
    await expect(link).toHaveAttribute('href', `#/${id}`)
  }
  await shot('locked-navigation')
  await page.getByRole('link', { name: 'Models, sign-in required' }).press('Enter')
  await expect(page.getByText('Sign in to continue to Models')).toBeVisible()
  await expect(page.getByRole('dialog')).toHaveCount(0)
  await expect(page.getByLabel('E-mail')).toBeFocused()
  await shot('protected-login')
  await page.goBack()
  await expect(title(page, 'Overview')).toBeVisible()
  await page.goForward()
  await expect(page.getByText('Sign in to continue to Models')).toBeVisible()
  await page.reload()
  await expect(page.getByText('Sign in to continue to Models')).toBeVisible()

  for (const [id, label] of protectedRoutes) {
    await page.goto(route(id))
    await expect(title(page, 'Sign in to the router')).toBeVisible()
    await expect(page.getByText(`Sign in to continue to ${label}`, { exact: true })).toBeVisible()
  }
  await page.goto(route('login'))
  await expect(title(page, 'Sign in to the router')).toBeVisible()
  expect(requested.filter((url) => url.startsWith('/api/') && ![
    '/api/me', '/api/stats', '/api/limits', '/api/activity/summary',
  ].includes(url))).toEqual([])

  await page.route('**/api/integrations/status', route => route.fulfill({ json: { 'claude-code': { label: 'Claude Code', signed_in: true, state: 'signed_in' } } }))
  await page.goto(route('orchestration'))
  await login(page)
  await expect(title(page, 'Orchestration')).toBeVisible()
  await expect(workflows(page)).toBeVisible()
  await expect(page).toHaveURL(/#\/orchestration$/)
  await page.reload()
  await expect(title(page, 'Orchestration')).toBeVisible()
  await expect(workflows(page)).toBeVisible()

  for (const [id, label] of [...publicRoutes, ...protectedRoutes]) {
    await page.goto(route(id))
    await expect(title(page, label)).toBeVisible()
    await shot(`signed-in-${id}`)
  }
  if (await toggle(page).isVisible()) await toggle(page).click()
  await page.getByRole('button', { name: EMAIL, exact: true }).click()
  await page.getByRole('menuitem', { name: 'Sign out' }).click()
  await expect(page.getByText('Sign in to continue to Account')).toBeVisible()
  await expect(page.getByLabel('Current password')).toHaveCount(0)
  await page.reload()
  await expect(page.getByText('Sign in to continue to Account')).toBeVisible()
  expect((await page.request.get('/api/config')).status()).toBe(401)
  expect(faults).toEqual([])
})

test('System directs clients to managed API Keys', async ({ page }) => {
  await page.goto(route('system'))
  await login(page)
  await expect(page.getByText('Client access', { exact: true })).toBeVisible()
  await expect(page.locator('dl')).not.toContainText(/sha256|API token/i)
  await page.locator('dd').getByRole('link', { name: 'API Keys' }).click()
  await expect(title(page, 'API Keys')).toBeVisible()
  await page.goto(route('access'))
  await expect(page.getByText(/Clients use keys you create in API Keys/)).toBeVisible()
})

test('private 401 drops the page and re-login keeps the protected hash', async ({ page }) => {
  await page.goto(route('system'))
  await login(page)
  await expect(title(page, 'System')).toBeVisible()
  await expect(machineLabel(page)).toBeVisible()
  await page.goto(route('overview'))
  await expect(title(page, 'Overview')).toBeVisible()
  // Revoke the shared browser session without notifying React or reloading the SPA.
  const logout = await page.request.post('/api/logout', { headers: { Origin: BASE_URL }, data: {} })
  expect(logout.status()).toBe(200)
  const [system] = await Promise.all([
    apiResponse(page, '/api/system', 'GET'),
    page.goto(route('system')),
  ])
  expect(system.status()).toBe(401)
  await expect(page.getByText('Sign in to continue to System')).toBeVisible()
  await expect(title(page, 'System')).toHaveCount(0)
  await expect(machineLabel(page)).toHaveCount(0)
  await login(page)
  await expect(title(page, 'System')).toBeVisible()
  await expect(machineLabel(page)).toBeVisible()
  await expect(page).toHaveURL(/#\/system$/)
})
