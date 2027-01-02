import { expect, test } from '@playwright/test'
import path from 'node:path'
import { ARTIFACTS_DIR } from '../fixtures/paths'

// Synthetic GitHub verification/readiness. Real session/bearer and job storage
// between the panel write and external submission live in factory_lifecycle.rs.
for (const colorScheme of ['light', 'dark'] as const) {
  test(`Factory registry registers two repositories and reloads (${colorScheme})`, async ({ page, baseURL }, info) => {
    const projects: Record<string, unknown>[] = []
    const base = '/api/factory/project-registry'
    await page.emulateMedia({ colorScheme })
    await page.route('**/*', async route => {
      const url = new URL(route.request().url())
      if (url.origin !== new URL(baseURL!).origin) return route.abort()
      if (url.pathname === '/api/me') return route.fulfill({ json: { email: 'admin@example.test', must_change_password: false } })
      if (url.pathname === '/api/factory/policies') return route.fulfill({ json: { policies: [] } })
      if (url.pathname === base && route.request().method() === 'GET') {
        return route.fulfill({ json: { projects, connections: ['first-app', 'second-app'], test_policies: ['fixture-checks'] } })
      }
      if (url.pathname === base && route.request().method() === 'POST') {
        const data = route.request().postDataJSON()
        const first = projects.length === 0
        expect(data).toEqual({ project: first ? 'first' : 'second', repository: first ? 'fixture/First' : 'other/Second',
          branch: 'main', connection: first ? 'first-app' : 'second-app', test_policy: 'fixture-checks' })
        const project = { ...data, revision: 1, enabled: false, worker_configured: first, base_sha: 'a'.repeat(40), accounts: [] }
        projects.push(project)
        return route.fulfill({ status: 201, json: project })
      }
      if (url.pathname === `${base}/first` && route.request().method() === 'PUT') {
        const update = route.request().postDataJSON()
        expect(update).toEqual({ revision: 1, enabled: true, accounts: ['developer@example.test'] })
        projects[0] = { ...projects[0], ...update, revision: 2 }
        return route.fulfill({ json: projects[0] })
      }
      if (url.pathname.startsWith('/api/')) return route.fulfill({ status: 404, json: {} })
      return route.continue()
    })
    const goto = async () => {
      await page.goto('/dashboard#/orchestration')
      await page.getByRole('button', { name: 'Factory policies' }).click()
      await expect(page.getByRole('heading', { name: 'Project registry' })).toBeVisible()
    }
    await goto()
    for (const [project, repo, connection] of [['first', 'fixture/First', 'first-app'], ['second', 'other/Second', 'second-app']]) {
      await page.getByRole('button', { name: 'Add repository' }).click()
      await page.getByLabel('GitHub repository').fill(repo)
      await page.getByLabel('Stable project ID').fill(project)
      await page.getByRole('combobox', { name: 'GitHub connection' }).click()
      await page.getByRole('option', { name: connection }).click()
      await page.getByRole('combobox', { name: 'Approved test policy' }).click()
      await page.getByRole('option', { name: 'fixture-checks' }).click()
      await page.getByRole('button', { name: 'Verify and register' }).click()
      await expect(page.getByRole('button', { name: new RegExp(repo) })).toBeVisible()
    }
    await expect(page.getByRole('switch', { name: 'Accept jobs' })).toBeDisabled()
    await page.getByRole('button', { name: /fixture\/First/ }).click()
    await page.getByLabel('Allowed dashboard accounts').fill('developer@example.test')
    await page.getByRole('switch', { name: 'Accept jobs' }).click()
    await page.getByRole('button', { name: 'Save access' }).click()
    await expect(page.getByRole('button', { name: /fixture\/First.*Accepting jobs/ })).toBeVisible()
    await goto()
    await expect(page.getByRole('button', { name: /other\/Second.*Worker setup needed/ })).toBeVisible()
    await page.getByRole('button', { name: /fixture\/First/ }).click()
    await expect(page.getByLabel('Allowed dashboard accounts')).toHaveValue('developer@example.test')
    await expect(page.getByRole('switch', { name: 'Accept jobs' })).toBeChecked()
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true)
    await page.screenshot({ path: path.join(ARTIFACTS_DIR, 'screenshots', `factory-${info.project.name}-${colorScheme}.png`), fullPage: true })
  })
}

test('empty registry starts GitHub authorization and registers a repo with a new policy', async ({ page, baseURL }) => {
  const base = '/api/factory/project-registry'
  const state = 'a'.repeat(64)
  let connected = false
  let finished = 0
  await page.route('https://github.com/settings/apps/new?*', async route => {
    expect(route.request().method()).toBe('POST')
    expect(new URL(route.request().url()).searchParams.get('state')).toBe(state)
    const manifest = JSON.parse(new URLSearchParams(route.request().postData()!).get('manifest')!)
    expect(manifest.public).toBe(false)
    await route.fulfill({ status: 303, headers: { location: `${baseURL}${base}/github/return?code=fixture-code-123&state=${state}` } })
  })
  await page.route('**/api/**', async route => {
    const req = route.request(), url = new URL(req.url())
    if (url.pathname === '/api/me') return route.fulfill({ json: { email: 'admin@example.test', must_change_password: false } })
    if (url.pathname === '/api/factory/policies') return route.fulfill({ json: { policies: [] } })
    if (url.pathname === `${base}/github/return`) return route.continue()
    if (url.pathname === `${base}/github/start`) return route.fulfill({ json: { state, manifest: { public: false } } })
    if (url.pathname === `${base}/github/finish`) {
      expect(req.postDataJSON()).toEqual({ state, code: 'fixture-code-123' })
      finished++
      connected = true
      return route.fulfill({ json: { slug: 'factory-test-app' } })
    }
    if (url.pathname === base && req.method() === 'GET') return route.fulfill({ json: { projects: [], connections: connected ? ['routewise-github-app'] : [], test_policies: [], github_app: connected ? 'factory-test-app' : null } })
    if (url.pathname === base && req.method() === 'POST') {
      expect(req.postDataJSON()).toEqual({ project: 'first', repository: 'fixture/First', branch: 'main', connection: 'routewise-github-app', test_policy: '', custom_test_policy: { image: 'a'.repeat(64), checks: ['/usr/bin/npm', 'test'], test_seconds: 300, retry_codes: [] } })
      return route.fulfill({ status: 201, json: { project: 'first', repository: 'fixture/First', branch: 'main', connection: 'routewise-github-app', test_policy: 'a'.repeat(64), revision: 1, enabled: false, worker_configured: false, base_sha: 'a'.repeat(40), accounts: [] } })
    }
    return route.fulfill({ status: 404, json: {} })
  })
  await page.goto('/dashboard#/orchestration')
  await page.getByRole('button', { name: 'Factory policies' }).click()
  await page.getByRole('button', { name: 'Add repository' }).click()
  await expect(page.getByLabel('GitHub repository')).toBeVisible()
  await page.getByRole('button', { name: 'Connect GitHub' }).click()
  await expect(page.getByRole('link', { name: 'Manage repositories on GitHub' })).toHaveAttribute('href', 'https://github.com/apps/factory-test-app/installations/new')
  expect(finished).toBe(1)
  expect(page.url()).not.toContain('code=')
  await page.getByRole('button', { name: 'Add repository' }).click()
  await page.getByLabel('GitHub repository').fill('fixture/First')
  await page.getByLabel('Stable project ID').fill('first')
  await page.getByLabel('Pinned Podman image ID').fill('a'.repeat(64))
  await page.getByLabel('Test command, one argument per line').fill('/usr/bin/npm\ntest')
  await page.getByRole('button', { name: 'Verify and register' }).click()
  await expect(page.getByRole('button', { name: /fixture\/First.*Worker setup needed/ })).toBeVisible()
})
