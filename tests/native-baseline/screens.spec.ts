import { mkdir, writeFile } from 'node:fs/promises'
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { expect, type Page, test } from '@playwright/test'

const captures = process.env.NATIVE_BASELINE_SCREEN_DIR
  ? pathToFileURL(resolve(process.env.NATIVE_BASELINE_SCREEN_DIR) + '/')
  : new URL('./test-results/screens/', import.meta.url)
const fixedTime = new Date('2023-11-14T22:13:20.000Z')
const demo = '/?demo=1&demoScenario=multi'
const pet = '/?surface=pet&demoPet=1'
const demoModule = /\/src\/features\/(?:presence\/use-agent-halo-presence|runtime\/model)\.ts$/
const userPath = /\/(?:Users|home)\//

function sanitizeDemoSource(body: string) {
  return body
    .replace(/(["'])\/Users\/[^"'`\s]+\1/g, (literal) => {
      const path = literal.slice(1, -1)
      const replacement = path.endsWith('/agent-halo') ? '/fixtures/workspaces/atlas'
        : path.endsWith('/herdr.sock') ? '/fixtures/run/herdr.sock'
        : path.endsWith('/bin/bun') ? '/fixtures/bin/bun'
        : path.endsWith('/catalog') ? '/fixtures/workspaces/catalog'
        : '/fixtures/workspaces/boreal'
      return JSON.stringify(replacement)
    })
    .replace(/(agentName:\s*)["'][^"']+["']/g, '$1"Fixture Agent"')
    .replace(/(agentId:\s*)["']agent-demo-[^"']+["']/g, '$1"agent-demo-fixture"')
    .replace(/(\.\.\.item\(["']local-conv-demo-)[^"']+(["'], other\))/g, '$1boreal$2')
    .replace(/(source:\s*["']hook["'],\s*message:\s*)["'][^"']+["']/g, '$1"Fixture work complete"')
    // Keep the renamed workspace on the same simulated missing-process branch.
    .replace(/(target\.project\s*===\s*)["'][^"']+["']/g, '$1"boreal"')
    .replace(/(webFrontend:\s*true,\s*httpTitle:\s*)["'][^"']+["']/g, '$1"Fixture frontend"')
    .replace(/(owner:\s*\{\s*conversationId:\s*)["']local-conv-[^"']+["'](,\s*project:\s*)["'][^"']+["']/g,
      '$1"local-conv-fixture"$2"fixture-workspace"')
}

async function capture(page: Page, name: string) {
  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  // Inspect visual text and supplemental hover/accessibility labels before persisting pixels.
  const visibleCopy = await page.evaluate(() => [
    document.body.innerText,
    ...Array.from(document.querySelectorAll('[title], [aria-label]')).map(
      (node) => [node.getAttribute('title'), node.getAttribute('aria-label')].join(' '),
    ),
  ].join('\n'))
  expect(userPath.test(visibleCopy), 'legacy demo identifying text escaped substitution').toBe(false)
  const png = await page.screenshot({ animations: 'disabled', caret: 'hide', scale: 'css' })
  await mkdir(captures, { recursive: true })
  await writeFile(new URL(`${name}.png`, captures), png)
}

test.beforeEach(async ({ page, baseURL }) => {
  await page.clock.setFixedTime(fixedTime)
  await page.addInitScript(() => {
    // A snapshot can exercise the permission-denied branch without touching camera hardware.
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: { getUserMedia: async () => { throw new DOMException('Fixture camera unavailable', 'NotAllowedError') } },
    })
  })
  await page.route('**/*', async (route) => {
    const url = new URL(route.request().url())
    if (url.origin !== baseURL) return route.abort()
    if (!demoModule.test(url.pathname)) return route.continue()
    const response = await route.fetch()
    const body = sanitizeDemoSource((await response.text()).split('//# sourceMappingURL=')[0])
    await route.fulfill({ status: response.status(), contentType: 'application/javascript; charset=utf-8', body })
  })
})

test('collapsed notch and Sessions overview and detail', async ({ page }) => {
  await page.goto(`${demo}&demoCollapsed=1`)
  const open = page.getByRole('button', { name: 'Open Agent Halo' })
  await expect(open).toBeVisible()
  await capture(page, '01-collapsed-notch')
  await open.click()
  await expect(page.locator('.sessions-card-active .session-row-main').first()).toBeVisible()
  await capture(page, '02-sessions')
  await page.locator('.sessions-card-active .session-row-main').first().click()
  await expect(page.getByTestId('session-detail-board')).toBeVisible()
  await capture(page, '03-session-detail')
})

test('Focus tools and timer settings', async ({ page }) => {
  await page.goto(demo)
  await page.getByRole('tab', { name: 'Focus', exact: true }).click()
  await expect(page.getByRole('tabpanel', { name: 'Focus' })).toBeVisible()
  await expect(page.getByRole('heading', { name: 'Stopwatch', exact: true })).toBeVisible()
  await expect(page.getByRole('heading', { name: 'Move' })).toBeVisible()
  await capture(page, '04-focus')
  await page.getByRole('button', { name: /Timer settings/ }).click()
  await expect(page.getByRole('button', { name: 'Reset all Pomodoro progress' })).toBeVisible()
  await capture(page, '05-focus-settings')
})

test('Usage board and settings', async ({ page }) => {
  await page.goto(demo)
  await page.getByRole('tab', { name: 'Usage', exact: true }).click()
  await expect(page.locator('.usage-provider-surface')).toHaveCount(4)
  await capture(page, '06-usage')
  await page.getByRole('button', { name: 'Usage settings' }).click()
  await expect(page.getByRole('checkbox', { name: 'Cursor' })).toBeVisible()
  await capture(page, '07-usage-settings')
})

test('Runtime and Services', async ({ page }) => {
  await page.goto(demo)
  await page.getByRole('tab', { name: 'Runtime', exact: true }).click()
  await expect(page.locator('.runtime-row').first()).toBeVisible()
  await capture(page, '08-runtime')
  await page.getByRole('tab', { name: 'Services', exact: true }).click()
  await expect(page.getByRole('button', { name: 'Open Fixture frontend on port 5173' })).toBeVisible()
  await capture(page, '09-services')
  await page.locator('.runtime-service-row').first().getByRole('button', { name: /Expand .* service details/i }).click()
  await expect(page.getByText('/fixtures/workspaces/catalog', { exact: true })).toBeVisible()
  await capture(page, '10-service-detail')
})

test('Setup Connection, Pet and Display', async ({ page }) => {
  await page.goto(demo)
  await page.getByRole('button', { name: 'Setup', exact: true }).click()
  await expect(page.getByText('Demo mode', { exact: true })).toBeVisible()
  await capture(page, '11-setup-connection')
  await page.getByRole('tab', { name: 'Pet', exact: true }).click()
  await expect(page.getByRole('radiogroup', { name: 'Completion Pet size', exact: true })).toBeVisible()
  await capture(page, '12-setup-pet')
  await page.getByRole('tab', { name: 'Display', exact: true }).click()
  await expect(page.getByRole('radiogroup', { name: 'Keep display awake mode' })).toBeVisible()
  await capture(page, '13-setup-display')
})

test('Pet separate surface and actions', async ({ page }) => {
  await page.setViewportSize({ width: 116, height: 88 })
  await page.goto(pet)
  await expect(page.getByRole('status')).toHaveText('Focus complete. Short break ready.')
  await capture(page, '14-completion-pet')
  await page.setViewportSize({ width: 260, height: 230 })
  await page.goto(`${pet}&demoPetExpanded=1`)
  await expect(page.getByRole('dialog', { name: 'Focus complete actions' })).toBeVisible()
  await capture(page, '15-completion-pet-actions')
})

test('movement chooser and both challenge screens without camera', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 460 })
  for (const [index, exercise] of ['10 Squats', '10 Overhead Reaches'].entries()) {
    await page.goto(`${pet}&demoPetExpanded=1&demoCameraOff=1`)
    await page.getByRole('button', { name: 'Choose Movement Break exercise' }).click()
    const chooser = page.getByRole('dialog', { name: 'Choose movement break exercise' })
    await expect(chooser).toBeVisible()
    if (index === 0) await capture(page, '16-movement-chooser')
    await chooser.getByRole('button', { name: `Start ${exercise} movement break` }).click()
    await expect(page.getByRole('dialog', { name: `${exercise} movement break` })).toBeVisible()
    await capture(page, index === 0 ? '17-movement-squat' : '18-movement-reach')
  }
})

for (const variant of [
  {
    purpose: 'manual-companion',
    open: 'Manual companion. Open controls',
    dialog: 'Manual companion controls',
    screenshot: '19-manual-pet-actions',
  },
  {
    purpose: 'setup-preview',
    open: 'Pet setup preview. Open controls',
    dialog: 'Pet setup preview controls',
    screenshot: '20-setup-pet-preview',
  },
]) {
  test(`Pet ${variant.purpose} uses its own projection`, async ({ page }) => {
    await page.addInitScript((purpose) => {
      const summon = { schemaVersion: 2, id: 'fixture-pet', purpose, pet: 'haloform', petSize: 'large', nextPhase: null }
      Object.assign(window, {
        __TAURI_INTERNALS__: {
          invoke: async (command: string) => command === 'completion_pet_state' ? {
            summon,
            projection: {
              schemaVersion: 2,
              summon,
              sessionStatus: 'idle',
              activityKind: 'session',
              dataState: 'idle',
              motionMapping: { idle: 'idle', working: 'working', attention: 'attention', done: 'done', error: 'error' },
              replayId: 'fixture-pet:idle',
            },
          } : null,
        },
      })
    }, variant.purpose)
    await page.setViewportSize({ width: 260, height: 230 })
    await page.goto('/?surface=pet')
    await page.getByRole('button', { name: variant.open }).click()
    await expect(page.getByRole('dialog', { name: variant.dialog })).toBeVisible()
    await capture(page, variant.screenshot)
  })
}

test('narrow notch, Sessions and primary panels at 320 CSS pixels', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 700 })
  await page.goto(`${demo}&demoCollapsed=1`)
  const open = page.getByRole('button', { name: 'Open Agent Halo' })
  await expect(open).toBeVisible()
  await capture(page, '21-narrow-notch')
  await open.click()

  const panel = page.getByRole('region', { name: 'Agent Halo panel' })
  await expect(panel).toBeVisible()
  await expect(page.locator('.sessions-card-active .session-row-main').first()).toBeVisible()
  await capture(page, '22-narrow-sessions')
  await page.locator('.sessions-card-active .session-row-main').first().click()
  await expect(page.getByTestId('session-detail-board')).toBeVisible()
  await capture(page, '23-narrow-session-detail')
  await page.getByRole('button', { name: 'Back to sessions' }).click()

  for (const [name, image] of [
    ['Focus', '24-narrow-focus'], ['Usage', '25-narrow-usage'],
    ['Runtime', '26-narrow-runtime'], ['Services', '27-narrow-services'],
  ]) {
    await page.getByRole('tab', { name, exact: true }).click()
    const view = page.getByRole('tabpanel', { name })
    await expect(view).toBeVisible()
    await expect.poll(() => view.evaluate((node) => node.scrollWidth <= node.clientWidth)).toBe(true)
    await capture(page, image)
  }

  await page.getByRole('button', { name: 'Setup', exact: true }).click()
  await expect(page.getByTestId('settings-board')).toBeVisible()
  await capture(page, '28-narrow-setup')
})
