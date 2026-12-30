import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'
import { BASE_URL, EMAIL, PASSWORD } from '../fixtures/paths'

const configUrl = `${BASE_URL}/api/config`
const unavailable = { status: 503, json: { error: { message: 'Fixture config unavailable' } } }

async function signIn(page: Page) {
  await page.getByLabel('E-mail').fill(EMAIL)
  await page.getByLabel('Password').fill(PASSWORD)
  const session = page.waitForResponse(`${BASE_URL}/api/session`)
  await page.getByRole('button', { name: 'Sign in', exact: true }).click()
  expect((await session).status()).toBe(200)
}

test.beforeEach(async ({ page }) => {
  await page.route('**/*', (route) => new URL(route.request().url()).origin === BASE_URL ? route.continue() : route.abort())
})

test('pool savings persist across reloads', async ({ page }) => {
  await page.goto('/dashboard#/routing')
  await signIn(page)
  for (const enabled of [false, true]) {
    for (const name of ['Reconsider previous model', 'Simple requests']) {
      await page.getByRole('switch', { name, exact: true }).click()
    }
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByText('Saved', { exact: true })).toBeVisible()
    await page.reload()
    for (const name of ['Reconsider previous model', 'Simple requests']) {
      await expect(page.getByRole('switch', { name, exact: true })).toHaveAttribute('aria-checked', String(enabled))
    }
  }
})

for (const [id, role, name] of [
  ['routing', 'switch', 'Delegation hints'],
  ['pool', 'textbox', 'Shortlist size'],
  ['worker', 'switch', 'Worker enabled'],
  ['access', 'textbox', 'New host name'],
] as const) {
  test(`${id}: initial config failure can be retried without writes`, async ({ page }) => {
    if (id === 'worker') await page.route('**/api/integrations/status', route => route.fulfill({ json: { 'claude-code': { label: 'Claude Code', signed_in: true, state: 'signed_in' } } }))
    await page.goto(`/dashboard#/${id}`)
    await signIn(page)
    const field = page.getByRole(role, { name, exact: true })
    await expect(field).toBeEnabled()

    const requests: string[] = []
    page.on('request', (request) => {
      const { pathname } = new URL(request.url())
      if (pathname.startsWith('/api/')) requests.push(`${request.method()} ${pathname}`)
    })
    const loading = page.getByText('Loading configuration', { exact: true })
    const alert = page.getByRole('alert').filter({ hasText: 'Could not load configuration' })
    const retry = page.getByRole('button', { name: 'Retry', exact: true })
    const configResponse = () => page.waitForResponse((response) => response.url() === configUrl)

    let release!: () => void
    const held = new Promise<void>((resolve) => { release = resolve })
    await page.route(configUrl, async (route) => {
      await held
      await route.fulfill(unavailable)
    }, { times: 1 })
    const initial = configResponse()
    await page.reload()
    try {
      await expect(loading).toBeVisible()
    } finally {
      release()
    }
    expect((await initial).status()).toBe(503)
    await expect(alert).toBeVisible()
    await expect(loading).toHaveCount(0)
    await expect(field).toHaveCount(0)

    let failRetry!: () => void
    const heldRetry = new Promise<void>((resolve) => { failRetry = resolve })
    await page.route(configUrl, async (route) => {
      await heldRetry
      await route.fulfill(unavailable)
    }, { times: 1 })
    const afterInitial = requests.length
    const repeated = configResponse()
    await retry.press('Enter')
    try {
      await expect(loading).toBeVisible()
      await expect(retry).toHaveCount(0)
    } finally {
      failRetry()
    }
    expect((await repeated).status()).toBe(503)
    await expect(alert).toBeVisible()
    await expect(loading).toHaveCount(0)

    const recovered = configResponse()
    await retry.click()
    expect((await recovered).status()).toBe(200)
    await expect(field).toBeEnabled()
    await expect(alert).toHaveCount(0)
    await expect(loading).toHaveCount(0)
    expect(requests.slice(afterInitial)).toEqual(['GET /api/config', 'GET /api/config'])
    expect(requests.every((request) => request.startsWith('GET '))).toBe(true)
  })
}

test('config retry 401 still returns to sign-in for the original route', async ({ page }) => {
  await page.route(configUrl, (route) => route.fulfill(unavailable), { times: 1 })
  await page.goto('/dashboard#/routing')
  await signIn(page)
  const retry = page.getByRole('button', { name: 'Retry', exact: true })
  await expect(retry).toBeVisible()
  await page.route(configUrl, (route) => route.fulfill({
    status: 401, json: { error: { message: 'Sign in to continue' } },
  }), { times: 1 })
  await retry.click()
  await expect(page.getByText('Sign in to continue to Routes and decisions')).toBeVisible()
  await expect(retry).toHaveCount(0)
  await signIn(page)
  await expect(page).toHaveURL(/#\/routing$/)
  await expect(page.getByRole('switch', { name: 'Delegation hints' })).toBeEnabled()
})
