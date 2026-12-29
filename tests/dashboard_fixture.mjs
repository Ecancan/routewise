// Shared synthetic account for localhost smoke fixtures. Never inherits host credentials.
export const dashboardEnv = {
  ROUTEWISE_DASHBOARD_EMAIL: 'smoke@example.test',
  ROUTEWISE_DASHBOARD_PASSWORD: 'smoke-initial-fixture-password',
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
