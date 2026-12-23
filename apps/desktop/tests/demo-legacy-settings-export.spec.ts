import { expect, test } from '@playwright/test'

const exportFolder =
  '/synthetic/Application Support/com.mahirocoko.agent-halo/migration-exports/agent-halo-legacy-settings-100-1-0'
const exportPath = `${exportFolder}/settings.json`
const invalidValue = '{"private":"synthetic-malformed-setting"}'
const recoverableValue = 'synthetic-recoverable-setting'
const excludedValue = '{"private":"synthetic-excluded-setting"}'
const privateNativeError = 'synthetic-private-native-error'

interface IExportDemoWindow extends Window {
  __legacyExportRequests: string[]
  __finishLegacyExport?: () => void
  __TAURI_INTERNALS__?: unknown
}

test('browser Setup has no native export action', async ({ page }) => {
  await page.goto('/?demo=1&demoScenario=idle')
  await page.getByRole('button', { name: 'Setup' }).click()
  await expect(page.getByRole('tabpanel', { name: 'Connection' })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Export settings' })).toHaveCount(0)
})

test('explicit export survives leaving Setup and distinguishes recovered and omitted settings', async ({ page }) => {
  await page.addInitScript(
    ({ exportPath }) => {
      const demo = window as unknown as IExportDemoWindow
      demo.__legacyExportRequests = []
      demo.__TAURI_INTERNALS__ = {
        invoke: async (command: string, args?: { json: string }) => {
          if (command === 'notch_metrics') return [184, 36]
          if (command === 'save_legacy_settings_export' && args) {
            demo.__legacyExportRequests.push(args.json)
            await new Promise<void>((resolve) => {
              demo.__finishLegacyExport = resolve
            })
            return {
              path: exportPath,
              nativeIssues: [
                { filename: 'display-preference.json', kind: 'unrecognized-fields' },
                { filename: 'pet-window-state.json', kind: 'unsafe-source' },
                { filename: 'battery-sleep-preference.json', kind: 'invalid' },
              ],
            }
          }
          return null
        },
      }
    },
    { exportPath },
  )

  await page.goto('/?demo=1&demoScenario=idle')
  await page.getByRole('button', { name: 'Setup' }).click()
  const exportButton = page.getByRole('button', { name: 'Export settings' })
  await expect(exportButton).toBeVisible()
  expect(await page.evaluate(() => (window as unknown as IExportDemoWindow).__legacyExportRequests)).toEqual([])

  const stored = {
    'agent-halo.pet': 'haloform',
    'agent-halo.usage-settings': invalidValue,
    'agent-halo.system-keep-awake-mode': recoverableValue,
    'agent-halo.session-events': excludedValue,
  }
  await page.evaluate((values) => {
    for (const [key, value] of Object.entries(values)) localStorage.setItem(key, value)
  }, stored)

  await exportButton.click()
  await expect(page.getByRole('button', { name: 'Exporting…' })).toBeDisabled()
  await expect
    .poll(() => page.evaluate(() => (window as unknown as IExportDemoWindow).__legacyExportRequests.length))
    .toBe(1)
  const backToSessions = page.getByRole('button', { name: 'Back to sessions', exact: true })
  await backToSessions.click()
  await expect(page.getByTestId('settings-board')).toHaveCount(0)
  await page.getByRole('button', { name: 'Setup' }).click()
  await expect(page.getByRole('button', { name: 'Exporting…' })).toBeDisabled()
  await expect(exportButton).toHaveCount(0)

  await backToSessions.click()
  await expect(page.getByTestId('settings-board')).toHaveCount(0)
  await page.evaluate(() => (window as unknown as IExportDemoWindow).__finishLegacyExport?.())
  await page.getByRole('button', { name: 'Setup' }).click()

  await expect(page.getByText('Export saved with settings to review.')).toBeVisible()
  await expect(page.getByText(exportFolder, { exact: true })).toBeVisible()
  await expect(page.getByText('Choose this folder in the native app.')).toBeVisible()
  await expect(page.getByText(exportPath, { exact: true })).toHaveCount(0)
  await page.getByText('Settings to review (5)').click()
  await expect(page.getByText('usage-settings · Omitted · Invalid format')).toBeVisible()
  await expect(page.getByText('system-keep-awake-mode · Recovered · Invalid format')).toBeVisible()
  await expect(page.getByText('display-preference.json · Sanitized · Unrecognized fields removed')).toBeVisible()
  await expect(page.getByText('pet-window-state.json · Omitted · Unsafe source')).toBeVisible()
  await expect(page.getByText('battery-sleep-preference.json · Omitted · Invalid format')).toBeVisible()
  await expect(page.getByText(/synthetic-(malformed|excluded|recoverable)-setting/)).toHaveCount(0)
  const result = await page.evaluate(
    (keys) => ({
      requests: (window as unknown as IExportDemoWindow).__legacyExportRequests,
      values: Object.fromEntries(keys.map((key) => [key, localStorage.getItem(key)])),
    }),
    Object.keys(stored),
  )
  expect(result.values).toEqual(stored)
  const [json] = result.requests
  expect(result.requests).toHaveLength(1)
  expect(JSON.parse(json)).toEqual({
    schemaVersion: 1,
    values: expect.objectContaining({ 'agent-halo.pet': 'haloform', 'agent-halo.system-keep-awake-mode': 'off' }),
  })
  expect(JSON.parse(json).values).not.toHaveProperty(['agent-halo.usage-settings'])
  expect(JSON.parse(json).values).not.toHaveProperty(['agent-halo.session-events'])
  expect(json).not.toMatch(/synthetic-(malformed|excluded|recoverable)-setting/)
})

test('deferred save failure survives Setup remount and allows retry', async ({ page }) => {
  await page.addInitScript(
    ({ exportPath, privateNativeError }) => {
      const demo = window as unknown as IExportDemoWindow
      demo.__legacyExportRequests = []
      demo.__TAURI_INTERNALS__ = {
        invoke: async (command: string, args?: { json: string }) => {
          if (command === 'notch_metrics') return [184, 36]
          if (command !== 'save_legacy_settings_export' || !args) return null
          demo.__legacyExportRequests.push(args.json)
          if (demo.__legacyExportRequests.length === 1) {
            await new Promise<never>((_resolve, reject) => {
              demo.__finishLegacyExport = () => reject(new Error(privateNativeError))
            })
          }
          return { path: exportPath, nativeIssues: [] }
        },
      }
    },
    { exportPath, privateNativeError },
  )

  await page.goto('/?demo=1&demoScenario=idle')
  await page.getByRole('button', { name: 'Setup' }).click()
  const exportButton = page.getByRole('button', { name: 'Export settings' })
  await exportButton.click()
  await expect
    .poll(() => page.evaluate(() => (window as unknown as IExportDemoWindow).__legacyExportRequests.length))
    .toBe(1)
  await page.getByRole('button', { name: 'Back to sessions', exact: true }).click()
  await expect(page.getByTestId('settings-board')).toHaveCount(0)
  await page.getByRole('button', { name: 'Setup' }).click()
  await expect(page.getByRole('button', { name: 'Exporting…' })).toBeDisabled()
  await page.evaluate(() => (window as unknown as IExportDemoWindow).__finishLegacyExport?.())

  await expect(page.getByText('Could not save the settings export.')).toBeVisible()
  await expect(page.getByText(privateNativeError)).toHaveCount(0)
  await expect(page.getByText(exportFolder, { exact: true })).toHaveCount(0)
  await exportButton.click()
  await expect(page.getByText('Export saved.', { exact: true })).toBeVisible()
  await expect(page.getByText(exportFolder, { exact: true })).toBeVisible()
  expect(await page.evaluate(() => (window as unknown as IExportDemoWindow).__legacyExportRequests)).toHaveLength(2)
})
