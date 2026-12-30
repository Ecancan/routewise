import { expect, test } from '@playwright/test'
import { ARTIFACTS_DIR, BASE_URL, EMAIL, MOCK_URL, PASSWORD } from '../fixtures/paths'

const endpoint = '/api/activity/flow'

test.beforeEach(async ({ page }) => {
  await page.route('**/*', r => new URL(r.request().url()).origin === BASE_URL ? r.continue() : r.abort())
  expect((await page.request.get(endpoint)).status()).toBe(401)
  expect((await page.request.get(`${endpoint}?history=1`)).status()).toBe(401)
  const session = await page.request.post('/api/session', {
    headers: { Origin: BASE_URL }, data: { email: EMAIL, password: PASSWORD },
  })
  expect(session.status()).toBe(200)
  expect((await session.json()).must_change_password).toBe(false)
})

test('reverse-order loopback completions fit the viewport, stay pinned and omit private data', async ({ page }, info) => {
  const models = ['e2e-dag', 'e2e-alternate']
  const clients = ['hermes', 'opencode']
  const machines = models.map((_, i) => `flow-${info.project.name}-${info.repeatEachIndex.toString(36)}-${i}-wwwwwww`)
  const keys = await Promise.all(clients.map(async (kind, i) => {
    const issued = await page.request.post('/api/clients', { headers: { Origin: BASE_URL },
      data: { action: 'create', scope: 'client', kind, id: machines[i], label: machines[i], models: null } })
    expect(issued.status()).toBe(200)
    const { token } = await issued.json()
    const headers = { Authorization: 'Bearer ' + token }
    expect((await fetch(BASE_URL + endpoint, { headers })).status).toBe(401)
    return { headers, token }
  }))
  const runningOption = async (i: number) => {
    const rows = await (await page.request.get(endpoint)).json() as {machine:string; id:string}[]
    const row = rows.find(r => r.machine === machines[i])
    expect(row).toBeDefined()
    return page.getByLabel('Follow request').locator(`option[value="${row!.id}"]`).filter({ hasText: clients[i] })
  }
  const start = (model: string, i: number) => fetch(`${BASE_URL}/v1/chat/completions`, {
      method: 'POST', headers: { ...keys[i].headers, 'Content-Type': 'application/json',
        'X-Routewise-Client': 'spoofed', 'X-Routewise-Turn': `private-turn-${i}` },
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
    await expect(diagram).toContainText(machines[0])
    await expect(diagram).toContainText(clients[0])
    await expect(current).toContainText('Primary execution')
    await expect(current).toContainText('running')
    await expect(diagram).toContainText('Requested model matched an eligible direct route')
    const firstOption = await runningOption(0)
    await chooser.selectOption(await firstOption.getAttribute('value') ?? '')
    const second = start(models[1], 1)
    await expect.poll(async () => (await (await page.request.get(endpoint)).json()).some((r: {machine:string}) => r.machine === machines[1])).toBe(true)
    const secondOption = await runningOption(1)
    await expect(secondOption).toContainText('running')
    await expect.poll(async () => (await release(models[1])).status).toBe(204)
    expect((await second)?.status).toBe(200)
    await expect(secondOption).toContainText('complete')
    await expect(current).toContainText(models[0])
    await expect(diagram).not.toContainText(models[1])
    await current.click()
    const modal = page.getByRole('dialog')
    await expect(modal).toContainText('Primary execution', { timeout: 2000 })
    await expect(modal).toContainText('running')
    await expect(modal).not.toContainText(models[1])
    expect((await release(models[0])).status).toBe(204)
    expect((await first)?.status).toBe(200)
    await expect(modal).toContainText('complete')
    await expect(modal).toContainText('1 message')
    await expect(modal).toContainText('Response')
    await expect(modal).not.toContainText('hold-live-routing-fixture')
    await page.keyboard.press('Escape')
    await expect(current).toHaveCount(0)
    await expect(diagram).toContainText(/complete · \d+ ms/)
  } finally {
    await Promise.allSettled(models.map(release))
  }
  const snapshot = await page.request.get(endpoint)
  expect(snapshot.status()).toBe(200)
  const text = await snapshot.text()
  for (const { token } of keys) expect(text.includes(token)).toBe(false)
  expect(text).not.toMatch(/private-turn|hold-live-routing-fixture|loopback DAG result|"session"|"address"/)
  const rows = JSON.parse(text) as {id:string; harness:string; machine:string}[]
  const ids = models.map((model,i) => {
    const row = rows.find(r => r.machine === machines[i] && r.harness === clients[i])
    expect(row).toMatchObject({ requested:`openai-api/${model}`, route:'direct', provider:'openai-api',
      selected:model, actual:model, status:'complete', attempts:[{provider:'openai-api',model,status:'complete'}],
      events: [ { kind: 'received' }, { kind: 'selected', reason: expect.any(String) },
        { kind: 'attempt', status: 'running' }, { kind: 'attempt', status: 'complete' }, { kind: 'terminal', status: 'complete' } ] })
    return row!.id
  })
  expect(new Set(ids).size).toBe(2)
  await expect.poll(async () => {
    const history = await page.request.get(`${endpoint}?history=1`)
    expect(history.status()).toBe(200)
    const body = await history.text()
    expect(body).not.toMatch(/private-turn|hold-live-routing-fixture/)
    const archived = JSON.parse(body) as {id:string;finished:number;session_ref:string}[]
    return ids.every(id => archived.some(row=>row.id===id && !!row.finished && !!row.session_ref))
  }).toBe(true)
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

test('decision explains an economy pick outside the shortlist', async ({page}, info) => {
  const row = {id:'economy',started:10,finished:11,status:'complete',requested:'auto',decisions:['jev'],attempts:[],
    selected:'gpt-6.1-terra',actual:'gpt-6.1-terra',threshold:0.65,
    economy:{id:'openai-codex::gpt-6.1-terra',floor:0.757,count:8,quality:0.81,quota:0.21},
    ranking:[{id:'astra',score:0.549,quality:0.957,quota:0.959},{id:'deepseek',score:0.449,quality:0.663,quota:0.02}],
    events:[{kind:'decision',at:10.2,status:'complete',pick:{choice:'deepseek',confidence:0.47,threshold:0.65,options:['astra','deepseek'],total:2}}]}
  await page.route('**/api/activity/flow', route => route.fulfill({json:[row]}))
  await page.goto('/dashboard#/live-routing')
  await page.getByRole('button',{name:'Inspect Decision'}).click()
  const dialog = page.getByRole('dialog')
  for (const value of ['Outside the shortlist','8 eligible models','0.757','0.663','lowest quota cost','openai-codex::gpt-6.1-terra']) await expect(dialog).toContainText(value)
  await expect(dialog).not.toContainText('used a default')
  for (const dark of [true,false]) {
    await page.evaluate(mode=>document.documentElement.classList.toggle('dark', mode),dark)
    expect(await dialog.evaluate(el=>el.scrollWidth<=el.clientWidth)).toBe(true)
    await dialog.screenshot({path:`${ARTIFACTS_DIR}/screenshots/${info.project.name}-economy-${dark}.png`})
  }
})

test('decision details distinguish confidence, shortlist scores and execution', async ({page}, info) => {
  const row = {id:'trace-inspect',started:10,finished:11,status:'complete',requested:'auto',decisions:['jev'],attempts:[],
    selected:'alpha',actual:'served',threshold:0.65,classification:{workload:{choice:'coding',confidence:0.92}},
    ranking:[{id:'alpha',score:1.23,quality:2,quota:1},{id:'beta',score:1.12,quality:2,quota:2}],
    events:[{kind:'decision',at:10.2,status:'complete',pick:{choice:'beta',confidence:0.4,threshold:0.65,options:['alpha','beta'],total:2}}]}
  await page.route('**/api/activity/flow', route => route.fulfill({json:[row]}))
  await page.goto('/dashboard#/live-routing')
  await page.getByRole('button',{name:'Inspect Decision'}).click()
  const dialog = page.getByRole('dialog')
  for (const value of ['coding · 92%', 'Backend choice: beta', '40% confidence', 'Below threshold', 'Selected: alpha','Actual: served','Score 1.230']) await expect(dialog).toContainText(value)
  expect(await dialog.evaluate(el=>el.scrollWidth<=el.clientWidth)).toBe(true)
  for (const dark of [true,false]) {
    await page.evaluate(mode=>document.documentElement.classList.toggle('dark', mode),dark)
    await dialog.screenshot({path:`${ARTIFACTS_DIR}/screenshots/${info.project.name}-inspect-${dark}.png`})
  }
})

test('execution inspector expires when ring eviction shifts fallback indexes', async ({page}) => {
  const events = [
    {kind:'received',at:10,status:'routing'},
    ...['first','second','third'].map((model,i) => ({kind:'fallback',at:11+i,status:'running',model})),
    ...Array.from({length:60}, (_,i) => ({kind:'attempt',at:14+i,status:'error'})),
  ]
  const row = {id:'ring',started:10,status:'running',requested:'auto',decisions:[],attempts:[],events,event_evictions:0}
  await page.route('**/api/activity/flow', route => route.fulfill({json:[row]}))
  await page.goto('/dashboard#/live-routing')
  await page.getByRole('button',{name:'Inspect Fallback 2'}).click()
  await expect(page.getByRole('dialog')).toContainText('second')
  events.splice(1,1)
  events.push({kind:'attempt',at:74,status:'running'})
  row.event_evictions++
  await expect(page.getByRole('button',{name:/Trace expired/})).toBeVisible()
  await expect(page.getByRole('dialog')).toHaveCount(0)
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
