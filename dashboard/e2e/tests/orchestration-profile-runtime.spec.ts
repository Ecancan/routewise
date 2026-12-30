import { createHash } from 'node:crypto'
import { readFileSync, readdirSync } from 'node:fs'
import path from 'node:path'
import { expect, test } from '@playwright/test'
import { ARTIFACTS_DIR, BASE_URL, EMAIL, MOCK_URL, PASSWORD, PORT } from '../fixtures/paths'

const hash = (bytes: Buffer) => createHash('sha256').update(bytes).digest('hex')

test('saved profiles still select their actual pool upstream with Direct Catalog off', async ({ page }, info) => {
  await page.route('**/*', r => new URL(r.request().url()).origin === BASE_URL ? r.continue() : r.abort())
  const root = path.resolve('..')
  const fixtureDir = path.join(root, 'target')
  const homes = readdirSync(fixtureDir).filter(name => name.startsWith(`dashboard-e2e-${PORT}-`))
  expect(homes).toHaveLength(1)
  const home = path.join(fixtureDir, homes[0])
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

  await page.goto('/dashboard#/models')
  await page.getByLabel('E-mail').fill(EMAIL)
  await page.getByLabel('Password').fill(PASSWORD)
  const session = page.waitForResponse(r => r.url() === `${BASE_URL}/api/session` && r.request().method() === 'POST')
  await page.getByRole('button', { name: 'Sign in' }).click()
  expect((await session).status()).toBe(200)
  const issued = await page.request.post('/api/clients', { headers: { Origin: BASE_URL },
    data: { action: 'create', scope: 'shared', label: 'Profiles', models: null } })
  expect(issued.status()).toBe(200)
  const { token } = await issued.json()
  const headers = { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' }
  const panel = page.getByRole('form', { name: 'Profile model pools' })
  const saved = panel.getByRole('status', { name: 'Saved active pool' })
  const route = `${BASE_URL}/api/orchestration/profiles`
  const catalogRoute = `${BASE_URL}/api/orchestration/catalog`
  const direct = page.getByRole('form', { name: 'Direct catalog' })
  const directID = 'openai-api/e2e-dag'
  const catalog = JSON.parse(readFileSync(path.join(home, 'routes.json'), 'utf8')).orchestration.catalog
  const models = async () => {
    const result = await fetch(`${BASE_URL}/v1/models`, { headers })
    expect(result.status).toBe(200)
    return (await result.json()).data.map(({ id }: { id: string }) => id)
  }
  const complete = (model: string) => fetch(`${BASE_URL}/v1/chat/completions`, { method: 'POST', headers,
    body: JSON.stringify({ model, messages: [{ role: 'user', content: 'Synthetic profile fixture' }] }) })
  await expect(saved).toContainText('Dynamic default')
  const other = { enabled: false, pools: { archive: { name: ' Kept as stored ', models: ['openai-api/e2e-dag'] } } }
  const put = (data: unknown) => page.request.put(route, { headers: { Origin: BASE_URL }, data })
  try {
    expect(await models()).toContain(directID)
    const writeCatalog = page.waitForResponse(r => r.url() === catalogRoute && r.request().method() === 'PUT')
    await direct.getByLabel('Enable direct catalog').uncheck()
    await direct.getByRole('button', { name: 'Save catalog' }).click()
    expect((await writeCatalog).status()).toBe(200)
    await expect(direct.getByRole('status')).toHaveText('Saved catalog: off')
    expect(await models()).toEqual(['auto'])
    const calls = async () => (await (await fetch(`${MOCK_URL}/calls`)).text())
    const before = await calls()
    expect((await complete(directID)).status).toBe(404)
    expect(await calls()).toBe(before)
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
      await expect(direct.getByRole('status')).toHaveText('Saved catalog: off')
      expect(await models()).toEqual(['auto', alias])
      const chat = await complete(alias)
      expect(chat.status).toBe(200)
      expect((await chat.json()).model).toBe(alias)
      expect(await (await fetch(`${MOCK_URL}/last-model`)).text()).toBe(model)
    }
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, 'screenshots', `${info.project.name}-rw36-runtime.png`), animations: 'disabled' })
  } finally {
    expect((await page.request.put(catalogRoute, { headers: { Origin: BASE_URL }, data: catalog })).status()).toBe(200)
    expect((await put({})).status()).toBe(200)
  }
})
