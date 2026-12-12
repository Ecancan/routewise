import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const ARTIFACTS_DIR = path.resolve(HERE, '..', '..', '..', 'artifacts', 'e2e', 'screenshots')
fs.mkdirSync(ARTIFACTS_DIR, { recursive: true })

// run_server.mjs wipes the fixture home, so the router seeds this default account.
const EMAIL = 'admin@routewise.local'
const PASSWORD = 'routewise'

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

async function signIn(page: Page, password = PASSWORD) {
  await page.goto('/dashboard#/login')
  await page.getByLabel('E-mail').fill(EMAIL)
  await page.getByLabel('Password').fill(password)
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect(page.getByRole('heading', { name: 'Overview' })).toBeVisible()
}

async function shot(page: Page, name: string, project: string) {
  await page.screenshot({ path: path.join(ARTIFACTS_DIR, `${project}-${name}.png`), fullPage: true })
}

test.describe('dashboard', () => {
  test('public overview renders seeded data without signing in', async ({ page }, info) => {
    const problems = trackPageHealth(page)
    await page.goto('/dashboard')
    await expect(page.getByRole('heading', { name: 'Overview' })).toBeVisible()
    const totals = page.getByRole('region', { name: 'Totals' })
    await expect(totals.getByText('Model calls')).toBeVisible()
    await expect(totals).not.toContainText(/Model calls\s*0\b/)
    await shot(page, 'public', info.project.name)
    await page.goto('/dashboard#/activity')
    await expect(page.getByRole('heading', { name: 'Activity' })).toBeVisible()
    await expect(page.getByRole('row').nth(1)).toBeVisible()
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
    // Anonymous viewers see the failure but not its message.
    await page.goto('/dashboard#/activity')
    await page.getByRole('combobox', { name: 'Status' }).click()
    await page.getByRole('option', { name: 'Failed' }).click()
    await page.getByRole('button', { name: 'Show error details' }).first().click()
    await expect(page.getByRole('dialog').getByTestId('error-detail')).toHaveText('Sign in to see the error message.')
    await page.getByRole('dialog').getByRole('button', { name: 'Close' }).first().click()
    await signIn(page)
    await page.goto('/dashboard#/activity')
    await expect(page.getByRole('heading', { name: 'Activity' })).toBeVisible()
    await page.getByRole('combobox', { name: 'Status' }).click()
    await page.getByRole('option', { name: 'Failed' }).click()
    const details = page.getByRole('button', { name: 'Show error details' }).first()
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
    await page.getByRole('button', { name: 'Sign in' }).click()
    await expect(page.getByRole('alert')).toHaveText('E-mail or password is incorrect')
  })

  test('signed-in routing edit persists and the initial password is flagged', async ({ page }, info) => {
    const problems = trackPageHealth(page)
    await signIn(page)
    // Only the first project sees the seed state; the password test below rotates it.
    if (info.project.name === 'desktop-1440') {
      await expect(page.getByText('This account still uses its initial password')).toBeVisible()
    }
    await page.goto('/dashboard#/routing')
    const toggle = page.getByRole('switch', { name: 'Delegation hints' })
    const before = await toggle.getAttribute('aria-checked')
    await toggle.click()
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByText('Saved. The router uses it from the next request')).toBeVisible()
    await page.reload()
    await expect(page.getByRole('switch', { name: 'Delegation hints' })).not.toHaveAttribute('aria-checked', before ?? '')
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
    await signIn(page)
    await page.goto('/dashboard#/worker')
    const names = ['Worker enabled', 'Claude picks run on Claude Code', 'Anthropic direct']
    const before: Record<string, string | null> = {}
    for (const name of names) before[name] = await page.getByRole('switch', { name }).getAttribute('aria-checked')
    for (const name of names) await page.getByRole('switch', { name }).click()
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByText('Saved. The router uses it from the next request')).toBeVisible()
    await page.reload()
    for (const name of names) await expect(page.getByRole('switch', { name })).not.toHaveAttribute('aria-checked', before[name] ?? '')
    await shot(page, 'worker-claude-access', info.project.name)
    // Restore the seed state for the next project.
    for (const name of names) await page.getByRole('switch', { name }).click()
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByRole('region', { name: 'Unsaved changes' })).toHaveCount(0)
    assertNoUnexpectedProblems(problems)
  })

  test('password change works, then is reverted', async ({ page }) => {
    await signIn(page)
    const change = async (from: string, to: string) => {
      await page.goto('/dashboard#/account')
      await page.getByLabel('Current password').fill(from)
      await page.getByLabel('New password', { exact: true }).fill(to)
      await page.getByLabel('Repeat new password').fill(to)
      await page.getByRole('button', { name: 'Change password' }).click()
      await expect(page.getByText(/Password changed/)).toBeVisible()
    }
    await change(PASSWORD, 'a-new-e2e-password')
    await page.goto('/dashboard#/overview')
    const trigger = page.getByRole('button', { name: 'Toggle Sidebar' })
    if (await trigger.isVisible()) await trigger.click()
    await page.getByRole('button', { name: EMAIL }).click()
    await page.getByRole('menuitem', { name: 'Sign out' }).click()
    await signIn(page, 'a-new-e2e-password')
    await change('a-new-e2e-password', PASSWORD)
  })
})
