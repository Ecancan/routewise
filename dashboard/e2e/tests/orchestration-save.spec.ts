import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'
import path from 'node:path'
import { ARTIFACTS_DIR, BASE_URL, EMAIL, PASSWORD } from '../fixtures/paths'

const notices = (page: Page) => page.getByRole('region', { name: /Notifications/ })
const denied = (page: Page) => page.getByLabel('Denied model IDs')
const save = (page: Page) => page.getByRole('button', { name: 'Save catalog' })

async function login(page: Page) {
  await page.getByLabel('E-mail').fill(EMAIL)
  await page.getByLabel('Password').fill(PASSWORD)
  // Start the UI assertion after login responds, not while the server is signing in.
  const session = page.waitForResponse((r) => r.url() === `${BASE_URL}/api/session` && r.request().method() === 'POST')
  await page.getByRole('button', { name: 'Sign in' }).click()
  expect((await session).status()).toBe(200)
  const lists = page.getByText('Visibility lists', { exact: true })
  await expect(lists).toBeVisible()
  if (!(await denied(page).isVisible())) await lists.click()
  await expect(denied(page)).toBeVisible()
}

test.beforeEach(async ({ page }) => {
  await page.route('**/*', (r) => new URL(r.request().url()).origin === BASE_URL ? r.continue() : r.abort())
  await page.goto('/dashboard#/models')
  await login(page)
})

test('Models rejects once, keeps the draft, then confirms one write even when refresh fails', async ({ page }, info) => {
  const draft = `fixture/${info.project.name}`
  const shots = path.join(ARTIFACTS_DIR, 'screenshots')
  const shot = (name: string) => page.screenshot({ path: path.join(shots, `${info.project.name}-${name}.png`), animations: 'disabled' })
  let writes = 0
  let failRead = false
  await page.route('**/api/orchestration/catalog', async (r) => {
    expect(r.request().method()).toBe('PUT')
    if (++writes === 1) return r.fulfill({ status: 422, json: { error: { message: 'Fixture validation error' } } })
    await r.fulfill({ response: await r.fetch() })
  })
  await page.route('**/api/orchestration', (r) => failRead ? r.fulfill({ status: 503, json: {} }) : r.continue())
  await denied(page).fill(draft)
  await save(page).press('Enter')
  await expect(notices(page).getByText('Error', { exact: true })).toHaveCount(1)
  await expect(denied(page)).toHaveValue(draft)
  await shot('orchestration-write-error')

  failRead = true
  await save(page).click()
  await expect(notices(page).getByText('Saved', { exact: true })).toHaveCount(1)
  await expect(page.getByRole('alert')).toContainText('Could not refresh Models')
  await expect(save(page)).toHaveCount(0)
  await shot('orchestration-save-refresh-error')
  const reload = page.getByRole('button', { name: 'Reload Models' })
  failRead = false
  await reload.press('Enter')
  await expect(denied(page)).toHaveValue(draft)
  expect(writes).toBe(2)
  await page.reload()
  await expect(denied(page)).toHaveValue(draft)
  expect(writes).toBe(2)
})

test('one Error toast remains visible across expired-session login handoff', async ({ page }, info) => {
  await page.route('**/api/orchestration/catalog', (r) => {
    expect(r.request().method()).toBe('PUT')
    return r.fulfill({ status: 401, json: { error: { message: 'Sign in to continue' } } })
  }, { times: 1 })
  await denied(page).fill('fixture/expired-session')
  const rejected = page.waitForResponse((r) => r.url() === `${BASE_URL}/api/orchestration/catalog` && r.request().method() === 'PUT')
  await save(page).click()
  expect((await rejected).status()).toBe(401)
  await expect(page.getByText('Sign in to continue to Models')).toBeVisible()
  await expect(notices(page)).toHaveCount(1)
  await expect(notices(page)).toHaveAttribute('aria-live', 'polite')
  await expect(notices(page).getByText('Error', { exact: true })).toHaveCount(1)
  await page.screenshot({ path: path.join(ARTIFACTS_DIR, 'screenshots', `${info.project.name}-login-toast.png`), animations: 'disabled' })
  await login(page)
  await expect(page).toHaveURL(/#\/models$/)
  await expect(notices(page)).toHaveCount(1)
  await expect(denied(page)).not.toHaveValue('fixture/expired-session')
})
