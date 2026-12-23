import { readFile, writeFile } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'
import { expect, test } from '@playwright/test'
import { inputs } from './fixtures.mjs'

const update = process.env.NATIVE_BASELINE_UPDATE === '1'
const root = fileURLToPath(new URL('../../', import.meta.url))

async function compareFixture(name: string, actual: unknown) {
  const path = new URL(name, import.meta.url)
  const serialized = `${JSON.stringify(actual, null, 2)}\n`
  if (update) await writeFile(path, serialized)
  else expect(serialized).toBe(await readFile(path, 'utf8'))
}

test('project protocol v2 replay through the legacy reducers and liveness selectors', async ({ page, baseURL }) => {
  await page.route('**/*', (route) =>
    new URL(route.request().url()).origin === baseURL ? route.continue() : route.abort())
  // An empty page lets the same Vite server resolve the real desktop modules without mounting the app.
  await page.route('**/__baseline_projection', (route) => route.fulfill({ contentType: 'text/html', body: '<!doctype html>' }))
  await page.goto('/__baseline_projection')
  await page.clock.setFixedTime(new Date(inputs.projection.at(-1)!.now))

  const actual = await page.evaluate(async (fixture) => {
    const protocol = await import('/@fs' + fixture.root + 'packages/protocol/src/index.ts')
    const session = await import('/src/features/session/model.ts')
    const runtime = await import('/src/features/runtime/model.ts')
    const runtimePersistence = await import('/src/features/runtime/persistence.ts')
    const events = new Map(fixture.events.map((event) => [event.id, event]))
    const find = (id: string) => {
      const event = events.get(id)
      if (!event) throw new Error(`Missing fixture event ${id}`)
      return event
    }
    let registry = {}
    let presence = protocol.createInitialPresence()
    let ended = new Map<string, number>()
    const checkpoints = fixture.projection.map(({ name, now, deliver, samples }) => {
      const timestamp = new Date(now)
      const incoming = deliver.map(find)
      registry = session.mergeSessionEvents(registry, incoming)
      presence = incoming.map(session.normalizeSessionEventIdentity).reduce(protocol.reducePresence, presence)
      const summaries = session.buildSessionSummaries(registry, presence, timestamp)
      const targets = runtime.buildRuntimeLivenessTargets({ registry, sessions: summaries })
      const endedTargets = samples.filter(({ status }) => runtime.isTerminalRuntimeStatus(status)).map(({ conversationId }) => {
        const target = targets.find((item) => item.conversationId === conversationId)
        if (!target) throw new Error(`No liveness target for ${conversationId}`)
        return target
      })
      ended = runtimePersistence.mergeRuntimeEndedIdentities(ended, endedTargets, targets, timestamp.getTime())
      const endedIds = new Set(targets
        .filter((target) => ended.has(runtime.runtimeTargetKey(target)))
        .map((target) => target.conversationId))
      const reconciled = runtime.reconcileEndedRuntimeSessions(summaries, endedIds)
      return {
        name,
        presence: {
          status: presence.status,
          conversationId: presence.conversationId,
          activeTool: presence.activeTool,
          lastEventAt: presence.lastEventAt,
        },
        registry: Object.fromEntries(Object.entries(registry).map(([key, values]) => [
          key, (values as typeof fixture.events).map(({ id }) => id),
        ])),
        sessions: reconciled,
        groups: session.buildWorkspaceSessionGroups(reconciled).map((group) => ({
          key: group.key, status: group.status, primary: group.primarySession.conversationId,
          sessions: group.sessions.map(({ conversationId }) => conversationId),
        })),
        endedIdentities: [...ended.keys()],
        sampleTargets: runtime.selectRuntimeSamplingTargets(targets, ended).map(runtime.runtimeTargetKey),
      }
    })
    const timeouts = fixture.timeoutProjections.map(({ event, timeoutMs }) => {
      const input = find(event)
      const time = Date.parse(input.timestamp)
      return {
        event,
        thresholdMs: session.staleAfterMsForEvent(input),
        statuses: [timeoutMs - 1, timeoutMs, timeoutMs + 1].map((offset) =>
          session.getEventSessionStatus(input, new Date(time + offset))),
      }
    })
    return { checkpoints, timeouts }
  }, { ...inputs, root })

  await compareFixture('replay-input.json', inputs)
  await compareFixture('projection-expected.json', actual)
})

test('drive the legacy reconnect hook with a controlled transport', async ({ page, baseURL }) => {
  await page.route('**/*', (route) =>
    new URL(route.request().url()).origin === baseURL ? route.continue() : route.abort())
  await page.clock.setFixedTime(new Date(inputs.projection[0].now))

  await page.addInitScript(() => {
    class ControlledSource extends EventTarget {
      readyState = 0
      onopen: (() => void) | null = null
      onerror: (() => void) | null = null
      static CLOSED = 2
      constructor(url: string) {
        super()
        if (url !== 'http://127.0.0.1:47621/events') throw new Error('Unexpected EventSource endpoint')
        source = this
      }
      close() { this.readyState = ControlledSource.CLOSED }
    }
    let source: ControlledSource
    const pendingSnapshots: Array<(response: Response) => void> = []
    const nativeFetch = window.fetch.bind(window)
    window.fetch = (input, init) => {
      if (input === 'http://127.0.0.1:47621/snapshot') {
        return new Promise((resolve) => pendingSnapshots.push(resolve))
      }
      if (input === 'http://127.0.0.1:47621/health') {
        return Promise.resolve(Response.json({ ok: true }))
      }
      return nativeFetch(input, init)
    }
    Object.assign(window, {
      EventSource: ControlledSource,
      replayTransport: {
        ready: () => Boolean(source),
        requestCount: () => pendingSnapshots.length,
        resolve: (request: number, recent: unknown[]) => pendingSnapshots[request - 1](Response.json({ ok: true, recent })),
        signal: (value: string) => {
          if (value === 'open') {
            source.readyState = 1
            source.onopen?.()
          } else {
            source.readyState = value === 'closed' ? 2 : 0
            source.onerror?.()
          }
        },
        live: (type: string, data: string) => source.dispatchEvent(new MessageEvent(type, { data })),
      },
    })
  })

  await page.goto('/@fs' + root + 'tests/native-baseline/reconnect-probe.html')
  const readProjection = async () => JSON.parse(await page.locator('#projection').textContent() ?? '{}')
  const events = new Map(inputs.events.map((event) => [event.id, event]))
  await expect.poll(() => page.evaluate(() => window.replayTransport.ready())).toBe(true)

  const actual = []
  for (const step of inputs.reconnect) {
    if (step.signal) await page.evaluate((signal) => window.replayTransport.signal(signal), step.signal)
    if (step.live) {
      const event = events.get(step.live)!
      await page.evaluate((event) => window.replayTransport.live(event.type, JSON.stringify(event)), event)
      await expect.poll(async () => (await readProjection()).lastLiveEvent).toBe(step.live)
    }
    if (step.malformed) {
      await page.evaluate(() => window.replayTransport.live('turn_start', '{'))
      await expect.poll(async () => (await readProjection()).connection.message).toBe('Received malformed bridge event')
    }
    if (step.snapshotRequest && step.snapshot) {
      const request = step.snapshotRequest
      await expect.poll(() => page.evaluate(() => window.replayTransport.requestCount())).toBe(request)
      await page.evaluate(({ request, data }) => window.replayTransport.resolve(request, data), {
        request, data: step.snapshot.map((id) => events.get(id)!),
      })
      // Every unique snapshot ID must reach the registry, even when live has already won presence.
      await expect.poll(async () => Object.values((await readProjection()).registry).flat()).toEqual(
        expect.arrayContaining(step.snapshot),
      )
    }
    if (step.signal) {
      const status = { open: 'connected', closed: 'disconnected', error: 'error' }[step.signal]
      await expect.poll(async () => (await readProjection()).connection.status).toBe(status)
    }
    actual.push({ name: step.name, ...(await readProjection()) })
  }

  await compareFixture('reconnect-expected.json', actual)
})
