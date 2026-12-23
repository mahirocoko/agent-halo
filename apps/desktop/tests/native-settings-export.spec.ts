import { expect, test } from '@playwright/test'
import fixture from '../../native/crates/halo-store/tests/fixtures/renderer-export.json' with { type: 'json' }
import recoveryFixture from '../../native/crates/halo-store/tests/fixtures/renderer-recovery-export.json' with {
  type: 'json',
}
import { exportNativeSettings } from '../src/native-settings-export'

test('the full allowlist emits the wire fixture accepted by halo-store and leaves localStorage alone', () => {
  const storage = new Map(
    Object.entries(fixture.values).map(([key, value]) => [
      key,
      typeof value === 'string' ? value : JSON.stringify(value),
    ]),
  )
  storage.delete('agent-halo.pet')
  storage.set('agent-halo.mascot', 'haloform')
  storage.set('agent-halo.halo-bot-loadout', 'C160')
  storage.delete('agent-halo.keep-awake-mode')
  storage.set('agent-halo.keep-awake-while-working', 'true')
  storage.set('agent-halo.pet-motion-map', '{"working":"done"}')
  storage.set('agent-halo.dismissed-sessions', '["workspace:/synthetic/fixture"]')
  const excluded = [
    'agent-halo.session-events',
    'agent-halo.usage-snapshots.v1',
    'agent-halo.auth-token',
    'display-preference.json',
  ]
  for (const key of excluded) storage.set(key, '{"credential":"synthetic-secret"}')

  const before = [...storage]
  const result = exportNativeSettings({
    getItem(key) {
      expect(excluded).not.toContain(key)
      return storage.get(key) ?? null
    },
  })
  expect(result.issues).toEqual([])
  expect(JSON.parse(result.json)).toEqual(fixture)
  expect([...storage]).toEqual(before)
})

test('reads current preferences first and retains version 2 timer state without reconciling time', () => {
  const timer = {
    ...fixture.values['agent-halo.pomodoro'],
    schemaVersion: 2,
    phaseDurationMs: 1_800_000,
    lastCompletion: {
      id: 'prior-run',
      completedAt: 1_779_999_000_000,
      observedAt: 1_779_999_000_010,
      completedPhase: 'short-break',
      nextPhase: 'focus',
      notificationScheduled: false,
    },
  }
  const storage = new Map([
    ['agent-halo.pet', 'halo-bot'],
    ['agent-halo.mascot', 'haloform'],
    ['agent-halo.keep-awake-mode', 'off'],
    ['agent-halo.keep-awake-while-working', 'true'],
    ['agent-halo.pomodoro', JSON.stringify(timer)],
  ])
  const result = exportNativeSettings({ getItem: (key) => storage.get(key) ?? null })
  expect(result.issues).toEqual([])
  expect(JSON.parse(result.json).values).toEqual({
    'agent-halo.pet': 'halo-bot',
    'agent-halo.keep-awake-mode': 'off',
    'agent-halo.pomodoro': timer,
  })
})

test('recovers Stopwatch rows, partial Usage preferences, and the system keep-awake fallback', () => {
  const usageKey = 'agent-halo.usage-settings'
  const systemModeKey = 'agent-halo.system-keep-awake-mode'
  const stopwatchKey = 'agent-halo.stopwatch'
  const historyKey = 'agent-halo.stopwatch-history'
  const longRun = recoveryFixture.values[historyKey].entries[0]
  const shortRun = recoveryFixture.values[historyKey].entries[1]
  const storage = new Map([
    [usageKey, '{"refreshMs":3600000,"usageMode":"used","extra":"synthetic-secret"}'],
    [stopwatchKey, JSON.stringify({ ...recoveryFixture.values[stopwatchKey], accumulatedMs: 31_536_000_001 })],
    [
      historyKey,
      JSON.stringify({
        schemaVersion: 1,
        entries: [
          shortRun,
          null,
          { ...longRun, id: 'bad-time', endedAt: 0 },
          { ...longRun, id: 'future-time', endedAt: Number.MAX_SAFE_INTEGER },
          { ...longRun, durationMs: 31_536_000_001, extra: 'synthetic-secret' },
          { ...longRun, endedAt: 1_779_999_000_010 },
        ],
      }),
    ],
  ])

  const missing = exportNativeSettings({ getItem: (key) => storage.get(key) ?? null })
  expect(JSON.parse(missing.json).values[systemModeKey]).toBeUndefined()
  expect(missing.issues).toEqual([])

  storage.set(systemModeKey, 'bogus')
  const malformed = exportNativeSettings({ getItem: (key) => storage.get(key) ?? null })
  expect(JSON.parse(malformed.json)).toEqual(recoveryFixture)
  expect(malformed.issues).toEqual([{ key: systemModeKey, kind: 'invalid' }])

  const unreadable = exportNativeSettings({
    getItem(key) {
      if (key === systemModeKey) throw new Error('synthetic-secret')
      return storage.get(key) ?? null
    },
  })
  expect(JSON.parse(unreadable.json)).toEqual(recoveryFixture)
  expect(unreadable.issues).toEqual([{ key: systemModeKey, kind: 'unreadable' }])
  expect(JSON.stringify(unreadable)).not.toContain('synthetic-secret')
})

test('reports Usage objects without recognized fields and keeps recognized settings with extras', () => {
  const usageKey = 'agent-halo.usage-settings'
  const exportUsage = (raw: string) => exportNativeSettings({ getItem: (key) => (key === usageKey ? raw : null) })
  for (const raw of ['{}', '{"private":"synthetic-secret"}']) {
    const result = exportUsage(raw)
    expect(JSON.parse(result.json).values).toEqual({})
    expect(result.issues).toEqual([{ key: usageKey, kind: 'invalid' }])
    expect(JSON.stringify(result)).not.toContain('synthetic-secret')
  }

  const mixed = exportUsage('{"refreshMs":3600000,"usageMode":"used","private":"synthetic-secret"}')
  expect(JSON.parse(mixed.json).values).toEqual({ [usageKey]: recoveryFixture.values[usageKey] })
  expect(mixed.issues).toEqual([])
})

test('omits malformed, oversized, unreadable, and secret-bearing settings without leaking values', () => {
  const storage = new Map([
    ['agent-halo.setup-layout.v1', '[0.5,0.5,"synthetic-secret"]'],
    ['agent-halo.usage-settings', '[{"credentials":"synthetic-secret"}]'],
    ['agent-halo.pet-motion-map', '{"schemaVersion":2,"mapping":{"idle":"working"}}'],
    ['agent-halo.pomodoro', '{"schemaVersion":3}'],
    ['agent-halo.stopwatch-history', `{"entries":[${' '.repeat(4 * 1024 * 1024)}`],
    ['agent-halo.deleted-sessions', '{"__proto__":123}'],
    ['agent-halo.dismissed-sessions', '["\\ud800"]'],
    ['agent-halo.completion-pet-enabled', 'false'],
  ])
  const result = exportNativeSettings({
    getItem(key) {
      if (key === 'agent-halo.pet') throw new Error('synthetic-secret')
      return storage.get(key) ?? null
    },
  })
  expect(result.issues).toEqual([
    { key: 'agent-halo.setup-layout.v1', kind: 'invalid' },
    { key: 'agent-halo.usage-settings', kind: 'invalid' },
    { key: 'agent-halo.pet', kind: 'unreadable' },
    { key: 'agent-halo.pet-motion-map', kind: 'invalid' },
    { key: 'agent-halo.pomodoro', kind: 'invalid' },
    { key: 'agent-halo.stopwatch-history', kind: 'too-large' },
    { key: 'agent-halo.dismissed-sessions', kind: 'invalid' },
    { key: 'agent-halo.deleted-sessions', kind: 'invalid' },
  ])
  expect(JSON.parse(result.json).values).toEqual({ 'agent-halo.completion-pet-enabled': false })
  expect(JSON.stringify(result)).not.toContain('synthetic-secret')
})

test('retains valid Runtime and session records alongside malformed legacy entries', () => {
  const runtimeKey = 'agent-halo.runtime-ended-identities'
  const dismissedKey = 'agent-halo.dismissed-sessions'
  const deletedKey = 'agent-halo.deleted-sessions'
  const prefix = '19:1780000000000:workspace:/synthetic/'.padEnd(42, 'x')
  const longKey = `${prefix}${'界'.repeat(230)}`
  const limitKey = `${prefix}${'界'.repeat(468)}😀`
  const overLimitKey = `${limitKey}x`
  expect(longKey.length).toBe(272)
  expect(Buffer.byteLength(longKey)).toBe(732)
  expect(limitKey.length).toBe(512)
  expect(overLimitKey.length).toBe(513)
  const endedAt = 1_780_000_002_000

  const storage = new Map([
    [
      runtimeKey,
      JSON.stringify({
        schemaVersion: 1,
        entries: [
          { key: longKey, endedAt: endedAt - 10 },
          { key: overLimitKey, endedAt },
          { key: limitKey, endedAt: endedAt - 2 },
          { key: longKey, endedAt, extra: 'synthetic-secret' },
          { key: '20:1780000000000:bad-time', endedAt: -1 },
          null,
        ],
      }),
    ],
    [dismissedKey, '["workspace:/synthetic/旧",null,"__proto__",10,"\\ud800"]'],
    [deletedKey, '{"codex:valid":1780000000000,"bad":"synthetic-secret","constructor":42}'],
  ])
  const exportFromStorage = () => exportNativeSettings({ getItem: (key) => storage.get(key) ?? null })
  const result = exportFromStorage()
  expect(result.issues).toEqual([])
  const expected = {
    [runtimeKey]: {
      schemaVersion: 1,
      entries: [
        { key: longKey, endedAt },
        { key: limitKey, endedAt: endedAt - 2 },
      ],
    },
    [dismissedKey]: { 'workspace:/synthetic/旧': 0 },
    [deletedKey]: { 'codex:valid': 1_780_000_000_000 },
  }
  expect(JSON.parse(result.json).values).toEqual(expected)
  expect(result.json).not.toContain('synthetic-secret')

  storage.set(dismissedKey, '{"workspace:/synthetic/旧":0,"bad":null,"__proto__":1}')
  expect(JSON.parse(exportFromStorage().json).values).toEqual(expected)
})
