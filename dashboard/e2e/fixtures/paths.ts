import path from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = path.dirname(fileURLToPath(import.meta.url))

export const PORT = Number(process.env.E2E_PORT ?? 18867)
export const BASE_URL = `http://127.0.0.1:${PORT}`
export const MOCK_URL = `http://127.0.0.1:${PORT + 2}`
export const ARTIFACTS_DIR = path.resolve(HERE, '..', '..', '..', process.env.E2E_ARTIFACTS_DIR ?? 'artifacts/e2e')
export const EMAIL = 'admin@routewise.local'
export const INITIAL_PASSWORD = 'routewise'
export const PASSWORD = 'isolated-e2e-password'
export const RUN_SERVER_SCRIPT = path.join(HERE, 'run_server.mjs')
