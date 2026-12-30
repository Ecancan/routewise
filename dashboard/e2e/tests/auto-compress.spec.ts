import { expect, test } from '@playwright/test'
import { BASE_URL, EMAIL, PASSWORD } from '../fixtures/paths'

test('Activity shows compaction metadata and distinguishes rotation from fallback', async ({ page }) => {
  test.skip(process.env.E2E_COMPACTION_ACTIVITY !== '1', 'requires the opt-in Activity fixture dataset')
  const session = await page.request.post('/api/session', { headers: { origin: BASE_URL }, data: { email: EMAIL, password: PASSWORD } })
  expect(session.status()).toBe(200)
  await page.goto('/dashboard#/activity')
  await page.getByRole('combobox', { name: 'Kind' }).click()
  const filtered = page.waitForResponse((response) => new URL(response.url()).pathname === '/api/activity'
    && new URL(response.url()).searchParams.get('kind') === 'compaction')
  await page.getByRole('option', { name: 'Compaction', exact: true }).click()
  const response = await filtered
  expect(response.status()).toBe(200)
  expect((await response.json()).total).toBe(2)
  const log = page.getByRole('table').filter({ visible: true })
  await expect(log.getByText('Rolling summary · Excerpt fallback', { exact: true })).toBeVisible()
  await expect(log.getByText('Threshold: 53.7125%', { exact: true })).toBeVisible()
  await expect(log.getByText(/Est\. tokens: 1,800 → 690/)).toBeVisible()
  await expect(log.getByText('Worker rotation', { exact: true })).toBeVisible()
  await expect(log.getByText(/Est\. tokens: 135,000 before/)).toBeVisible()
  await page.screenshot({ path: test.info().outputPath('activity.png') })
})

test('Settings protects Auto Compress and reloads exact fractional percentages', async ({ page }) => {
  await page.goto('/dashboard#/settings')
  await expect(page.getByText('Sign in to continue to Settings')).toBeVisible()
  await page.getByLabel('E-mail').fill(EMAIL)
  await page.getByLabel('Password').fill(PASSWORD)
  const session = page.waitForResponse(`${BASE_URL}/api/session`)
  await page.getByRole('button', { name: 'Sign in', exact: true }).click()
  expect((await session).status()).toBe(200)
  const toggle = page.getByRole('switch', { name: 'Auto Compress' })
  const threshold = page.getByLabel('Threshold (%)', { exact: true })
  await expect(toggle).toBeChecked()
  await expect(threshold).toHaveValue('60')
  const save = page.getByRole('button', { name: 'Save changes' })
  for (const invalid of ['5', '100', '']) {
    await threshold.fill(invalid)
    await expect(save).toBeDisabled()
  }
  await threshold.fill('53.7125')
  await toggle.press('Space')
  const saved = page.waitForResponse((response) => response.url() === `${BASE_URL}/api/config` && response.request().method() === 'POST')
  await save.click()
  const result = await saved
  expect(result.status()).toBe(200)
  expect(result.request().postDataJSON()).toEqual({ context_compaction: { enabled: false, threshold: 0.537125 } })
  await expect(page.getByRole('region', { name: /Notifications/ }).getByText('Saved', { exact: true })).toBeVisible()
  await page.reload()
  await expect(toggle).not.toBeChecked()
  await expect(threshold).toHaveValue('53.7125')
  const menu = page.getByRole('button', { name: 'Toggle Sidebar' })
  const mobile = await menu.isVisible()
  if (mobile) await menu.click()
  await expect(page.getByRole('link', { name: 'Settings', exact: true })).toHaveAttribute('aria-current', 'page')
  if (mobile) await page.keyboard.press('Escape')
  await expect(threshold).toBeVisible()
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(page.viewportSize()!.width)
  await page.screenshot({ path: test.info().outputPath('settings.png') })
  // Restore the fixture for the other browser project and any later specs.
  const restore = await page.request.post('/api/config', { headers: { origin: BASE_URL }, data: { context_compaction: { enabled: true, threshold: 0.6 } } })
  expect(restore.status()).toBe(200)
})
