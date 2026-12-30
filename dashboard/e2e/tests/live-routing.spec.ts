import { expect, test } from '@playwright/test'
import { ARTIFACTS_DIR, BASE_URL, EMAIL, PASSWORD } from '../fixtures/paths'

const endpoint = '/api/activity/flow'

test('Live Routing leaves the provider-to-actual edge inactive on failure before selection', async ({ page }) => {
  const started = 1710000000
  await page.route('**/api/activity/flow', r => r.fulfill({ json: [{
    id: 'early', started, finished: started + 1, requested: 'auto', status: 'error', decisions: [], attempts: [],
    events: [{ kind: 'received', at: started }, { kind: 'terminal', status: 'error', at: started + 1 }],
  }] }))
  await page.goto('/dashboard#/live-routing')
  await page.getByLabel('E-mail').fill(EMAIL)
  await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
  await page.getByRole('button', { name: 'Sign in', exact: true }).click()
  const diagram = page.getByRole('list', { name: 'Observed routing path' })
  await expect(diagram).toContainText('Not selected')
  const edge = diagram.locator('.react-flow__edge[data-id="2-3"]')
  await expect(edge.locator('.react-flow__edge-path')).toHaveAttribute('style', /var\(--muted-foreground\)/)
  await expect(edge).not.toHaveClass(/animated/)
})

test('Live Routing highlights the observed route and fallback without switching a pinned request', async ({ page }, info) => {
  await page.route('**/*', r => new URL(r.request().url()).origin === BASE_URL ? r.continue() : r.abort())
  expect((await page.request.get(endpoint)).status()).toBe(401)
  let requests = 0
  page.on('request', r => { if (new URL(r.url()).pathname === endpoint) requests++ })
  await page.goto('/dashboard#/activity')
  await expect(page.getByText(/sign in with an account/i)).toBeVisible()
  const flow = page.getByRole('region', { name: 'Routing flow' })
  await expect(flow).toHaveCount(0)
  expect(requests).toBe(0)
  if ((page.viewportSize()?.width ?? 0) < 768) await page.getByRole('button', { name: 'Toggle Sidebar' }).click()
  await page.getByRole('link', { name: 'Live Routing, sign-in required' }).click()
  await expect(page).toHaveURL(/#\/live-routing$/)
  await expect(page.getByRole('heading', { name: /sign in/i })).toBeVisible()
  await expect(flow).toHaveCount(0)
  expect(requests).toBe(0)

  await page.getByLabel('E-mail').fill(EMAIL)
  await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
  const session = page.waitForResponse(r => new URL(r.url()).pathname === '/api/session' && r.request().method() === 'POST')
  const started = 1710000000
  const primary = 'primary-model-with-a-long-unbroken-name'.repeat(5)
  let phase = 0
  let denied = false
  await page.route('**/api/activity/flow', r => denied ? r.fulfill({ status: 403, json: {} }) : r.fulfill({ json: [
    // The backend puts active requests first, not necessarily the newest request first.
    { id: 'one', started, requested: 'auto-fast', harness: 'Hermes', status: phase === 3 ? 'complete' : 'running',
      finished: phase === 3 ? started + 2.5 : null, actual: phase === 3 ? 'observed-model' : null,
      provider: phase >= 2 ? 'alternate-provider' : 'openai-api', selected: phase >= 2 ? 'next-model' : primary,
      decisions: ['router/decision'], attempts: [], events: [
        { kind: 'received', at: started },
        { kind: 'decision', provider: 'router', model: 'decision', reason: 'Profile route selected by policy', at: started + 0.1 },
        { kind: 'selected', provider: 'openai-api', model: primary, route: 'profile', reason: 'Primary pool match', at: started + 0.2 },
        { kind: 'attempt', provider: 'openai-api', model: primary, status: 'running', at: started + 0.3 },
        ...(phase >= 2 ? [
          { kind: 'attempt', provider: 'openai-api', model: primary, status: 'error', at: started + 0.8 },
          { kind: 'fallback', provider: 'alternate-provider', model: 'next-model', route: 'fallback-lane', reason: 'Previous attempt failed', at: started + 0.8 },
          { kind: 'selected', provider: 'alternate-provider', model: 'next-model', route: 'fallback-lane', at: started + 0.8 },
          { kind: 'attempt', provider: 'alternate-provider', model: 'next-model', status: 'running', at: started + 0.8 },
        ] : []),
        ...(phase === 3 ? [
          { kind: 'attempt', provider: 'alternate-provider', model: 'observed-model', status: 'complete', at: started + 2.5 },
          { kind: 'terminal', provider: 'alternate-provider', model: 'observed-model', status: 'complete', at: started + 2.5 },
        ] : []),
      ] },
    ...(phase >= 1 ? [{ id: 'two', started: started + 1, requested: 'auto', harness: 'OpenCode', status: 'complete',
      actual: 'other-result', decisions: [], attempts: [] }] : []),
  ] }))
  await page.getByRole('button', { name: 'Sign in', exact: true }).click()
  expect((await session).status()).toBe(200)
  await expect(page.getByRole('heading', { name: 'Live Routing', exact: true })).toBeVisible()
  const diagram = flow.getByRole('list', { name: 'Observed routing path' })
  const edges = diagram.locator('.react-flow__edge')
  const animated = diagram.locator('.react-flow__edge.animated')
  const current = diagram.locator('[aria-current="step"]')
  const chooser = flow.getByLabel('Follow request')
  await expect(diagram).toContainText('Hermes')
  await expect(flow.getByText('Live', { exact: true })).toBeVisible()
  await expect(diagram.locator('.react-flow__node')).toHaveCount(5)
  await expect(animated).toHaveCount(1)
  await expect(animated).toHaveAttribute('data-id', '2-execution-0')
  await expect(diagram).toContainText('Requested: auto-fast')
  await expect(diagram).toContainText('router/decision')
  await expect(diagram).toContainText('Profile route selected by policy')
  await expect(diagram).toContainText('Primary pool match')
  await expect(current).toHaveCount(1)
  await expect(current).toContainText(primary)
  await expect(current).toContainText('running')
  await expect(diagram.locator('[data-path="visited"]').first()).toBeVisible()
  await expect(diagram).toContainText('Waiting for output')
  phase = 1
  await expect(diagram).toContainText('other-result')
  await expect(current).toHaveCount(0) // Older snapshots have no event path to highlight.
  await chooser.selectOption('one')
  phase = 2
  await expect(current).toContainText('next-model')
  await expect(current).toContainText('running')
  await expect(current).toContainText('Fallback 1')
  await expect(animated).toHaveCount(1)
  await expect(animated).toHaveAttribute('data-id', 'execution-0-execution-1')
  await expect(diagram).toContainText('fallback-lane')
  await expect(diagram).toContainText('Previous attempt failed')
  await expect(diagram).toContainText('error')
  await expect(diagram).not.toContainText('other-result')
  phase = 3
  await expect(current).toHaveCount(0)
  await expect(diagram).toContainText('observed-model')
  await expect(diagram).toContainText('2500 ms')
  await expect(diagram.locator('.react-flow__node')).toHaveCount(6)
  await expect(edges).toHaveCount(5)
  await expect(animated).toHaveCount(0)
  await expect(chooser).toHaveValue('one')
  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  const geometry = await flow.evaluate(el => ({ viewport: document.documentElement.clientWidth, document: document.documentElement.scrollWidth,
    flow: el.clientWidth, scroll: el.scrollWidth }))
  await info.attach('lifecycle-geometry', { body: JSON.stringify(geometry), contentType: 'application/json' })
  expect(geometry.document).toBe(geometry.viewport)
  expect(geometry.scroll).toBeLessThanOrEqual(geometry.flow)

  await flow.screenshot({ path: `${ARTIFACTS_DIR}/screenshots/${info.project.name}-observed-routing-path.png` })
  await chooser.selectOption('')
  await expect(diagram).toContainText('other-result')
  denied = true
  await expect(flow).toHaveCount(0)
  await expect(page.getByRole('alert').filter({ hasText: 'Request traces are not available' })).toBeVisible()
  await page.goto('/dashboard#/activity')
  await expect(page.getByRole('heading', { name: 'Activity', exact: true })).toBeVisible()
  await expect(flow).toHaveCount(0)
})
