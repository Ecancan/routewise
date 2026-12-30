import { expect, test } from '@playwright/test'
import { readdirSync, readFileSync } from 'node:fs'
import { ARTIFACTS_DIR, BASE_URL, EMAIL, MOCK_URL, PASSWORD, PORT } from '../fixtures/paths'

const endpoint = '/api/activity/flow'

test.beforeEach(async ({ page }) => {
  await page.route('**/*', r => new URL(r.request().url()).origin === BASE_URL ? r.continue() : r.abort())
  expect((await page.request.get(endpoint)).status()).toBe(401)
  const session = await page.request.post('/api/session', {
    headers: { Origin: BASE_URL }, data: { email: EMAIL, password: PASSWORD },
  })
  expect(session.status()).toBe(200)
  expect((await session.json()).must_change_password).toBe(false)
})

test('reverse-order loopback completions fit the viewport, stay pinned and omit private data', async ({ page }, info) => {
  const homes = readdirSync('../target').filter(name => name.startsWith(`dashboard-e2e-${PORT}-`))
  expect(homes).toHaveLength(1)
  const token = readFileSync(`../target/${homes[0]}/routewise-token`, 'utf8').trim()
  const headers = { Authorization: `Bearer ${token}` }
  expect((await fetch(BASE_URL + endpoint, { headers })).status).toBe(401)
  const models = ['e2e-dag', 'e2e-alternate']
  // The router retains at most 32 characters of the client name.
  const clients = models.map((_, i) => `flow-${info.project.name}-${info.repeatEachIndex.toString(36)}-${i}-wwwwwww`)
  const start = (model: string, i: number) => fetch(`${BASE_URL}/v1/chat/completions`, {
      method: 'POST', headers: { ...headers, 'Content-Type': 'application/json',
        'X-Routewise-Client': clients[i], 'X-Routewise-Turn': `private-turn-${i}` },
      body: JSON.stringify({ model: `openai-api/${model}`, messages: [{role:'user',content:'hold-live-routing-fixture'}] }),
    }).catch(() => null)
  await page.goto('/dashboard#/live-routing')
  const flow = page.getByRole('region', {name:'Routing flow'})
  const chooser = flow.getByLabel('Follow request')
  const diagram = flow.getByRole('list', { name: 'Observed routing path' })
  const current = diagram.locator('[aria-current="step"]')
  const first = start(models[0], 0)
  const release = (model: string) => fetch(`${MOCK_URL}/release/${model}`, { method: 'POST' })
  try {
    await expect(diagram).toContainText(clients[0])
    await expect(current).toContainText('Primary execution')
    await expect(current).toContainText('running')
    await expect(diagram).toContainText('Requested model matched an eligible direct route')
    const firstOption = chooser.locator('option').filter({ hasText: clients[0] })
    await chooser.selectOption(await firstOption.getAttribute('value') ?? '')
    const second = start(models[1], 1)
    const secondOption = chooser.locator('option').filter({ hasText: clients[1] })
    await expect(secondOption).toContainText('running')
    await expect.poll(async () => (await release(models[1])).status).toBe(204)
    expect((await second)?.status).toBe(200)
    await expect(secondOption).toContainText('complete')
    await expect(current).toContainText(models[0])
    await expect(diagram).not.toContainText(models[1])
    expect((await release(models[0])).status).toBe(204)
    expect((await first)?.status).toBe(200)
    await expect(current).toHaveCount(0)
    await expect(diagram).toContainText(/complete · \d+ ms/)
  } finally {
    await Promise.allSettled(models.map(release))
  }
  const snapshot = await page.request.get(endpoint)
  expect(snapshot.status()).toBe(200)
  const text = await snapshot.text()
  expect(text.includes(token)).toBe(false)
  expect(text).not.toMatch(/private-turn|hold-live-routing-fixture|loopback DAG result|"session"|"address"/)
  const rows = JSON.parse(text) as {id:string; harness:string}[]
  const ids = models.map((model,i) => {
    const row = rows.find(r => r.harness === clients[i])
    expect(row).toMatchObject({ requested:`openai-api/${model}`, route:'direct', provider:'openai-api',
      selected:model, actual:model, status:'complete', attempts:[{provider:'openai-api',model,status:'complete'}],
      events: [ { kind: 'received' }, { kind: 'selected', reason: expect.any(String) },
        { kind: 'attempt', status: 'running' }, { kind: 'attempt', status: 'complete' }, { kind: 'terminal', status: 'complete' } ] })
    return row!.id
  })
  expect(new Set(ids).size).toBe(2)
  for (const [i,id] of ids.entries()) {
    await chooser.selectOption(id)
    await expect(chooser.locator('option:checked')).toContainText(clients[i])
    await expect(flow.getByRole('list', { name: 'Observed routing path' })).toContainText(clients[i])
    await expect(flow.getByRole('list', { name: 'Observed routing path' })).toContainText(`Selected: ${models[i]}`)
    await expect(flow.getByRole('list', { name: 'Observed routing path' })).not.toContainText(models[1-i])
  }
  await page.waitForResponse(r => r.url() === BASE_URL + endpoint && r.ok())
  await expect(chooser).toHaveValue(ids[1])
  await expect(flow.getByRole('list', { name: 'Observed routing path' })).toContainText(clients[1])

  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  const geometry = await flow.evaluate(section => {
    const bounds = (node: Element) => {
      const { left, right } = node.getBoundingClientRect()
      return { left, right }
    }
    return {
      viewport: document.documentElement.clientWidth,
      document: document.documentElement.scrollWidth,
      section: bounds(section),
      selector: bounds(section.querySelector('select')!),
      cards: [...section.querySelectorAll('[role="list"][aria-label="Observed routing path"] [role="listitem"]')].map(bounds),
    }
  })
  await info.attach('routing-flow-geometry', {body: JSON.stringify(geometry), contentType: 'application/json'})
  await page.screenshot({path:`${ARTIFACTS_DIR}/screenshots/${info.project.name}-real-flow.png`})
  expect.soft(geometry.document, 'document horizontal scroll width').toBeLessThanOrEqual(geometry.viewport)
  expect.soft(geometry.section.left).toBeGreaterThanOrEqual(0)
  expect.soft(geometry.section.right).toBeLessThanOrEqual(geometry.viewport)
  expect(geometry.cards).toHaveLength(5) // Four stages plus the primary execution branch.
  for (const [name, box] of Object.entries({selector: geometry.selector, ...Object.fromEntries(geometry.cards.map((card, i) => [`card ${i + 1}`, card]))})) {
    expect.soft(box.left, `${name} left edge`).toBeGreaterThanOrEqual(geometry.section.left)
    expect.soft(box.right, `${name} right edge`).toBeLessThanOrEqual(geometry.section.right)
  }
})

test('flow follows live updates without mixing requests', async ({page},info)=>{
  let done=false
  // Hold two traces in flight deterministically; finish the newer one first.
  let secondDone=false
  await page.route('**/api/activity/flow', r=>r.fulfill({json:[
    {id:'two',started:1710000001,status:secondDone?'complete':'running',harness:'OpenCode',requested:'auto-fast',decisions:[],route:'profile',provider:'openai-api',selected:'other',actual:secondDone?'other-result':null,attempts:[]},
    {id:'one',started:1710000000,status:done?'complete':'running',machine:'studio',harness:'Hermes',requested:'auto',decisions:['router/decision'],provider:'openai-codex',selected:'candidate',actual:done?'served':null,attempts:[
      {provider:'first',model:'retry',status:'error'}, ...(done?[{provider:'openai-codex',model:'served',status:'complete'}]:[])]},
  ]}))
  await page.goto('/dashboard#/live-routing')
  const flow=page.getByRole('region',{name:'Routing flow'})
  const pin=flow.getByLabel('Follow request')
  const diagram=flow.getByRole('list', { name: 'Observed routing path' })
  await expect(diagram).toContainText('other')
  await pin.selectOption('one')
  await expect(diagram).toContainText('candidate')
  await expect(diagram).toContainText('router/decision')
  secondDone=true
  await expect(pin.locator('[value="two"]')).toContainText('complete')
  await expect(diagram).not.toContainText('other-result')
  await pin.selectOption('two')
  await expect(diagram).toContainText('other-result')
  await pin.selectOption('one')
  done=true
  await expect(diagram).toContainText('served')
  await flow.getByText('Attempts (2)').click()
  await expect(flow.locator('details')).toContainText('first/retry · error')
  await expect(flow.locator('details')).toContainText('openai-codex/served · complete')
  expect(await flow.evaluate(el=>el.scrollWidth<=el.clientWidth)).toBe(true)
  await flow.screenshot({path:`${ARTIFACTS_DIR}/screenshots/${info.project.name}-flow.png`})
})
