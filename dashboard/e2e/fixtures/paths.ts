import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = path.dirname(fileURLToPath(import.meta.url))

// Isolated per-run fixture directories: never the user's real ~/.hermes or
// var/. Deliberately NOT under the OS temp dir -- this host prunes/clears
// unrecognized entries there almost immediately, which would delete the
// ledger out from under the running server mid-test. The Hermes scratch dir
// is the sanctioned, stable location for exactly this kind of throwaway state.
const SCRATCH_ROOT = path.join(os.homedir(), '.hermes', 'cache', 'scratch')
export const PORT = 18867
export const FIXTURE_HOME = path.join(SCRATCH_ROOT, 'routewise-e2e-home')
export const FIXTURE_VAR = path.join(SCRATCH_ROOT, 'routewise-e2e-var')
export const BASE_URL = `http://127.0.0.1:${PORT}`
export const TOKEN_FILE = path.join(FIXTURE_HOME, 'routewise-token')
export const RUN_SERVER_SCRIPT = path.join(HERE, 'run_server.mjs')
