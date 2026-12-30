import { setTimeout as sleep } from 'node:timers/promises'

// Shared synthetic account for localhost smoke fixtures. Never inherits host credentials.
export const dashboardEnv = {
  ROUTEWISE_DASHBOARD_EMAIL: 'smoke@example.test',
  ROUTEWISE_DASHBOARD_PASSWORD: 'smoke-initial-fixture-password',
}

export async function waitForRoutewise(child, origin) {
  let stderr = ''
  child.stderr?.on('data', data => { stderr = (stderr + data).slice(-4096) })
  let spawnError
  child.once('error', error => { spawnError = error })
  const deadline = performance.now() + 10_000
  while (performance.now() < deadline) {
    if (spawnError || child.exitCode !== null || child.signalCode !== null) break
    try {
      const response = await fetch(origin + '/health', {
        headers: { connection: 'close' }, signal: AbortSignal.timeout(500),
      })
      if ((await response.json()).status === 'ok' && response.ok && child.exitCode === null) return
    } catch { /* poll only readiness, never inference */ }
    await sleep(30)
  }
  throw new Error(`Routewise not ready at ${origin}: ${spawnError ?? child.exitCode ?? child.signalCode ?? 'timeout'}\n${stderr}`)
}

export async function dashboardSession(origin) {
  async function post(path, body, cookie) {
    const response = await fetch(origin + path, {
      method: 'POST', headers: { origin, 'content-type': 'application/json', ...(cookie && { cookie }) },
      body: JSON.stringify(body),
    })
    if (!response.ok) throw new Error(`fixture ${path}: ${response.status}`)
    return response
  }
  const password = dashboardEnv.ROUTEWISE_DASHBOARD_PASSWORD
  const session = await post('/api/session', { email: dashboardEnv.ROUTEWISE_DASHBOARD_EMAIL, password })
  const cookie = session.headers.get('set-cookie').split(';')[0]
  await post('/api/account/password', { current_password: password, new_password: 'smoke-ready-fixture-password' }, cookie)
  return { cookie }
}

export async function managedKey(origin, session, permissions = {}) {
  const response = await fetch(origin + '/api/clients', {
    method: 'POST', headers: { ...session, origin, 'content-type': 'application/json' },
    body: JSON.stringify({ action: 'create', scope: 'shared', label: 'Smoke', models: null, ...permissions }),
  })
  if (!response.ok) throw new Error(`fixture key: ${response.status}`)
  return (await response.json()).token
}
