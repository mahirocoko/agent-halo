import { fileURLToPath } from 'node:url'
import { defineConfig } from '@playwright/test'
import demo from '../../playwright.config'

const root = fileURLToPath(new URL('../../apps/desktop/', import.meta.url))
const port = Number(process.env.NATIVE_BASELINE_PORT ?? 47623)
if (!Number.isInteger(port) || port < 1024 || port > 65535 || port === 47621 || port === 47622) {
  throw new Error('Use an unoccupied test port distinct from the bridge and legacy demo ports')
}
const baseURL = `http://127.0.0.1:${port}`

export default defineConfig({
  ...demo,
  testDir: '.',
  testMatch: '**/*.spec.ts',
  outputDir: 'test-results/playwright',
  workers: 1,
  preserveOutput: 'never',
  use: {
    ...demo.use,
    baseURL,
    viewport: { width: 1100, height: 800 },
    locale: 'en-US',
    timezoneId: 'UTC',
    reducedMotion: 'reduce',
    serviceWorkers: 'block',
  },
  webServer: {
    ...demo.webServer,
    cwd: root,
    command: `node node_modules/vite/bin/vite.js --port ${port}`,
    url: baseURL,
    reuseExistingServer: false,
    gracefulShutdown: { signal: 'SIGTERM', timeout: 1000 },
  },
})
