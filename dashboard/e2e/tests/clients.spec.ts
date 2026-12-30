import { expect, test } from '@playwright/test'

// This spec exercises the UI/API contract, not server-side auth or client setup.
test('protected Clients navigation and token lifecycle survive a reload', async ({ page }, testInfo) => {
  const pageErrors: string[] = []
  page.on('pageerror', error => pageErrors.push(error.message))

  let signedIn = false
  let exists = false
  let revoked = false
  let models: string[] = []
  let agents: string[] = []
  let workflows: string[] = []
  let shared = false
  let writes = 0
  let reads = 0
  let failRead = false
  const user = { email: 'operator@example.test', must_change_password: false }
  const model = 'fixture/provider/model'
  await page.route(/^https?:\/\/[^/]+\/api\//, async route => {
    const path = new URL(route.request().url()).pathname
    const json = (body: unknown, status = 200) => route.fulfill({ json: body, status })
    if (path === '/api/session') {
      signedIn = true
      return json(user)
    }
    if (path === '/api/me') return json(signedIn ? user : {}, signedIn ? 200 : 401)
    if (path === '/api/stats') return json({}, 503)
    if (path !== '/api/clients') return json({})
    if (!signedIn) return json({}, 401)
    if (route.request().method() === 'GET') {
      reads++
      if (failRead) { failRead = false; return json({}, 503) }
      const clients = []
      if (exists) clients.push({ id: 'fixture', kind: 'zed', label: 'My Zed', models, revoked, scope: 'client', agents, workflows, requests: 42, tokens: null, last_used: '2026-12-30T12:00:00Z' })
      if (shared) clients.push({ id: 'generated-id', kind: 'zed', label: 'Shared test', models: [], revoked: false, scope: 'shared', agents: [], workflows: [], requests: 0, tokens: 0, last_used: null })
      return json({ models: ['auto', model], agents: ['reviewer'], workflows: ['audit'], clients })
    }
    const body = route.request().postDataJSON()
    if (body.action === 'test') {
      expect(body).toEqual({ action: 'test', id: 'fixture' })
      return json({ ok: true, models })
    }
    writes++
    if (body.action === 'create') {
      if (body.scope === 'shared') {
        expect(body).toEqual({ action: 'create', kind: 'zed', scope: 'shared', label: 'Shared test', models: [], agents: [], workflows: [] })
        shared = true
        return json({ ok: true, token: 'fixture-value-shared' })
      }
      expect(body).toEqual({ action: 'create', kind: 'zed', scope: 'client', id: 'fixture', label: 'My Zed', models: [], agents: [], workflows: [] })
      exists = true
      return json({ ok: true, token: 'fixture-value-created' })
    }
    expect(body.id).toBe('fixture')
    if (body.action === 'update') {
      expect(body).toEqual({ action: 'update', id: 'fixture', models: [model], agents: ['reviewer'], workflows: ['audit'] })
      models = body.models; agents = body.agents; workflows = body.workflows; failRead = true
    }
    if (body.action === 'rotate') return json({ ok: true, token: 'fixture-value-rotated' })
    if (body.action === 'revoke') revoked = true
    return json({ ok: true })
  })
  const dashboard = process.env.E2E_SOURCE_ONLY === '1' ? '/dashboard/' : '/dashboard'
  await page.goto(`${dashboard}#/overview`)
  await expect(page.getByRole('heading', { name: 'Overview', exact: true }), JSON.stringify(pageErrors)).toBeVisible()
  if (testInfo.project.name.includes('mobile')) await page.getByRole('button', { name: 'Toggle Sidebar' }).click()
  await page.getByRole('link', { name: 'API Keys, sign-in required' }).click()
  await expect(page.getByText('Sign in to continue to API Keys')).toBeVisible()
  await page.goto(`${dashboard}#/clients`)
  await expect(page).toHaveURL(/#\/api-keys$/)
  await expect(page.getByText('Sign in to continue to API Keys')).toBeVisible()
  expect(reads).toBe(0)
  await page.getByLabel('E-mail').fill(user.email)
  await page.getByLabel('Password').fill('fixture-only')
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect(page.getByRole('heading', { name: 'API Keys' })).toBeVisible()
  const target = page.getByLabel('Client type')
  await expect(target.locator('option')).toHaveCount(8)
  for (const kind of ['openidea', 'zed', 'jetbrains', 'vscode', 'hermes', 'opencode', 'acp', 'openai']) {
    await target.selectOption(kind)
    if (kind === 'vscode') await expect(page.getByText(/Cline/)).toBeVisible()
    if (kind === 'hermes') await expect(page.getByText(/model-alias.yaml/)).toBeVisible()
    const local = new URL(page.url()).origin
    const apply = page.locator('pre code').filter({ hasText: `--client ${kind} --url '${local}' --apply` })
    await expect(apply).toContainText(`${local}/install-client.sh`)
    await expect(apply).not.toContainText('integrations/')
  }
  await page.getByLabel('Proxy origin').fill('http://localhost:9876')
  await expect(page.locator('pre code').filter({ hasText: '--apply' })).toContainText('http://127.0.0.1:9876/install-client.sh')
  await target.selectOption('zed')
  await page.getByLabel('Remote HTTPS', { exact: true }).check()
  await page.getByLabel('Proxy origin').fill('https://router.example.test/unsafe')
  await expect(page.getByText('Enter an HTTPS origin without a path, credentials, query or fragment.')).toBeVisible()
  await page.getByLabel('Proxy origin').fill('https://router.example.test')
  const probe = page.locator('pre code').filter({ hasText: "--client zed --url 'https://router.example.test' --test" })
  await expect(probe).toContainText('https://router.example.test/install-client.sh')
  await expect(page.getByText('ROUTEWISE_TOKEN_FILE', { exact: true })).toBeVisible()
  await page.getByRole('button', { name: 'Create API Key' }).click()
  await page.getByLabel('Key scope').selectOption('client')
  await page.getByLabel('Client ID').fill('fixture')
  await page.getByLabel('Client Name').fill('My Zed')
  await page.getByRole('dialog').getByRole('button', { name: 'Create API Key' }).click()
  let dialog = page.getByRole('dialog')
  await expect(dialog.getByText('fixture-value-created')).toBeVisible()
  await expect(page.locator('pre').filter({ hasText: 'fixture-value-created' })).toHaveCount(0)
  await expect(dialog.getByRole('button', { name: 'Copy key' })).toBeEnabled()
  await dialog.getByRole('button', { name: 'Done' }).click()
  await expect(page.getByText('fixture-value-created')).toHaveCount(0)
  await expect(page.getByText('42', { exact: true })).toBeVisible()
  await expect(page.getByText('Unknown', { exact: true })).toBeVisible()
  await expect(page.getByText('2026-12-30T12:00:00Z', { exact: true })).toBeVisible()
  await page.getByRole('button', { name: 'Edit permissions' }).click()
  dialog = page.getByRole('dialog')
  await dialog.getByLabel('Model access').selectOption('selected')
  await dialog.getByRole('checkbox', { name: model }).check()
  await dialog.getByRole('checkbox', { name: 'reviewer' }).check()
  await dialog.getByRole('checkbox', { name: 'audit' }).check()
  await dialog.getByRole('button', { name: 'Save permissions' }).click()
  await expect(page.getByText('The change was saved, but the client list could not be refreshed.')).toBeVisible()
  expect(writes).toBe(2)
  await page.getByRole('button', { name: 'Retry loading clients' }).click()
  await expect(page.getByRole('button', { name: 'Preview model access' })).toBeEnabled()
  expect(writes).toBe(2)
  await page.reload()
  await page.getByRole('button', { name: 'Preview model access' }).click()
  dialog = page.getByRole('dialog')
  await expect(dialog.getByText(model)).toBeVisible()
  await expect(dialog.getByText(/does not test the client device/i)).toBeVisible()
  await dialog.getByRole('button', { name: 'Done' }).click()
  await page.getByRole('button', { name: 'Regenerate' }).click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Regenerate' }).click()
  await expect(page.getByRole('dialog').getByText('fixture-value-rotated')).toBeVisible()
  await page.getByRole('dialog').getByRole('button', { name: 'Done' }).click()
  await page.getByRole('button', { name: 'Revoke' }).click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Revoke' }).click()
  await expect(page.getByText('Revoked', { exact: true })).toBeVisible()
  await target.selectOption('zed')
  await page.getByRole('button', { name: 'Create API Key' }).click()
  dialog = page.getByRole('dialog')
  await expect(dialog.getByLabel('Key scope')).toHaveValue('shared')
  await expect(dialog.getByLabel('Client ID')).toHaveCount(0)
  await dialog.getByLabel('Key name').fill('Shared test')
  await dialog.getByRole('button', { name: 'Create API Key' }).click()
  await expect(page.getByRole('dialog').getByText('fixture-value-shared')).toBeVisible()
  await page.getByRole('dialog').getByRole('button', { name: 'Done' }).click()
  await expect(page.getByText('generated-id', { exact: true })).toBeVisible()
  expect(writes).toBe(5)
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(page.viewportSize()!.width)
  signedIn = false
  await page.reload()
  await expect(page.getByText('Sign in to continue to API Keys')).toBeVisible()
  await expect(page.getByText('My Zed')).toHaveCount(0)
  expect(pageErrors).toEqual([])
})
