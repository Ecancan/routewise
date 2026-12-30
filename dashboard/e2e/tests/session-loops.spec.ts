import { expect, test, type Page } from '@playwright/test'
import { BASE_URL, EMAIL, PASSWORD } from '../fixtures/paths'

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

function trace(id: string, session_ref: string, started: number, turn_ref: string | undefined = id, parent_request?: string) {
  const selected = `model-${id}`
  return {
    id, session_ref, turn_ref, started, parent_request, cycle_kind: parent_request ? 'tool' : 'user',
    requested: 'auto', harness: 'Hermes', provider: 'fixture', selected, status: 'running', phase: 'attempt',
    input_tokens: 124, output_tokens: 0, decisions: [], attempts: [], events: [
      { kind: 'received', at: started },
      { kind: 'selected', at: started + 0.1, provider: 'fixture', model: selected },
      { kind: 'attempt', at: started + 0.2, provider: 'fixture', model: selected, status: 'running' },
    ],
  }
}

type Trace = Omit<ReturnType<typeof trace>, 'turn_ref'> & { turn_ref?: string; previous_request?: string }
function complete(row: Trace, actual = row.selected) {
  const finished = row.started + 1
  return { ...row, finished, actual, status: 'complete', phase: 'terminal', output_tokens: 42,
    events: [...row.events, { kind: 'terminal', at: finished, provider: row.provider, status: 'complete', model: actual }] }
}

const first = trace('alpha', 'sess-a', 1710000000)
const other = trace('bravo', 'sess-b', first.started + 1)
const tool = { ...trace('lookup', first.session_ref, first.started + 2, first.turn_ref), previous_request: first.id, cycle_kind: 'tool' }
const next = trace('delta', first.session_ref, first.started + 4)

async function boot(page: Page, rows: Trace[], history: Trace[] = []) {
  const feed = { rows }
  await page.route(url => url.origin === BASE_URL && url.pathname === endpoint, route => {
    const query = new URL(route.request().url()).searchParams
    // Exercise fallback polling without letting the real event stream drive updates.
    if (query.has('watch')) return route.fulfill({ status: 204 })
    if (query.get('history') === '1') {
      const session = query.get('session_ref')
      const matches = history.filter(row => !session || session === row.session_ref)
      return route.fulfill({ json: query.get('offset') === '0' ? matches : [] })
    }
    return route.fulfill({ json: feed.rows })
  })
  await page.goto('/dashboard#/live-routing')
  await expect(page.getByRole('heading', { name: 'Live Routing', exact: true })).toBeVisible()
  const lanes = page.getByTestId('session-lane')
  const diagram = page.getByRole('list', { name: 'Observed routing path' })
  return { feed, lanes, diagram, button: (name: string) => page.getByRole('button', { name, exact: true }) }
}

test('one shared viewport keeps a verified loop and a parallel session visible', async ({page}) => {
  const {diagram} = await boot(page,[tool, complete(first), {...other,harness:'OpenCode'}])
  await expect(diagram).toHaveCount(1)
  await expect(diagram.locator('.react-flow__viewport')).toHaveCount(1)
  await expect(diagram.getByTestId('cycle-loop')).toBeVisible()
  await expect(diagram).toContainText(other.selected)
  await expect(diagram).toContainText(tool.selected)
  await expect(diagram.locator('.react-flow__controls')).toHaveCount(1)
  await diagram.screenshot({path:`${process.env.E2E_ARTIFACTS_DIR ?? test.info().outputDir}/${test.info().project.name}-combined.png`})
})

test('parallel live sessions keep separate lanes and Focus switches the observed path', async ({ page }) => {
  const { lanes, diagram } = await boot(page, [first, other])
  await expect(lanes).toHaveCount(2)
  for (const row of [first, other]) {
    const lane = lanes.filter({ hasText: row.selected })
    await expect(lane).toBeVisible()
    await lane.getByRole('button', { name: 'Focus', exact: true }).click()
    await expect(diagram).toContainText(row.selected)
    await page.getByRole('button', {name:'Sessions',exact:true}).click()
  }
})

test('a tool cycle loops back in its turn but a new user starts a fresh path', async ({ page }) => {
  const { feed, lanes, diagram } = await boot(page, [first])
  await expect(lanes).toHaveCount(1)
  await expect(page.getByTestId('cycle-loop')).toHaveCount(0)
  feed.rows = [tool, complete(first)]
  await expect(diagram).toContainText(tool.selected)
  await expect(lanes).toHaveCount(1)
  await expect(page.getByTestId('cycle-loop')).toBeVisible()
  await diagram.screenshot({path:`${process.env.E2E_ARTIFACTS_DIR ?? test.info().outputDir}/${test.info().project.name}-loop.png`})
  feed.rows = [next, complete(tool), complete(first)]
  await expect(diagram).toContainText(next.selected)
  await expect(lanes).toHaveCount(1)
  await expect(page.getByTestId('cycle-loop')).toHaveCount(0)
})

for (const present of [true, false]) {
  test(`interleaved requests without turn refs: predecessor ${present ? 'present' : 'missing'}`, async ({ page }) => {
    const prior = complete({ ...first, turn_ref: undefined })
    const unrelated = complete({ ...trace('interleaved', first.session_ref, first.started + 1), turn_ref: undefined })
    const successor = { ...tool, turn_ref: undefined }
    const { diagram } = await boot(page, [successor, unrelated, ...(present ? [prior] : [])])
    await expect(diagram).toContainText(successor.selected)
    await expect(diagram).not.toContainText(unrelated.selected)
    const loop = diagram.getByTestId('cycle-loop')
    if (present) {
      await expect(diagram).toContainText(prior.selected)
      await expect(loop).toHaveAttribute('data-return-source', 'alpha:3')
      await expect(loop).toHaveAttribute('data-return-target', 'lookup:0')
    } else {
      await expect(loop).toHaveCount(0)
    }
  })
}

test('parallel requests in one session remain distinct without inventing a loop', async ({ page }) => {
  const sibling = trace('sibling', first.session_ref, first.started, first.turn_ref)
  const { lanes } = await boot(page, [first, sibling])
  await expect(lanes).toHaveCount(1)
  await expect(lanes).toContainText(first.selected)
  await expect(lanes).toContainText(sibling.selected)
  await expect(page.getByTestId('cycle-loop')).toHaveCount(0)
})

test('history stays selected through a new cycle until Jump to live', async ({ page }) => {
  const archived = complete(trace('archive', first.session_ref, first.started - 10))
  const { feed, lanes, diagram, button } = await boot(page, [first], [archived])
  await expect(lanes).toHaveCount(1)
  await button('History').click()
  await page.getByText(archived.actual, { exact: false }).first().click()
  await expect(diagram).toContainText(archived.actual)
  feed.rows = [tool, complete(first)]
  await expect(lanes).toContainText(tool.selected)
  await expect(diagram).toContainText(archived.actual)
  await button('Jump to live').click()
  await expect(diagram).toContainText(tool.selected)
})

test('Pause freezes the pinned request; Resume updates it without following a newer session', async ({ page }) => {
  await page.clock.install()
  const { feed, lanes, diagram, button } = await boot(page, [first])
  await expect(lanes).toHaveCount(1)
  await expect(diagram).toContainText(first.selected)
  await button('Pin').click()
  await button('Pause').click()
  feed.rows = [other, complete(first, 'alpha-result')]
  await page.clock.runFor(3500)
  await expect(diagram).not.toContainText('alpha-result')
  await expect(diagram).toContainText(first.selected)
  await button('Resume').click()
  const pinned = lanes.filter({hasText: first.session_ref})
  await expect(pinned).toContainText('alpha-result')
  await expect(pinned).not.toContainText(other.selected)
  await expect(lanes).toHaveCount(2)
})

for (const theme of ['dark', 'light'] as const) {
  test(`parallel lanes and long model names fit the viewport in ${theme} mode`, async ({ page }) => {
    const long = trace('unbroken'.repeat(16), first.session_ref, first.started + 2)
    const { lanes, diagram } = await boot(page, [long, other])
    await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), theme === 'dark')
    await expect(lanes).toHaveCount(2)
    await expect(diagram).toHaveCount(1)
    await expect(diagram.locator('.react-flow')).toHaveCount(1)
    await expect(diagram.locator('.react-flow__viewport').getByTestId('session-lane')).toHaveCount(2)
    await expect(diagram.locator('.react-flow__controls')).toHaveCount(1)
    await expect(diagram.filter({hasText:long.selected})).toBeVisible()
    const flow = page.getByRole('region', { name: 'Routing flow' })
    await expect(flow).toBeVisible()
    await page.screenshot({path:`${process.env.E2E_ARTIFACTS_DIR ?? test.info().outputDir}/${test.info().project.name}-${theme}.png`,fullPage:true})
    for (const element of [page.locator('html'), flow, ...await lanes.all()]) {
      await expect(element).toBeVisible()
      expect(await element.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(0)
    }
  })
}
