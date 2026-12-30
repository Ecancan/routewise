import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { SessionProvider } from '@/state/session'
import { LoginPage } from './LoginPage'

function mockFetch(handler: (url: string, init?: RequestInit) => { status: number; body: unknown }) {
  const fn = vi.fn(async (url: string, init?: RequestInit) => {
    const { status, body } = handler(url, init)
    return { ok: status < 400, status, json: async () => body }
  })
  vi.stubGlobal('fetch', fn)
  return fn
}

describe('LoginPage', () => {
  afterEach(() => vi.unstubAllGlobals())

  it('signs in with e-mail and password', async () => {
    const fetchMock = mockFetch((url) =>
      url === '/api/me'
        ? { status: 401, body: { error: { message: 'Sign in to continue' } } }
        : { status: 200, body: { email: 'ops@example.com', must_change_password: true } },
    )
    render(
      <SessionProvider>
        <LoginPage stats={null} next="routing" />
      </SessionProvider>,
    )
    expect(screen.queryByText(/token/i)).not.toBeInTheDocument()
    await userEvent.type(screen.getByLabelText('E-mail'), 'ops@example.com')
    await userEvent.type(screen.getByLabelText('Password'), 'routewise')
    await userEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    const call = fetchMock.mock.calls.find(([url]) => url === '/api/session')
    expect(JSON.parse(String(call?.[1]?.body))).toEqual({ email: 'ops@example.com', password: 'routewise' })
  })

  it('shows the server error and clears the password', async () => {
    mockFetch((url) =>
      url === '/api/me'
        ? { status: 401, body: {} }
        : { status: 401, body: { error: { message: 'E-mail or password is incorrect' } } },
    )
    render(
      <SessionProvider>
        <LoginPage stats={null} next="overview" />
      </SessionProvider>,
    )
    await userEvent.type(screen.getByLabelText('E-mail'), 'ops@example.com')
    await userEvent.type(screen.getByLabelText('Password'), 'wrong-one')
    await userEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('E-mail or password is incorrect')
    expect(screen.getByLabelText('Password')).toHaveValue('')
  })
})
