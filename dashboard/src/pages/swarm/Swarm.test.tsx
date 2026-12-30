import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, test, vi } from 'vitest'
import type { Swarm } from '@/api/swarm'
import { SessionContext } from '@/state/session-context'
import { SwarmPage } from '../SwarmPage'

const saved: Swarm = {
  catalog: {}, profiles: {}, clients: {}, scheduler: {}, orchestrations: {},
  agents: {
    planner: { role: 'orchestrator', model: 'auto', rules: [{ version: 1, content: 'Plan the work' }] },
    reviewer: { role: 'reviewer', model: 'fixture/review', rules: [{ version: 1, content: 'Review the plan' }] },
  },
}

function openSwarm() {
  const fetch = vi.fn(async (url: string) => Response.json(url.endsWith('/options')
    ? { administrator: true, models: ['fixture/review'] } : saved))
  vi.stubGlobal('fetch', fetch)
  const user = userEvent.setup()
  render(<SessionContext.Provider value={{ status: 'signed_in', generation: 0, user: { email: 'fixture@example.test', must_change_password: false, created_at: 1, password_changed_at: 2 }, signIn: vi.fn(), signOut: vi.fn(), setUser: vi.fn(), expire: vi.fn() }}><SwarmPage /></SessionContext.Provider>)
  const choose = async (name: string) => user.click(await screen.findByRole('button', { name }))
  return { user, choose, fetch }
}

afterEach(() => vi.unstubAllGlobals())

test('opens the saved orchestration editor from Workflows', async () => {
  const { choose } = openSwarm()
  await choose('Workflows')
  expect(screen.getByRole('button', { name: 'Workflows', pressed: true })).toBeVisible()
  expect(screen.getByText('Orchestration definitions')).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Orchestrations' })).not.toBeInTheDocument()
})

test('keeps the catalog draft when switching sections without saving', async () => {
  const { user, choose, fetch } = openSwarm()
  await user.click(await screen.findByText('Visibility lists'))
  const toggle = screen.getByRole('checkbox', { name: /Use explicit allowlist/ })
  await user.click(toggle)
  await user.type(screen.getByRole('textbox', { name: /Allowed model IDs/ }), 'fixture/draft')
  await choose('Agents')
  await choose('Models')
  expect(screen.getByRole('textbox', { name: /Allowed model IDs/ })).toHaveValue('fixture/draft')
  expect(fetch.mock.calls.map(([url]) => url)).toEqual(['/api/swarm', '/api/swarm/options'])
})

test('keeps separate agent drafts when switching records', async () => {
  const { user, choose } = openSwarm()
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
  const { user, choose, fetch } = openSwarm()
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
