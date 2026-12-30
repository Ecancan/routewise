import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { SessionProvider } from '@/state/session'
import { useSession } from '@/state/session-context'
import { notifySaved, notifySaveError } from '@/lib/save-feedback'
import { OrchestrationPage } from './OrchestrationPage'

vi.mock('@/lib/save-feedback', () => ({ notifySaved: vi.fn(), notifySaveError: vi.fn() }))

const snapshot = (deny: string[]) => ({ catalog: { deny }, profiles: {}, agents: {}, workflows: {}, clients: {}, scheduler: {} })
const reply = (status: number, body: unknown = {}) => ({ ok: status < 400, status, json: async () => body })
type Response = ReturnType<typeof reply>

function mockFetch(next: (method: string, signal?: AbortSignal | null) => Response | Promise<Response>) {
  let reads = 0
  const fetchMock = vi.fn((url: string, init?: RequestInit) => {
    switch (url) {
      case '/api/me': return reply(200, { email: 'orchestration@example.test' })
      case '/api/orchestration/options': return reply(200, { models: [], administrator: true })
      case '/api/orchestration': return ++reads === 1 ? reply(200, snapshot(['old/model'])) : next('GET', init?.signal)
      case '/api/orchestration/catalog': return next(init?.method ?? '', init?.signal)
      default: throw new Error(`Unexpected fetch: ${url}`)
    }
  })
  vi.stubGlobal('fetch', fetchMock)
  return () => fetchMock.mock.calls.filter(([url]) => url.startsWith('/api/orchestration')).map(([url, init]) => `${init?.method} ${url}`)
}

function RoutedPage() {
  const { status } = useSession()
  return status === 'signed_in' ? <OrchestrationPage /> : <p>{status}</p>
}

async function start() {
  const page = render(<SessionProvider><RoutedPage /></SessionProvider>)
  expect(await screen.findByLabelText('Denied model IDs')).toHaveValue('old/model')
  return page
}

function write(method: string) {
  if (method === 'DELETE') {
    fireEvent.click(screen.getByRole('button', { name: 'Reset catalog' }))
    fireEvent.click(screen.getByRole('button', { name: 'Confirm reset catalog' }))
  } else {
    fireEvent.change(screen.getByLabelText('Denied model IDs'), { target: { value: 'sent/model' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save catalog' }))
  }
}

const reads = ['GET /api/orchestration', 'GET /api/orchestration/options']
afterEach(() => { vi.unstubAllGlobals(); vi.clearAllMocks() })

describe.each(['PUT', 'DELETE'])('Orchestration %s', method => {
  it('acknowledges one write and retries only reads until fresh data arrives', async () => {
    let attempts = 0
    const requests = mockFetch(verb => verb !== 'GET' ? reply(200) : ++attempts < 3 ? reply(500) : reply(200, snapshot(['fresh/model'])))
    await start()
    write(method)

    expect(await screen.findByRole('alert')).toHaveTextContent(/could not refresh.*500/i)
    expect(screen.queryByRole('button', { name: 'Save catalog' })).not.toBeInTheDocument()
    expect(notifySaved).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole('button', { name: 'Reset catalog' })).not.toBeInTheDocument()
    expect(requests()).toEqual([...reads, `${method} /api/orchestration/catalog`, ...reads])

    fireEvent.click(screen.getByRole('button', { name: 'Reload Orchestration' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not refresh.*500/i)
    expect(screen.queryByLabelText('Denied model IDs')).not.toBeInTheDocument()
    expect(notifySaved).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByRole('button', { name: 'Reload Orchestration' }))

    expect(await screen.findByLabelText('Denied model IDs')).toHaveValue('fresh/model')
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(notifySaved).toHaveBeenCalledTimes(1)
    expect(notifySaveError).not.toHaveBeenCalled()
    expect(screen.getByRole('button', { name: 'Save catalog' })).toBeEnabled()
    expect(requests()).toEqual([...reads, `${method} /api/orchestration/catalog`, ...reads, ...reads, ...reads])
  })

  it('reports a rejected write once without refreshing or discarding the editor', async () => {
    const requests = mockFetch(() => reply(400))
    await start()
    write(method)
    await waitFor(() => expect(notifySaveError).toHaveBeenCalledTimes(1))
    expect(notifySaved).not.toHaveBeenCalled()
    expect(screen.getByLabelText('Denied model IDs')).toHaveValue(method === 'PUT' ? 'sent/model' : 'old/model')
    expect(requests()).toEqual([...reads, `${method} /api/orchestration/catalog`])
  })

  it.each(['write', 'refresh', 'retry'])('expires the session on %s 401 without replaying the write', async stage => {
    let attempts = 0
    const requests = mockFetch(verb => verb !== 'GET' ? reply(stage === 'write' ? 401 : 200) : reply(stage === 'retry' && ++attempts === 1 ? 500 : 401))
    await start()
    write(method)
    if (stage === 'retry') fireEvent.click(await screen.findByRole('button', { name: 'Reload Orchestration' }))
    expect(await screen.findByText('signed_out')).toBeInTheDocument()
    expect(notifySaved).toHaveBeenCalledTimes(stage === 'write' ? 0 : 1)
    expect(notifySaveError).toHaveBeenCalledTimes(stage === 'write' ? 1 : 0)
    expect(screen.queryByRole('button', { name: 'Reload Orchestration' })).not.toBeInTheDocument()
    expect(requests()).toEqual([...reads, `${method} /api/orchestration/catalog`, ...(stage === 'write' ? [] : reads), ...(stage === 'retry' ? reads : [])])
  })

  it.each(['write', 'refresh'])('aborts a pending %s on leaving, ignoring its late response', async stage => {
    let signal: AbortSignal | null | undefined
    let resolve!: (response: Response) => void
    const pending = new Promise<Response>(done => { resolve = done })
    const requests = mockFetch((verb, requestSignal) => {
      if (stage === 'refresh' && verb !== 'GET') return reply(200)
      signal = requestSignal
      return pending
    })
    const page = await start()
    write(method)
    await waitFor(() => expect(signal?.aborted).toBe(false))
    // Leave the page, keeping its authenticated provider mounted.
    page.rerender(<SessionProvider><RoutedPagePlaceholder /></SessionProvider>)
    expect(signal?.aborted).toBe(true)
    await act(async () => { resolve(stage === 'write' ? reply(200) : reply(401)); await pending })
    expect(screen.getByText('signed_in')).toBeInTheDocument()
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
    expect(notifySaved).toHaveBeenCalledTimes(stage === 'write' ? 0 : 1)
    expect(notifySaveError).not.toHaveBeenCalled()
    expect(requests()).toEqual([...reads, `${method} /api/orchestration/catalog`, ...(stage === 'refresh' ? reads : [])])
  })
})

function RoutedPagePlaceholder() {
  return <p>{useSession().status}</p>
}
