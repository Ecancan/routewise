import { createHash } from 'node:crypto'
import { readFileSync, readdirSync } from 'node:fs'
import path from 'node:path'
import { expect, test } from '@playwright/test'
import { ARTIFACTS_DIR, BASE_URL, EMAIL, MOCK_URL, PASSWORD, PORT } from '../fixtures/paths'

const hash = (bytes: Buffer) => createHash('sha256').update(bytes).digest('hex')

test('saving a profile pool changes persisted policy and the actual upstream', async ({ page }, info) => {
  await page.route('**/*', r => new URL(r.request().url()).origin === BASE_URL ? r.continue() : r.abort())
  const root = path.resolve('..')
  const fixtureDir = path.join(root, 'target')
  const homes = readdirSync(fixtureDir).filter(name => name.startsWith(`dashboard-e2e-${PORT}-`))
  expect(homes).toHaveLength(1)
  const home = path.join(fixtureDir, homes[0])
  const token = readFileSync(path.join(home, 'routewise-token'), 'utf8').trim()
  const headers = { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' }
  const alias = 'auto-fast'
  const assetDir = path.join(root, 'data/dashboard')
  const index = readFileSync(path.join(assetDir, 'index.html'), 'utf8')
  const assets = [...index.matchAll(/(?:src|href)="\/dashboard\/(assets\/index-[\w-]+\.(?:js|css))"/g)]
  expect(assets).toHaveLength(2)
  for (const [, asset] of assets) {
    const served = await fetch(`${BASE_URL}/dashboard/${asset}`)
    expect(served.status).toBe(200)
    expect(hash(Buffer.from(await served.arrayBuffer()))).toBe(hash(readFileSync(path.join(assetDir, asset))))
  }

  await page.goto('/dashboard#/orchestration')
  await page.getByLabel('E-mail').fill(EMAIL)
  await page.getByLabel('Password').fill(PASSWORD)
  const session = page.waitForResponse(r => r.url() === `${BASE_URL}/api/session` && r.request().method() === 'POST')
  await page.getByRole('button', { name: 'Sign in' }).click()
  expect((await session).status()).toBe(200)
  const panel = page.getByRole('form', { name: 'Profile model pools' })
  const saved = panel.getByRole('status', { name: 'Saved active pool' })
  const route = `${BASE_URL}/api/orchestration/profiles`
  await expect(saved).toContainText('Dynamic default')
  const other = { enabled: false, pools: { archive: { name: ' Kept as stored ', models: ['openai-api/e2e-dag'] } } }
  const put = (data: unknown) => page.request.put(route, { headers: { Origin: BASE_URL }, data })
  try {
    expect((await put({ 'auto-quality': other })).status()).toBe(200)
    await page.reload()
    await panel.getByLabel(`Enable ${alias}`).check()
    const pools = [['Primary', 'e2e-dag'], ['Alternate', 'e2e-alternate']] as const
    for (const [name, model] of pools) {
      await panel.getByRole('button', { name: 'New pool', exact: true }).click()
      await panel.getByLabel('Pool name').fill(name)
      await panel.getByRole('button', { name: `Add openai-api/${model}`, exact: true }).click()
      const active = panel.getByLabel('Draft active pool')
      await active.selectOption({ label: name })
      const id = await active.inputValue()
      const write = page.waitForResponse(r => r.url() === route && r.request().method() === 'PUT')
      await panel.getByRole('button', { name: 'Save profiles' }).click()
      expect((await write).status()).toBe(200)
      await expect(saved).toHaveText(`${name} · 1 model`)
      const disk = JSON.parse(readFileSync(path.join(home, 'routes.json'), 'utf8')).orchestration.profiles
      expect(disk[alias]).toMatchObject({ enabled: true, active_pool: id, pools: { [id]: { name, models: [`openai-api/${model}`] } } })
      expect(disk['auto-quality']).toEqual(other)
      await page.reload()
      await expect(saved).toHaveText(`${name} · 1 model`)
      const models = await fetch(`${BASE_URL}/v1/models?provider=routewise`, { headers })
      expect(models.status).toBe(200)
      expect((await models.json()).data.map(({ id }: { id: string }) => id)).toEqual(['auto', alias])
      const chat = await fetch(`${BASE_URL}/v1/chat/completions`, { method: 'POST', headers,
        body: JSON.stringify({ model: alias, messages: [{ role: 'user', content: 'Synthetic profile fixture' }] }) })
      expect(chat.status).toBe(200)
      expect((await chat.json()).model).toBe(alias)
      expect(await (await fetch(`${MOCK_URL}/last-model`)).text()).toBe(model)
    }
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, 'screenshots', `${info.project.name}-rw32-runtime.png`), animations: 'disabled' })
  } finally {
    expect((await put({})).status()).toBe(200)
  }
})
