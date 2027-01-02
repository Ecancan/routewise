import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, test, vi } from 'vitest'
import type { Orchestration } from '@/api/orchestration'
import { SessionContext } from '@/state/session-context'
import { OrchestrationPage } from '../OrchestrationPage'

const saved: Orchestration = {
  catalog: {}, profiles: {}, clients: {}, scheduler: {}, workflows: {},
  agents: {
    planner: { role: 'orchestrator', model: 'auto', rules: [{ version: 1, content: 'Plan the work' }] },
    reviewer: { role: 'reviewer', model: 'fixture/review', rules: [{ version: 1, content: 'Review the plan' }] },
  },
}

function openOrchestration(factory?: (url: string, init: RequestInit) => Response | Promise<Response>) {
  const fetch = vi.fn(async (url: string, init: RequestInit) => url === '/api/factory/project-registry'
    ? Response.json({ projects: [], connections: [], test_policies: [] })
    : url.startsWith('/api/factory/') && factory ? factory(url, init) : Response.json(url.endsWith('/options')
    ? { administrator: true, models: ['fixture/review'] } : saved))
  vi.stubGlobal('fetch', fetch)
  const user = userEvent.setup()
  render(<SessionContext.Provider value={{ status: 'signed_in', generation: 0, user: { email: 'fixture@example.test', must_change_password: false, created_at: 1, password_changed_at: 2 }, signIn: vi.fn(), signOut: vi.fn(), setUser: vi.fn(), expire: vi.fn() }}><OrchestrationPage /></SessionContext.Provider>)
  const choose = async (name: string) => user.click(await screen.findByRole('button', { name }))
  return { user, choose, fetch }
}

afterEach(() => vi.unstubAllGlobals())

test('opens the saved orchestration editor from Workflows', async () => {
  const { choose } = openOrchestration()
  await choose('Workflows')
  expect(screen.getByRole('button', { name: 'Workflows', pressed: true })).toBeVisible()
  expect(screen.getByText('Workflow definitions')).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Orchestrations' })).not.toBeInTheDocument()
})

test('keeps separate agent drafts when switching records', async () => {
  const { user, choose } = openOrchestration()
  await choose('Agents')
  await choose('planner')
  const rule = () => screen.getByRole('textbox', { name: /^Rule text/ })
  await user.clear(rule())
  await user.type(rule(), 'Unsaved planning rule')
  await choose('reviewer')
  expect(rule()).toHaveValue('Review the plan')
  await choose('planner')
  expect(rule()).toHaveValue('Unsaved planning rule')
})

test('loads a historical rule as a draft without writing it', async () => {
  const { user, choose, fetch } = openOrchestration()
  await choose('Agents')
  await choose('planner')
  await user.click(screen.getByText('Rule history · 1 version'))
  await user.click(screen.getByText('Version 1 · Current'))
  const rule = screen.getByRole('textbox', { name: 'Rule text' })
  await user.clear(rule)
  await choose('Use version 1 as draft')
  expect(rule).toHaveValue('Plan the work')
  expect(fetch).toHaveBeenCalledTimes(2)
})

test('saves the exact project policy and reverses the mode after reopening', async () => {
  let entry = { project: 'example/project', merge_mode: 'manual', required_checks: [] as string[], revision: 0 }
  const put = vi.fn((url: string, init: RequestInit) => {
    expect(url).toBe('/api/factory/policies/example%2Fproject')
    expect(init.credentials).toBe('same-origin')
    const draft = JSON.parse(String(init.body))
    expect(draft.revision).toBe(entry.revision)
    entry = { project: entry.project, ...draft, revision: entry.revision + 1 }
    return Response.json(entry)
  })
  const { user, choose } = openOrchestration((url, init) => init.method === 'PUT'
    ? put(url, init) : Response.json({ policies: [entry] }))
  await choose('Factory policies')
  const auto = () => screen.findByRole('radio', { name: 'After tests and required checks' })
  await user.click(await auto())
  expect(screen.getByRole('button', { name: 'Save policy' })).toBeDisabled()
  await user.type(screen.getByRole('textbox', { name: 'Required GitHub checks' }), 'CI / test\nCI / lint')
  await choose('Save policy')
  expect(await screen.findByText('1', { selector: 'dd' })).toBeVisible()
  expect(entry).toEqual({ project: 'example/project', merge_mode: 'after_tests', required_checks: ['CI / test', 'CI / lint'], revision: 1 })
  await choose('Agents')
  await choose('Factory policies')
  expect(await auto()).toBeChecked()
  await user.click(screen.getByRole('radio', { name: 'Manual' }))
  await choose('Save policy')
  expect(await screen.findByText('2', { selector: 'dd' })).toBeVisible()
  expect(entry.merge_mode).toBe('manual')
  expect(put).toHaveBeenCalledTimes(2)
})

test('saves and reloads the ordered edit allowlist', async () => {
  const target = { adapter: 'free-v1', model: 'fixture/model', billing: 'free', roles: ['edit'] }
  let entry = { project: 'example', merge_mode: 'manual', required_checks: [], revision: 0,
    roles: { plan: [], edit: ['primary', 'reserve'], fix: [], review: [] }, max_target_attempts: 2,
    role_targets: { primary: target, reserve: target } }
  const { choose } = openOrchestration((_url, init) => {
    if (init.method !== 'PUT') return Response.json({ policies: [entry] })
    const draft = JSON.parse(String(init.body))
    expect(draft.role_targets).toBeUndefined()
    expect(draft.revision).toBe(0)
    entry = { ...entry, ...draft, revision: 1 }
    return Response.json(entry)
  })
  await choose('Factory policies')
  await choose('Move reserve up for Edit')
  await choose('Save policy')
  expect(await screen.findByText('1', { selector: 'dd' })).toBeVisible()
  expect(entry.roles.edit).toEqual(['reserve', 'primary'])
  await choose('Agents')
  await choose('Factory policies')
  expect(await screen.findByRole('button', { name: 'Move reserve up for Edit' })).toBeDisabled()
})

test.each([401, 403])('denies policy writes for HTTP %s and drops the editor', async (status) => {
  const { user, choose } = openOrchestration((_url, init) => init.method === 'PUT'
    ? Response.json({ error: { message: 'private server detail' } }, { status })
    : Response.json({ policies: [{ project: 'example', merge_mode: 'manual', required_checks: ['CI'], revision: 0 }] }))
  await choose('Factory policies')
  await user.click(await screen.findByRole('radio', { name: 'After tests and required checks' }))
  await choose('Save policy')
  expect(await screen.findByRole('alert')).toHaveTextContent('administrator')
  expect(screen.queryByRole('form')).not.toBeInTheDocument()
  expect(screen.queryByText('private server detail')).not.toBeInTheDocument()
})

test('does not promote an invalid success response into a saved revision', async () => {
  const { user, choose } = openOrchestration((_url, init) => init.method === 'PUT'
    ? Response.json({ project: 'other', merge_mode: 'after_tests', required_checks: ['CI'], revision: 1 })
    : Response.json({ policies: [{ project: 'example', merge_mode: 'manual', required_checks: ['CI'], revision: 0 }] }))
  await choose('Factory policies')
  await user.click(await screen.findByRole('radio', { name: 'After tests and required checks' }))
  await choose('Save policy')
  expect(await screen.findByRole('alert')).toHaveTextContent('Could not confirm the save')
  expect(screen.getByText('0', { selector: 'dd' })).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Save policy' })).not.toBeInTheDocument()
  expect(screen.getByRole('button', { name: 'Reload policies' })).toBeEnabled()
})
