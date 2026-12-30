/// <reference lib="dom" />
import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'
import path from 'node:path'
import { ARTIFACTS_DIR } from '../fixtures/paths'
import type { Profiles } from '../../src/api/swarm'

const longId = `fixture/team/${'long-model-id-'.repeat(9)}v2`
const models = ['fixture/fast-v2', 'fixture/team/quality-v3', longId]
const initial: Profiles = {
  'auto-fast': { enabled: true },
  'auto-quality': { enabled: true },
  'auto-economy': { enabled: false },
}

// The Rust contract is delivered separately. Exercise the real dashboard over
// a stateful panel HTTP fixture, including a server-side rejection and reload.
async function fixture(page: Page, origin: string, administrator = true) {
  let profiles = structuredClone(initial)
  const writes: Profiles[] = []
  let rejectNext = false
  await page.route('**/*', async route => {
    const url = new URL(route.request().url())
    if (url.origin !== origin) return route.abort()
    switch (url.pathname) {
      case '/api/me': return route.fulfill({ json: { email: 'fixture@routewise.local', must_change_password: false } })
      case '/api/swarm/options': return route.fulfill({ json: { administrator, models: ['auto', ...models, models[0]] } })
      case '/api/swarm': return route.fulfill({ json: { profiles, catalog: {}, scheduler: {}, clients: {}, orchestrations: {}, agents: { reviewer: { role: 'reviewer', model: 'auto-fast', rules: [] } } } })
      case '/api/swarm/profiles': {
        expect(administrator).toBe(true)
        expect(route.request().method()).toBe('PUT')
        const body = route.request().postDataJSON() as Profiles
        writes.push(body)
        if (rejectNext) {
          rejectNext = false
          return route.fulfill({ status: 422, json: { error: { message: 'Fixture rejected the pool' } } })
        }
        profiles = body
        return route.fulfill({ json: { profiles } })
      }
      default: return url.pathname.startsWith('/api/') ? route.fulfill({ status: 404, json: {} }) : route.continue()
    }
  })
  const documentResponse = await page.goto('/dashboard#/swarm')
  // Vite's source-only runner serves the document with a trailing slash.
  if (documentResponse?.status() === 404) await page.goto('/dashboard/#/swarm')
  await expect(page.getByRole('heading', { name: 'Direct catalog' })).toBeVisible()
  return { writes, reject: () => { rejectNext = true } }
}

const notices = (page: Page) => page.getByRole('region', { name: /Notifications/ })
const profile = (page: Page) => page.getByLabel('Profile to edit')
const save = (page: Page) => page.getByRole('button', { name: 'Save profiles' })
const saved = (page: Page) => page.getByLabel('Saved active pool')
const scope = (page: Page) => page.getByLabel('Profile model pools')

async function capture(page: Page, project: string, stage: string) {
  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  const file = path.join(ARTIFACTS_DIR, 'screenshots', `${project}-pools-${stage}.png`)
  if (stage === 'editor') await scope(page).screenshot({ path: file, animations: 'disabled' })
  else await page.screenshot({ path: file, animations: 'disabled', fullPage: true })
}

async function saveProfiles(page: Page) {
  const response = page.waitForResponse(r => r.url().endsWith('/api/swarm/profiles') && r.request().method() === 'PUT')
  await save(page).click()
  expect((await response).status()).toBe(200)
}

test('profile pools keep saved routing separate from drafts and survive reload', async ({ page, baseURL }, info) => {
  const { writes } = await fixture(page, new URL(baseURL!).origin)
  await capture(page, info.project.name, 'overview')
  await expect(profile(page).locator('option')).toHaveCount(7)
  await expect(saved(page)).toContainText('Dynamic default')
  await page.getByRole('button', { name: 'Customize default' }).click()
  await expect(page.getByLabel('Pool name')).toHaveValue('Default copy')
  await expect(page.getByLabel('Selected pool models').getByRole('listitem')).toHaveCount(3)
  await page.getByLabel('Pool name').fill('Review models')
  await page.getByRole('button', { name: `Remove ${longId}` }).click()
  await page.getByLabel('Draft active pool').selectOption({ label: 'Review models' })
  await expect(saved(page)).toContainText('Dynamic default')
  await expect(scope(page)).toContainText('Unsaved changes')
  await saveProfiles(page)
  await expect(saved(page)).toContainText('Review models · 2 models')
  await expect(notices(page).getByText('Saved', { exact: true })).toBeVisible()
  const first = writes[0]['auto-fast'].active_pool!
  expect(first).toMatch(/^[A-Za-z0-9_-]{1,48}$/)
  expect(first).not.toBe('default')
  expect(writes[0]['auto-fast'].pools?.[first]).toEqual({ name: 'Review models', models: models.slice(0, 2) })
  expect(writes[0]['auto-quality']).toEqual(initial['auto-quality'])

  await page.getByRole('button', { name: 'New pool', exact: true }).click()
  await expect(save(page)).toBeDisabled()
  await page.getByLabel('Pool name').fill('  ')
  await expect(save(page)).toBeDisabled()
  await page.getByLabel('Pool name').fill('Long context')
  await expect(save(page)).toBeDisabled()
  await page.getByLabel('Search model catalog').fill('no match')
  await expect(scope(page)).toContainText('No matching models')
  await page.getByLabel('Search model catalog').fill('LONG-MODEL-ID')
  await page.getByRole('button', { name: `Add ${longId}` }).click()
  await expect(page.getByRole('button', { name: `Add ${longId}` })).toBeDisabled()
  await page.getByLabel('Search model catalog').press('Enter')
  expect(writes).toHaveLength(1)
  await capture(page, info.project.name, 'editor')
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(info.project.use.viewport?.width)
  await saveProfiles(page)
  await expect(scope(page)).not.toContainText('Unsaved changes')
  await page.reload()
  await expect(saved(page)).toContainText('Review models · 2 models')
  await page.getByLabel('Pool to edit').selectOption({ label: 'Long context' })
  await expect(page.getByLabel('Selected pool models')).toContainText(longId)
  await profile(page).selectOption('auto-quality')
  await expect(saved(page)).toContainText('Dynamic default')
  await expect(page.getByLabel('Pool to edit').locator('option')).toHaveCount(1)
  await profile(page).selectOption('auto-fast')
  await page.getByLabel('Enable auto-fast').uncheck()
  await expect(page.getByLabel('Draft active pool')).toHaveValue(first)
  await page.getByLabel('Enable auto-fast').check()
  await page.getByLabel('Pool to edit').selectOption({ label: 'Review models' })
  await page.getByRole('button', { name: 'Delete pool', exact: true }).click()
  await page.getByRole('button', { name: 'Confirm delete pool' }).click()
  await expect(page.getByLabel('Draft active pool')).toHaveValue('')
  await expect(saved(page)).toContainText('Review models')
  await saveProfiles(page)
  await expect(saved(page)).toContainText('Dynamic default')
  expect(writes[2]['auto-fast']).not.toHaveProperty('active_pool')
  expect(Object.values(writes[2]['auto-fast'].pools ?? {})).toEqual([{ name: 'Long context', models: [longId] }])
  await expect(page.getByRole('list', { name: 'Model assignments' })).toContainText('reviewer (reviewer)')
})

test('rejection keeps the edit and the saved pool unchanged; retry can restore the default', async ({ page, baseURL }) => {
  const { writes, reject } = await fixture(page, new URL(baseURL!).origin)
  await page.getByRole('button', { name: 'Customize default' }).click()
  await page.getByLabel('Draft active pool').selectOption({ label: 'Default copy' })
  await saveProfiles(page)
  await expect(saved(page)).toContainText('Default copy · 3 models')
  await page.getByLabel('Pool name').fill('Renamed')
  await page.getByRole('button', { name: 'Use dynamic default' }).click()
  reject()
  await save(page).click()
  await expect(notices(page).getByText('Error', { exact: true })).toHaveCount(1)
  await expect(notices(page)).toContainText('Check the values you entered, then try again')
  await expect(notices(page)).not.toContainText('Fixture rejected the pool')
  await expect(saved(page)).toContainText('Default copy · 3 models')
  await expect(page.getByLabel('Pool name')).toHaveValue('Renamed')
  await expect(page.getByLabel('Draft active pool')).toHaveValue('')
  await saveProfiles(page)
  await expect(saved(page)).toContainText('Dynamic default')
  expect(writes[2]).toEqual(writes[1])
  expect(writes[2]['auto-fast']).not.toHaveProperty('active_pool')
  await page.reload()
  await expect(saved(page)).toContainText('Dynamic default')
  await page.getByLabel('Pool to edit').selectOption({ label: 'Renamed' })
  await expect(page.getByLabel('Pool name')).toHaveValue('Renamed')
})

test('non-admin can inspect pools but cannot change instance policy', async ({ page, baseURL }) => {
  const { writes } = await fixture(page, new URL(baseURL!).origin, false)
  await expect(page.getByText('Instance policy is read-only for this account.')).toBeVisible()
  await profile(page).selectOption('auto-quality')
  await expect(saved(page)).toContainText('Dynamic default')
  await expect(page.getByRole('button', { name: 'New pool', exact: true })).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Customize default' })).toHaveCount(0)
  await expect(page.getByLabel('Draft active pool')).toHaveCount(0)
  await expect(save(page)).toHaveCount(0)
  expect(writes).toHaveLength(0)
})
