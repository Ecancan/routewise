import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'
import path from 'node:path'
import { ARTIFACTS_DIR, BASE_URL, EMAIL, MOCK_URL, PASSWORD } from '../fixtures/paths'

// Console errors and CSP violations both arrive as console 'error'; a crash is 'pageerror'.
function trackPageHealth(page: Page) {
  const problems: string[] = []
  page.on('console', (msg) => {
    if (msg.type() === 'error') problems.push(`console.error: ${msg.text()}`)
  })
  page.on('pageerror', (err) => problems.push(`pageerror: ${err.message}`))
  return problems
}

// Chrome logs every non-2xx fetch; 401/400/403 are handled by the UI itself.
function assertNoUnexpectedProblems(problems: string[]) {
  const unexpected = problems.filter((p) => !/Failed to load resource.*(401|400|403)/i.test(p))
  expect(unexpected, unexpected.join('\n')).toEqual([])
}

async function signIn(page: Page, password = PASSWORD, email = EMAIL, hash = 'login', destination = 'Overview') {
  await page.goto(`/dashboard#/${hash}`)
  await page.getByLabel('E-mail').fill(email)
  await page.getByLabel('Password').fill(password)
  const response = page.waitForResponse(r => new URL(r.url()).pathname === '/api/session')
  await page.getByRole('button', { name: 'Sign in' }).click()
  expect((await response).status()).toBe(200)
  await expect(page.getByRole('heading', { name: destination })).toBeVisible()
}

async function shot(page: Page, name: string, project: string) {
  await page.screenshot({ path: path.join(ARTIFACTS_DIR, 'screenshots', `${project}-${name}.png`), fullPage: true })
}

async function openSavedGraph(page: Page, id: string) {
  await signIn(page)
  const headers = { origin: BASE_URL }
  const agent = await page.request.put(`/api/orchestration/agents/${id}`, { headers,
    data: { role: 'worker', model: 'openai-api/e2e-dag', rule: 'Return the fixture result.' } })
  expect(agent.status()).toBe(201)
  const graph = await page.request.put(`/api/orchestration/workflows/${id}`, { headers, data: { nodes: { only: id }, edges: [] } })
  expect(graph.status()).toBe(201)
  await page.goto('/dashboard#/orchestration')
  await expect(page.getByRole('heading', { name: 'Orchestration', exact: true })).toBeVisible()
  await page.getByRole('button', { name: 'Workflows', exact: true }).click()
  await page.getByRole('button', { name: id, exact: true }).click()
  return page.getByRole('textbox', { name: 'Run input' })
}

const runStart = (url: string) => /\/api\/orchestration\/runs\/[^/?]+$/.test(url)
const calls = async (page: Page) => Number(await (await page.request.get(`${MOCK_URL}/calls`)).text())

async function expectRunResult(page: Page) {
  await page.getByRole('article', { name: 'Node only' }).getByText('Node output', { exact: true }).click()
  await expect(page.getByText('loopback DAG result', { exact: true }).filter({ visible: true })).toBeVisible()
}

test('DAG definitive 400 leaves the saved run form editable for a new request', async ({ page }, info) => {
  const input = await openSavedGraph(page, `reject-${info.project.name}`)
  const parallelism = page.getByRole('spinbutton', { name: 'Parallelism' })
  const subscription = page.getByRole('checkbox', { name: 'Subscription only' })
  const before = await calls(page)
  await input.fill('x'.repeat(16385))
  const rejected = page.waitForResponse(r => runStart(r.url()) && r.request().method() === 'PUT')
  await page.getByRole('button', { name: 'Start run' }).click()
  const invalid = await rejected
  expect(invalid.status()).toBe(400)
  expect(invalid.request().postDataJSON().input).toHaveLength(16385)
  expect((await page.request.get(invalid.url())).status()).toBe(404)
  expect(await calls(page)).toBe(before)
  await expect(page.getByRole('alert')).toBeVisible()
  await expect(input).toBeEditable()
  await expect(parallelism).toBeEditable()
  await expect(subscription).toBeEnabled()
  await input.fill('corrected input')
  await parallelism.fill('1')
  await subscription.check()
  await subscription.uncheck() // The loopback model uses the API transport.
  const accepted = page.waitForResponse(r => runStart(r.url()) && r.request().method() === 'PUT')
  await page.getByRole('button', { name: 'Start run' }).click()
  const valid = await accepted
  expect(valid.status()).toBe(201)
  expect(valid.url()).not.toBe(invalid.url())
  expect(valid.request().postDataJSON()).toMatchObject({ input: 'corrected input', parallelism: 1, subscription_only: false })
  await expectRunResult(page)
  expect(await calls(page)).toBe(before + 1)
})

for (const loss of ['network abort', 'unreadable success']) {
  test(`DAG ${loss} retries the same start without duplicate inference`, async ({ page }, info) => {
    const input = await openSavedGraph(page, `retry-${loss.replace(' ', '-')}-${info.project.name}`)
    const before = await calls(page)
    const attempts: { url: string; body: string | null; status: number }[] = []
    await page.route(url => runStart(url.href), async route => {
      if (route.request().method() !== 'PUT') return route.continue()
      const response = await route.fetch({ maxRetries: 0, maxRedirects: 0 })
      attempts.push({ url: route.request().url(), body: route.request().postData(), status: response.status() })
      if (attempts.length > 1) return route.fulfill({ response })
      // The real router has already persisted the start when the response is lost.
      if (loss === 'network abort') return route.abort('connectionreset')
      return route.fulfill({ status: response.status(), contentType: 'application/json', body: '{' })
    })
    await input.fill('persisted before the response was lost')
    await page.getByRole('button', { name: 'Start run' }).click()
    const retry = page.getByRole('button', { name: 'Retry same start request' })
    await expect(retry).toBeEnabled()
    expect(attempts).toHaveLength(1)
    expect(attempts[0].status).toBe(201)
    await expect.poll(() => calls(page)).toBe(before + 1)
    await expect(input).toBeDisabled()
    await expect(page.getByRole('spinbutton', { name: 'Parallelism' })).toBeDisabled()
    await expect(page.getByRole('checkbox', { name: 'Subscription only' })).toBeDisabled()
    await retry.click()
    await expectRunResult(page)
    expect(attempts).toEqual([attempts[0], { ...attempts[0], status: 200 }])
    expect(await calls(page)).toBe(before + 1)
  })
}

test.describe('dashboard', () => {
  test('public Overview, Activity and Limits; detailed activity requires an account', async ({ page }, info) => {
    const problems = trackPageHealth(page)
    await page.goto('/dashboard')
    await expect(page.getByRole('heading', { name: 'Overview' })).toBeVisible()
    const totals = page.getByRole('region', { name: 'Totals' })
    await expect(totals.getByText('Model calls')).toBeVisible()
    await expect(totals).not.toContainText(/Model calls\s*0\b/)
    await shot(page, 'public', info.project.name)
    await page.goto('/dashboard#/activity')
    await expect(page.getByRole('heading', { name: 'Activity' })).toBeVisible()
    await expect(page.getByText('Events in the last seven days')).toBeVisible()
    await expect(page.getByText('studio-mac')).toHaveCount(0)
    const summary = await page.request.get('/api/activity/summary?days=7')
    expect(summary.status()).toBe(200)
    expect(await summary.json()).toEqual({ total: expect.any(Number) })
    expect((await page.request.get('/api/activity')).status()).toBe(401)
    expect((await page.request.get('/api/limits')).status()).toBe(200)
    expect((await page.request.get('/api/limits?refresh=1')).status()).toBe(401)
    await page.goto('/dashboard#/limits')
    await expect(page.getByRole('heading', { name: 'Limits' })).toBeVisible()
    await expect(page.getByRole('button', { name: 'Refresh' })).toHaveCount(0)
    await signIn(page)
    await page.goto('/dashboard#/activity')
    await expect(page.getByRole('heading', { name: 'Activity' })).toBeVisible()
    await expect(page.getByRole('cell').filter({ hasText: 'studio-mac' }).first()).toBeVisible()
    // Clients panel is collapsed by default; expand, then select a client to filter the log.
    const toggle = page.getByRole('button', { name: /^Clients\b/ })
    await expect(toggle).toHaveAttribute('aria-expanded', 'false')
    const client = page.locator('button[aria-pressed]').filter({ hasText: 'build-box' })
    await expect(client).toHaveCount(0)
    await toggle.click()
    await expect(toggle).toHaveAttribute('aria-expanded', 'true')
    await expect(client).toBeVisible()
    await client.click()
    await expect(client).toHaveAttribute('aria-pressed', 'true')
    await expect(page.getByRole('combobox', { name: 'Machine' })).toHaveText(/build-box/)
    const cells = page.getByRole('cell').filter({ hasText: /·/ })
    await expect(cells.first()).toContainText('build-box')
    expect(await page.getByRole('cell').filter({ hasText: 'studio-mac' }).count()).toBe(0)
    // Collapsing keeps the active filter, which the header chip still shows and can clear.
    await toggle.click()
    await expect(toggle).toHaveAttribute('aria-expanded', 'false')
    await expect(client).toHaveCount(0)
    const clear = page.getByRole('button', { name: 'Clear selection' })
    await expect(clear).toBeVisible()
    await clear.click()
    await expect(page.getByRole('cell').filter({ hasText: 'studio-mac' }).first()).toBeVisible()
    await shot(page, 'activity', info.project.name)
    assertNoUnexpectedProblems(problems)
  })

  test('a failed call opens its error details in a modal', async ({ page }, info) => {
    const problems = trackPageHealth(page)
    // Anonymous viewers only receive the aggregate count.
    await page.goto('/dashboard#/activity')
    await expect(page.getByText('Events in the last seven days')).toBeVisible()
    await expect(page.getByRole('button', { name: 'Show error details' })).toHaveCount(0)
    await signIn(page)
    await page.goto('/dashboard#/activity')
    await expect(page.getByRole('heading', { name: 'Activity' })).toBeVisible()
    await page.getByRole('combobox', { name: 'Status' }).click()
    await page.getByRole('option', { name: 'Failed' }).click()
    const details = page.getByRole('row').filter({ hasText: 'claude-sonnet-5-5' })
      .getByRole('button', { name: 'Show error details' }).first()
    await expect(details).toBeVisible()
    await details.click()
    const dialog = page.getByRole('dialog')
    await expect(dialog.getByRole('heading', { name: 'Call failed' })).toBeVisible()
    await expect(dialog.getByTestId('error-detail')).toContainText('E2E fixture usage limit reached')
    await expect(dialog).toContainText('failed over to opencode-go/kimi-k3.1-pro')
    await expect(dialog).toContainText('Claude Code (claude-code)')
    await expect(dialog).toContainText('1,834 ms')
    await shot(page, 'activity-error-details', info.project.name)
    await dialog.getByRole('button', { name: 'Close' }).first().click()
    await expect(dialog).toHaveCount(0)
    assertNoUnexpectedProblems(problems)
  })

  test('management pages ask for an account, never the proxy token', async ({ page }) => {
    await page.goto('/dashboard#/routing')
    await expect(page.getByRole('heading', { name: 'Sign in to the router' })).toBeVisible()
    await expect(page.getByText(/token/i)).toHaveCount(0)
    await page.getByLabel('E-mail').fill(EMAIL)
    await page.getByLabel('Password').fill('not-the-password')
    // Wait for the fixture's real password verification before checking the UI.
    const rejected = page.waitForResponse(r => new URL(r.url()).pathname === '/api/session' && r.request().method() === 'POST')
    await page.getByRole('button', { name: 'Sign in' }).click()
    expect((await rejected).status()).toBe(401)
    await expect(page.getByRole('alert')).toHaveText('E-mail or password is incorrect')
  })

  test('signed-in routing edit persists', async ({ page }, info) => {
    const problems = trackPageHealth(page)
    await page.route('**/api/integrations/status', route => route.fulfill({ json: { 'claude-code': { label: 'Claude Code', signed_in: true, state: 'signed_in' } } }))
    await signIn(page)
    await page.goto('/dashboard#/routing')
    const first = page.getByLabel('First output (seconds)')
    const idle = page.getByLabel('Stream idle (seconds)')
    await expect(first).toHaveValue('180')
    await expect(idle).toHaveValue('90')
    await first.fill('127')
    await idle.fill('68')
    const toggle = page.getByRole('switch', { name: 'Delegation hints' })
    const before = await toggle.getAttribute('aria-checked')
    await toggle.click()
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByRole('region', { name: /Notifications/ }).getByText('Saved', { exact: true })).toBeVisible()
    await page.reload()
    await expect(page.getByRole('switch', { name: 'Delegation hints' })).not.toHaveAttribute('aria-checked', before ?? '')
    await expect(first).toHaveValue('127')
    await expect(idle).toHaveValue('68')
    await first.fill('180')
    await idle.fill('90')
    // Put it back so the next project starts from the same config.
    await page.getByRole('switch', { name: 'Delegation hints' }).click()
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByRole('region', { name: 'Unsaved changes' })).toHaveCount(0)
    for (const p of ['pool', 'worker', 'access', 'system']) {
      await page.goto(`/dashboard#/${p}`)
      await expect(page.locator('main h1')).toBeVisible()
      await shot(page, p, info.project.name)
    }
    assertNoUnexpectedProblems(problems)
  })

  test('Claude access toggles save from the worker page', async ({ page }, info) => {
    const problems = trackPageHealth(page)
    await page.route('**/api/integrations/status', route => route.fulfill({ json: { 'claude-code': { label: 'Claude Code', signed_in: true, state: 'signed_in' } } }))
    await signIn(page)
    await page.goto('/dashboard#/worker')
    const names = ['Worker enabled', 'Claude picks run on Claude Code', 'Anthropic direct']
    const before: Record<string, string | null> = {}
    for (const name of names) before[name] = await page.getByRole('switch', { name }).getAttribute('aria-checked')
    for (const name of names) await page.getByRole('switch', { name }).click()
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByRole('region', { name: /Notifications/ }).getByText('Saved', { exact: true })).toBeVisible()
    await page.reload()
    for (const name of names) await expect(page.getByRole('switch', { name })).not.toHaveAttribute('aria-checked', before[name] ?? '')
    await shot(page, 'worker-claude-access', info.project.name)
    // Restore the seed state for the next project.
    for (const name of names) await page.getByRole('switch', { name }).click()
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByRole('region', { name: 'Unsaved changes' })).toHaveCount(0)
    assertNoUnexpectedProblems(problems)
  })

  test('initial password is flagged; rotation enables account-only reads and fresh login', async ({ page }, info) => {
    test.setTimeout(60_000) // Real password verification and hashing can outlast the locator timeout.
    await signIn(page)
    const email = `${info.project.name}@example.test`
    const user = await page.request.post('/api/users', { headers: { origin: BASE_URL }, data: { action: 'add', email, password: PASSWORD } })
    expect(user.status()).toBe(200)
    const signOut = async (account: string) => {
      const trigger = page.getByRole('button', { name: 'Toggle Sidebar' })
      if (await trigger.isVisible()) await trigger.click()
      await page.getByRole('button', { name: account }).click()
      const logout = page.waitForResponse(r => new URL(r.url()).pathname === '/api/logout')
      await page.getByRole('menuitem', { name: 'Sign out' }).click()
      expect((await logout).status()).toBe(200)
      await expect(page.getByRole('heading', { name: 'Overview' })).toBeVisible()
      if (await trigger.isVisible()) await trigger.click()
      await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible()
    }
    await signOut(EMAIL)
    await signIn(page, PASSWORD, email, 'evolution', 'Account')
    await expect(page).toHaveURL(/#\/evolution$/)
    await page.reload()
    await expect(page.getByText(/This account still uses its initial password/)).toBeVisible()
    expect((await page.request.get('/api/system')).status()).toBe(401)
    expect((await page.request.get('/api/evolution')).status()).toBe(401)
    const change = async (from: string, to: string) => {
      await page.getByLabel('Current password').fill(from)
      await page.getByLabel('New password', { exact: true }).fill(to)
      await page.getByLabel('Repeat new password').fill(to)
      const changed = page.waitForResponse(r => new URL(r.url()).pathname === '/api/account/password' && r.request().method() === 'POST')
      await page.getByRole('button', { name: 'Change password' }).click()
      expect((await changed).status()).toBe(200)
      await expect(page.getByText(/Password changed/)).toBeVisible()
    }
    await change(PASSWORD, 'a-new-e2e-password')
    await expect(page.getByRole('heading', { name: 'Model evolution' })).toBeVisible()
    await expect(page).toHaveURL(/#\/evolution$/)
    expect((await page.request.get('/api/evolution')).status()).toBe(200)
    await page.goto('/dashboard#/overview')
    await expect(page.getByText(/This account still uses its initial password/)).toHaveCount(0)
    await signOut(email)
    await signIn(page, 'a-new-e2e-password', email)
    expect((await page.request.get('/api/evolution')).status()).toBe(200)
  })
})
