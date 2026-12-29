import { defineConfig, devices } from '@playwright/test'
import path from 'node:path'
import { ARTIFACTS_DIR, BASE_URL, EMAIL, INITIAL_PASSWORD, PASSWORD, PORT, RUN_SERVER_SCRIPT } from './e2e/fixtures/paths'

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
    ...(process.env.E2E_BROWSER_CHANNEL && { channel: process.env.E2E_BROWSER_CHANNEL }),
    trace: 'retain-on-failure',
    screenshot: 'off', // tests take their own full-page screenshots explicitly
  },
  webServer: {
    command: `node ${JSON.stringify(RUN_SERVER_SCRIPT)}`,
    url: `${BASE_URL}/health`,
    reuseExistingServer: false,
    gracefulShutdown: { signal: 'SIGTERM', timeout: 5000 },
    timeout: 30_000,
    stdout: 'pipe',
    stderr: 'pipe',
    env: {
      E2E_EMAIL: EMAIL,
      E2E_INITIAL_PASSWORD: INITIAL_PASSWORD,
      E2E_PASSWORD: PASSWORD,
      E2E_PORT: String(PORT),
    },
  },
  projects: [
    { name: 'desktop-1440', use: { ...devices['Desktop Chrome'], viewport: { width: 1440, height: 900 } } },
    { name: 'mobile-375', use: { ...devices['Desktop Chrome'], viewport: { width: 375, height: 812 } } },
  ],
})
