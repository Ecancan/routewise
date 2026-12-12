import { defineConfig, devices } from '@playwright/test'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { BASE_URL, FIXTURE_HOME, FIXTURE_VAR, PORT, RUN_SERVER_SCRIPT } from './e2e/fixtures/paths'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const ARTIFACTS_DIR = path.resolve(HERE, '..', 'artifacts', 'e2e')

export default defineConfig({
  testDir: './e2e/tests',
  fullyParallel: false,
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  reporter: [['list'], ['html', { outputFolder: path.join(ARTIFACTS_DIR, 'report'), open: 'never' }]],
  outputDir: path.join(ARTIFACTS_DIR, 'test-results'),
  use: {
    baseURL: BASE_URL,
    trace: 'retain-on-failure',
    screenshot: 'off', // tests take their own full-page screenshots explicitly
  },
  webServer: {
    command: `node ${RUN_SERVER_SCRIPT}`,
    url: `${BASE_URL}/health`,
    reuseExistingServer: false,
    timeout: 30_000,
    stdout: 'pipe',
    stderr: 'pipe',
    env: {
      ...process.env,
      HERMES_HOME: FIXTURE_HOME,
      ROUTEWISE_VAR_DIR: FIXTURE_VAR,
      E2E_PORT: String(PORT),
    },
  },
  projects: [
    { name: 'desktop-1440', use: { ...devices['Desktop Chrome'], viewport: { width: 1440, height: 900 } } },
    { name: 'mobile-375', use: { ...devices['Desktop Chrome'], viewport: { width: 375, height: 812 } } },
  ],
})
