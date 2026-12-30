/// <reference lib="dom" />
import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'
import path from 'node:path'
import { ARTIFACTS_DIR } from '../fixtures/paths'
import type { Catalog, Profiles } from '../../src/api/orchestration'

const longId = `fixture/team/${'long-model-id-'.repeat(9)}v2`
const models = ['fixture/fast-v2', 'fixture/team/quality-v3', longId]
const initial: Profiles = {
  'auto-fast': { enabled: true },
  'auto-quality': { enabled: true },
  'auto-economy': { enabled: false },
}

// The Rust contract is delivered separately. Exercise the real dashboard over
// a stateful panel HTTP fixture, including a server-side rejection and reload.
async function fixture(page: Page, origin: string, administrator = true, extra: string[] = [], catalog: Catalog = {}) {
  let profiles = structuredClone(initial)
  const writes: Profiles[] = []
  let rejectNext = false
  await page.route('**/*', async route => {
    const url = new URL(route.request().url())
    if (url.origin !== origin) return route.abort()
    switch (url.pathname) {
      case '/api/matrix': return route.fulfill({ json: { models: [
        { provider: 'openai-api', model: 'a', available: true, tools: true, vision: false, quality: { general: 0.91, coding: 0.84, agentic: 0.78 }, imputed: ['agentic'] },
        { provider: 'claude-code', model: 'b', available: true, vision: true, quality: { reasoning: 0.86 } },
      ] } })
      case '/api/me': return route.fulfill({ json: { email: 'fixture@routewise.local', must_change_password: false } })
      case '/api/orchestration/options': return route.fulfill({ json: { administrator, models: ['auto', ...models, models[0], ...extra] } })
      case '/api/orchestration': return route.fulfill({ json: { profiles, catalog, scheduler: {}, clients: {}, workflows: {}, agents: { reviewer: { role: 'reviewer', model: 'auto-fast', rules: [] } } } })
      case '/api/orchestration/profiles': {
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
  const documentResponse = await page.goto('/dashboard#/models')
  // Vite's source-only runner serves the document with a trailing slash.
  if (documentResponse?.status() === 404) await page.goto('/dashboard/#/models')
  await expect(page.getByRole('heading', { name: 'Direct catalog' })).toBeVisible()
  return { writes, reject: () => { rejectNext = true } }
}

test('Direct catalog off does not remove Auto pool candidates or imply observed discovery', async ({ page, baseURL }, info) => {
  await fixture(page, new URL(baseURL!).origin, true, [], { enabled: false, deny: [models[1]] })
  await page.getByRole('button', { name: 'Models for auto-fast' }).click()
  const dialog = page.getByRole('dialog')
  await dialog.getByLabel('Saved candidates only').check()
  await expect(dialog.getByLabel(`Select ${models[0]}`, { exact: true })).toBeVisible({ timeout: 2000 })
  await expect(dialog.getByLabel(`Select ${models[1]}`, { exact: true })).toHaveCount(0)
  await expect(dialog).not.toContainText('no model can serve')
  await page.keyboard.press('Escape')
  await expect(page.getByText('Not observed in this dashboard')).toBeVisible()
  await page.screenshot({ path: path.join(ARTIFACTS_DIR, 'screenshots', `${info.project.name}-direct-off.png`), animations: 'disabled', fullPage: true })
})

test('Models and its inspector follow light and dark preferences', async ({ page, baseURL }, info) => {
  for (const scheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme: scheme })
    if (scheme === 'light') await fixture(page, new URL(baseURL!).origin, true, [], { enabled: false })
    await expect(page.locator('html')).toHaveCSS('color-scheme', scheme, { timeout: 1200 })
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(info.project.use.viewport?.width)
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, 'screenshots', `${info.project.name}-models-${scheme}.png`), animations: 'disabled', fullPage: true })
    await page.getByRole('button', { name: 'Models for auto-fast' }).click()
    await expect(page.getByRole('dialog')).toHaveCSS('color-scheme', scheme)
    await page.keyboard.press('Escape')
    await expect(page.getByRole('button', { name: 'Models for auto-fast' })).toBeFocused()
  }
})

test('matrix creates and reopens a mixed provider profile', async ({page,baseURL},info) => {

  const {writes}=await fixture(page,new URL(baseURL!).origin,true,['openai-api/a','claude-code/b'])
  const dialog=page.getByRole('dialog')
  await page.getByRole('button',{name:'New profile'}).click({timeout:3000})
  await expect(dialog).toContainText('91%')
  await expect(dialog).toContainText('≈78%')
  await expect(dialog).toContainText('Tools: Yes')
  await expect(dialog).toContainText('Vision: No')
  await expect(dialog).toContainText('Tools: —')
  await dialog.getByRole('combobox', { name: 'Provider', exact: true }).selectOption('claude-code')
  await expect(dialog.getByLabel('Select openai-api/a', { exact: true })).toHaveCount(0)
  await expect(dialog.getByLabel('Select claude-code/b', { exact: true })).toBeVisible()
  await dialog.getByRole('combobox', { name: 'Provider', exact: true }).selectOption('')
  await dialog.getByLabel('Profile ID').fill('auto-fast')
  await expect(dialog.getByRole('button', { name: 'Save profile', exact: true })).toBeDisabled()
  await dialog.getByLabel('Profile ID').fill('auto-team')
  await dialog.getByLabel('Ranking strategy').selectOption('auto-fast')
  for(const id of ['openai-api/a','claude-code/b']) await dialog.getByLabel(`Select ${id}`,{exact:true}).check()
  expect(await dialog.evaluate(el=>el.scrollWidth<=el.clientWidth)).toBe(true)
  await page.screenshot({path:path.join(ARTIFACTS_DIR,'screenshots',`${info.project.name}-matrix.png`)})
  await dialog.getByRole('button',{name:'Save profile',exact:true}).click()
  await expect(dialog).toBeHidden()
  expect(writes[0]['auto-team']).toMatchObject({strategy:'auto-fast',active_pool:'pool-1',pools:{'pool-1':{models:['openai-api/a','claude-code/b']}}})
  await page.reload()
  await profile(page).selectOption('auto-team')
  await page.getByRole('button',{name:'Models for auto-team'}).click()
  await expect(dialog.getByLabel('Select claude-code/b')).toBeChecked()
  await page.keyboard.press('Escape')
  await profile(page).selectOption('auto-fast')
  await page.getByRole('button',{name:'Models for auto-fast'}).click()
  await expect(dialog.getByLabel('Select openai-api/a')).not.toBeChecked()
})

test('modal keeps edits through pool switches, dismissal attempts and rejected saves', async ({ page, baseURL }) => {
  const { writes, reject } = await fixture(page, new URL(baseURL!).origin)
  const trigger = page.getByRole('button', { name: 'Models for auto-fast' })
  const dialog = page.getByRole('dialog')
  await trigger.click()
  await dialog.getByLabel(`Select ${models[0]}`, { exact: true }).check()
  await dialog.getByLabel('Pool name').fill('Fast pool')
  await dialog.getByRole('button', { name: 'Save profile' }).click()
  await expect(dialog).toBeHidden()
  await expect(saved(page)).toContainText('Fast pool')
  await trigger.click()
  await dialog.getByLabel('Pool name').fill('Fast edited')
  await dialog.getByLabel('Active pool').selectOption('')
  await expect(dialog).toContainText('Saved pool: Fast pool')
  await dialog.getByLabel('Active pool').selectOption('pool-1')
  await expect(dialog.getByLabel('Pool name')).toHaveValue('Fast edited')
  await page.keyboard.press('Escape')
  await expect(dialog.getByRole('button', { name: 'Keep editing' })).toBeVisible()
  await dialog.getByRole('button', { name: 'Keep editing' }).click()
  reject()
  await dialog.getByRole('button', { name: 'Save profile' }).click()
  await expect(notices(page).getByText('Error', { exact: true })).toBeVisible()
  await expect(dialog.getByLabel('Pool name')).toHaveValue('Fast edited')
  await dialog.getByRole('button', { name: 'Save profile' }).click()
  await expect(dialog).toBeHidden()
  expect(writes).toHaveLength(3)
  expect(writes[2]).toEqual(writes[1])
  await trigger.click()
  await expect(dialog.getByLabel('Pool name')).toHaveValue('Fast edited')
  await dialog.getByLabel('Pool name').fill('Discard me')
  await page.keyboard.press('Escape')
  await dialog.getByRole('button', { name: 'Discard changes' }).click()
  await expect(dialog).toBeHidden()
  await expect(trigger).toBeFocused()
  await trigger.click()
  await expect(dialog.getByLabel('Pool name')).toHaveValue('Fast edited')
  await dialog.getByLabel('Active pool').selectOption('')
  await dialog.getByRole('button', { name: 'Save profile' }).click()
  await expect(dialog).toBeHidden()
  await expect(saved(page)).toContainText('Dynamic default')
  expect(writes[3]['auto-fast']).not.toHaveProperty('active_pool')
  expect(writes[3]['auto-fast'].pools?.['pool-1'].name).toBe('Fast edited')
})

test('all seven built-in pickers show dynamic candidates without claiming hidden models', async ({ page, baseURL }) => {
  const { writes } = await fixture(page, new URL(baseURL!).origin, true, [], { deny: [models[1]] })
  const dialog = page.getByRole('dialog')
  const builtins = {
    'auto-fast': 'Speed', 'auto-quality': 'General quality', 'auto-economy': 'Lower cost',
    'auto-coding': 'Coding', 'auto-reasoning': 'Reasoning', 'auto-worker': 'Agent tasks, coding, speed and cost',
    'auto-orchestrator': 'Reasoning, agent tasks, quality and tools',
  }
  for (const [alias, ranking] of Object.entries(builtins)) {
    await profile(page).selectOption(alias)
    const trigger = page.getByRole('button', { name: `Models for ${alias}`, exact: true })
    await trigger.click()
    await expect(dialog).toContainText('Saved pool: Dynamic default')
    await expect(dialog).toContainText(`Ranking: ${ranking}.`)
    await expect(dialog).toContainText('Blocked by visibility lists')
    await dialog.getByLabel('Saved candidates only').check()
    await expect(dialog.getByLabel(`Select ${models[0]}`, { exact: true })).toBeVisible()
    await expect(dialog.getByLabel(`Select ${models[1]}`, { exact: true })).toHaveCount(0)
    await dialog.getByRole('button', { name: 'Cancel', exact: true }).click()
    await expect(dialog).toBeHidden()
  }
  await profile(page).selectOption('auto-fast')
  await page.getByRole('button', { name: 'New pool', exact: true }).click()
  await expect(page.getByRole('button', { name: 'New profile', exact: true })).toBeDisabled()
  await expect(page.getByRole('button', { name: 'Models for auto-fast', exact: true })).toBeDisabled()
  expect(writes).toHaveLength(0)
})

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
  const response = page.waitForResponse(r => r.url().endsWith('/api/orchestration/profiles') && r.request().method() === 'PUT')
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
  await page.getByRole('link', { name: 'Manage agent assignments in Orchestration' }).click()
  await page.getByRole('button', { name: 'reviewer', exact: true }).click()
  await expect(page.getByRole('combobox', { name: 'Assigned model' })).toHaveValue('auto-fast')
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
  await page.getByLabel('Profile to inspect').selectOption('auto-quality')
  await expect(saved(page)).toContainText('Dynamic default')
  await expect(page.getByRole('button', { name: 'New pool', exact: true })).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Customize default' })).toHaveCount(0)
  await expect(page.getByLabel('Draft active pool')).toHaveCount(0)
  await expect(save(page)).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'New profile', exact: true })).toHaveCount(0)
  await page.getByRole('button', { name: 'Models for auto-quality', exact: true }).click()
  const dialog = page.getByRole('dialog')
  await expect(dialog.getByLabel(`Select ${models[0]}`, { exact: true })).toBeDisabled()
  await expect(dialog.getByRole('button', { name: 'Save profile', exact: true })).toHaveCount(0)
  expect(writes).toHaveLength(0)
})
