import { invoke } from '@tauri-apps/api/core'
import { POMODORO_SETTINGS_STORAGE_KEY, POMODORO_STORAGE_KEY } from './features/pomodoro/model'
import { DELETED_SESSIONS_STORAGE_KEY, DISMISSED_SESSIONS_STORAGE_KEY } from './features/session/constants'
import { HALO_BOT_LOADOUT_STORAGE_KEY, isHaloBotLoadout } from './features/session/halo-bot'
import {
  DEFAULT_HALO_PET_MOTION_MAPPING,
  HALO_PET_MOTIONS,
  PET_MOTION_MAPPING_STORAGE_KEY,
} from './features/session/pet-motion'
import { STOPWATCH_HISTORY_STORAGE_KEY, STOPWATCH_STORAGE_KEY } from './features/stopwatch/model'
import { normalizeStopwatchHistory, normalizeStopwatchState } from './features/stopwatch/persistence'
import { DEFAULT_USAGE_SETTINGS } from './features/usage/settings'

export const NATIVE_SETTINGS_EXPORT_VERSION = 1
const MAX_EXPORT_BYTES = 8 * 1024 * 1024
const MAX_VALUE_BYTES = 4 * 1024 * 1024
const encoder = new TextEncoder()
const phases = ['focus', 'short-break', 'long-break']
const timerStatuses = ['idle', 'running', 'paused']
const MAX_RUNTIME_ENDED_IDENTITIES = 512
const MAX_RUNTIME_CLOCK_SKEW_MS = 5 * 60_000

type Validator = (value: unknown) => boolean
type RecordValue = Record<string, unknown>
type Reader = (raw: string) => unknown

const invalid = Symbol('invalid setting')
const rawValue =
  (validate: Validator, convert: Reader = (raw) => raw): Reader =>
  (raw) => {
    const value = convert(raw)
    return validate(value) ? value : invalid
  }
const jsonValue = (validate: Validator): Reader => rawValue(validate, JSON.parse)

const record = (value: unknown): value is RecordValue =>
  typeof value === 'object' && value !== null && !Array.isArray(value)

const fields = (value: unknown, names: string[]): value is RecordValue =>
  record(value) && Object.keys(value).length === names.length && names.every((field) => Object.hasOwn(value, field))

const oneOf = (value: unknown, choices: readonly string[]): boolean =>
  typeof value === 'string' && choices.includes(value)

const number = (value: unknown, minimum: number, maximum: number): value is number =>
  typeof value === 'number' && value >= minimum && value <= maximum

const integer = (value: unknown, minimum: number, maximum: number): value is number =>
  number(value, minimum, maximum) && Number.isSafeInteger(value)

const timestamp = (value: unknown): value is number => integer(value, 0, Number.MAX_SAFE_INTEGER)

const identifier = (value: unknown): value is string =>
  typeof value === 'string' && value.length > 0 && value.length <= 200 && !/[^a-zA-Z0-9_:.-]/.test(value)

const sessionIdentity = (value: unknown, maximumLength: number): value is string =>
  typeof value === 'string' &&
  value.length > 0 &&
  value.length <= maximumLength &&
  !/[\p{Cc}\p{Cs}]/u.test(value) &&
  !['__proto__', 'constructor', 'prototype'].includes(value)

const layout =
  (minimumCards: number, maximumCards: number): Validator =>
  (value) =>
    Array.isArray(value) &&
    number(value.length, minimumCards, maximumCards) &&
    value.every((ratio) => typeof ratio === 'number' && ratio > 0.04 && ratio <= 1.1) &&
    Math.abs(value.reduce((sum: number, ratio: number) => sum + ratio, 0) - 1) <= 0.1

const pomodoroCompletion = (value: unknown): boolean =>
  fields(value, ['id', 'completedAt', 'observedAt', 'completedPhase', 'nextPhase', 'notificationScheduled']) &&
  identifier(value.id) &&
  timestamp(value.completedAt) &&
  timestamp(value.observedAt) &&
  oneOf(value.completedPhase, phases) &&
  oneOf(value.nextPhase, phases) &&
  typeof value.notificationScheduled === 'boolean'

const pomodoro = (value: unknown): boolean => {
  if (!record(value) || (value.schemaVersion !== 1 && value.schemaVersion !== 2)) return false
  const names = [
    'schemaVersion',
    'phase',
    'status',
    'completedFocusSessions',
    'remainingMs',
    'endsAt',
    'runId',
    'notificationScheduled',
    'lastCompletion',
  ]
  let phaseDurationMs = 7_200_000
  if (value.schemaVersion === 2) {
    names.push('phaseDurationMs')
    if (!number(value.phaseDurationMs, 60_000, phaseDurationMs)) return false
    phaseDurationMs = value.phaseDurationMs
  }
  return (
    fields(value, names) &&
    oneOf(value.phase, phases) &&
    oneOf(value.status, timerStatuses) &&
    timestamp(value.completedFocusSessions) &&
    number(value.remainingMs, 0, phaseDurationMs) &&
    (value.status === 'running'
      ? timestamp(value.endsAt) && identifier(value.runId)
      : value.endsAt === null && (value.runId === null || identifier(value.runId))) &&
    typeof value.notificationScheduled === 'boolean' &&
    (value.lastCompletion === null || pomodoroCompletion(value.lastCompletion))
  )
}

const readStopwatch = (raw: string): unknown => {
  const value: unknown = JSON.parse(raw)
  if (!record(value) || value.schemaVersion !== 1) return invalid
  return normalizeStopwatchState(value)
}

const readStopwatchHistory = (raw: string): unknown => {
  const value: unknown = JSON.parse(raw)
  if (!record(value) || value.schemaVersion !== 1 || !Array.isArray(value.entries)) return invalid
  const entries = value.entries.filter((item: unknown) => record(item) && identifier(item.id))
  return normalizeStopwatchHistory({ schemaVersion: 1, entries })
}

const readUsageSettings = (raw: string): unknown => {
  const value: unknown = JSON.parse(raw)
  if (!record(value) || !Object.keys(DEFAULT_USAGE_SETTINGS).some((key) => Object.hasOwn(value, key))) return invalid
  return {
    refreshMs:
      typeof value.refreshMs === 'number' && [5, 15, 30, 60].includes(value.refreshMs / 60_000)
        ? value.refreshMs
        : DEFAULT_USAGE_SETTINGS.refreshMs,
    usageMode: value.usageMode === 'used' ? 'used' : DEFAULT_USAGE_SETTINGS.usageMode,
    resetMode: value.resetMode === 'absolute' ? 'absolute' : DEFAULT_USAGE_SETTINGS.resetMode,
    timeFormat: oneOf(value.timeFormat, ['12h', '24h']) ? value.timeFormat : DEFAULT_USAGE_SETTINGS.timeFormat,
  }
}

const runtimeIdentity = (value: unknown): value is string => {
  if (!sessionIdentity(value, 512)) return false
  const parts = /^([0-9]+):([0-9]+):(.+)$/su.exec(value)
  return (
    !!parts &&
    integer(Number(parts[1]), 1, 0xffff_ffff) &&
    timestamp(Number(parts[2])) &&
    sessionIdentity(parts[3], 512)
  )
}

const readRuntimeEntries = (raw: string): unknown => {
  const value: unknown = JSON.parse(raw)
  if (!record(value) || value.schemaVersion !== 1 || !Array.isArray(value.entries)) return invalid

  const latestAllowed = Date.now() + MAX_RUNTIME_CLOCK_SKEW_MS
  const byKey = new Map<string, { key: string; endedAt: number }>()
  for (const entry of value.entries) {
    if (!record(entry)) continue
    const { key, endedAt } = entry
    if (!runtimeIdentity(key) || !timestamp(endedAt) || endedAt > latestAllowed) continue
    const previous = byKey.get(key)
    if (!previous || endedAt > previous.endedAt) byKey.set(key, { key, endedAt })
  }
  if (value.entries.length > 0 && byKey.size === 0) return invalid

  const entries = [...byKey.values()]
    .sort((left, right) => right.endedAt - left.endedAt)
    .slice(0, MAX_RUNTIME_ENDED_IDENTITIES)
  return { schemaVersion: 1, entries }
}

const readSessionRegistry = (raw: string, allowLegacyArray: boolean): unknown => {
  const value: unknown = JSON.parse(raw)
  const entries =
    allowLegacyArray && Array.isArray(value)
      ? value.map((id: unknown) => [id, 0] as const)
      : record(value)
        ? Object.entries(value)
        : null
  if (!entries) return invalid

  const accepted = entries.flatMap(([id, time]) =>
    sessionIdentity(id, 2048) && timestamp(time) ? [[id, time] as const] : [],
  )
  return entries.length > 0 && accepted.length === 0 ? invalid : Object.fromEntries(accepted)
}

const readPetMotionMap = (raw: string): unknown => {
  const parsed: unknown = JSON.parse(raw)
  if (!record(parsed)) return invalid
  const map = Object.hasOwn(parsed, 'mapping') ? parsed.mapping : parsed
  if (map !== parsed && (!fields(parsed, ['schemaVersion', 'mapping']) || parsed.schemaVersion !== 1)) return invalid
  if (!record(map)) return invalid
  if (
    !Object.entries(map).every(([state, motion]) => oneOf(state, HALO_PET_MOTIONS) && oneOf(motion, HALO_PET_MOTIONS))
  ) {
    return invalid
  }
  return { schemaVersion: 1, mapping: { ...DEFAULT_HALO_PET_MOTION_MAPPING, ...map } }
}

const readBoolean = rawValue(
  (value) => typeof value === 'boolean',
  (raw) => (raw === 'true' ? true : raw === 'false' ? false : invalid),
)

const readAwakeMode = rawValue((value) => oneOf(value, ['on', 'agent', 'off']))

interface IExportRule {
  key: string
  read: Reader
  legacy?: { key: string; read: Reader }
  fallbackOnError?: string
}

const rules: readonly IExportRule[] = [
  { key: 'agent-halo.session-detail-layout.v1', read: jsonValue(layout(2, 2)) },
  { key: 'agent-halo.focus-layout.v1', read: jsonValue(layout(3, 3)) },
  { key: 'agent-halo.runtime-layout.v1', read: jsonValue(layout(2, 2)) },
  { key: 'agent-halo.services-layout.v1', read: jsonValue(layout(2, 2)) },
  { key: 'agent-halo.setup-layout.v1', read: jsonValue(layout(2, 2)) },
  { key: 'agent-halo.usage-layout.v1', read: jsonValue(layout(1, 4)) },
  {
    key: 'agent-halo.usage-visibility.v1',
    read: jsonValue(
      (value) =>
        Array.isArray(value) &&
        number(value.length, 1, 4) &&
        new Set(value).size === value.length &&
        value.every((id) => oneOf(id, ['codex', 'agy', 'claude', 'cursor'])),
    ),
  },
  { key: 'agent-halo.usage-settings', read: readUsageSettings },
  {
    key: 'agent-halo.pet',
    read: rawValue((value) => oneOf(value, ['halo-bot', 'haloform'])),
    legacy: { key: 'agent-halo.mascot', read: rawValue((value) => oneOf(value, ['halo-bot', 'haloform'])) },
  },
  {
    key: HALO_BOT_LOADOUT_STORAGE_KEY,
    read: rawValue(
      (value) => typeof value === 'string' && value.length === 4 && isHaloBotLoadout(value),
      (raw) => raw.toLowerCase(),
    ),
  },
  { key: PET_MOTION_MAPPING_STORAGE_KEY, read: readPetMotionMap },
  { key: 'agent-halo.completion-pet-enabled', read: readBoolean },
  { key: 'agent-halo.completion-pet-size', read: rawValue((value) => oneOf(value, ['small', 'medium', 'large'])) },
  { key: 'agent-halo.movement-break-enabled', read: readBoolean },
  {
    key: 'agent-halo.keep-awake-mode',
    read: readAwakeMode,
    legacy: {
      key: 'agent-halo.keep-awake-while-working',
      read: rawValue(
        (value) => oneOf(value, ['agent', 'off']),
        (raw) => (raw === 'true' ? 'agent' : raw === 'false' ? 'off' : invalid),
      ),
    },
  },
  { key: 'agent-halo.system-keep-awake-mode', read: readAwakeMode, fallbackOnError: 'off' },
  {
    key: POMODORO_SETTINGS_STORAGE_KEY,
    read: jsonValue(
      (value) =>
        fields(value, ['schemaVersion', 'focusMinutes', 'shortBreakMinutes', 'longBreakMinutes', 'longBreakEvery']) &&
        value.schemaVersion === 1 &&
        integer(value.focusMinutes, 1, 120) &&
        integer(value.shortBreakMinutes, 1, 60) &&
        integer(value.longBreakMinutes, 1, 120) &&
        integer(value.longBreakEvery, 2, 12),
    ),
  },
  { key: POMODORO_STORAGE_KEY, read: jsonValue(pomodoro) },
  { key: STOPWATCH_STORAGE_KEY, read: readStopwatch },
  { key: STOPWATCH_HISTORY_STORAGE_KEY, read: readStopwatchHistory },
  { key: DISMISSED_SESSIONS_STORAGE_KEY, read: (raw) => readSessionRegistry(raw, true) },
  { key: DELETED_SESSIONS_STORAGE_KEY, read: (raw) => readSessionRegistry(raw, false) },
  { key: 'agent-halo.runtime-ended-identities', read: readRuntimeEntries },
]

export interface INativeSettingsExportIssue {
  key: string
  kind: 'invalid' | 'too-large' | 'unreadable'
}

export interface INativeSettingsExportResult {
  /** Send this JSON string to LegacyImport::decode through the local native bridge. */
  json: string
  issues: INativeSettingsExportIssue[]
}

const readSetting = (
  storage: Pick<Storage, 'getItem'>,
  rule: IExportRule,
): { value?: unknown; issue?: INativeSettingsExportIssue } => {
  let key = rule.key
  let read = rule.read
  const failed = (kind: INativeSettingsExportIssue['kind']) => ({ value: rule.fallbackOnError, issue: { key, kind } })
  let raw: string | null
  try {
    raw = storage.getItem(key)
    if (raw === null && rule.legacy) {
      key = rule.legacy.key
      read = rule.legacy.read
      raw = storage.getItem(key)
    }
  } catch {
    return failed('unreadable')
  }
  if (raw === null) return {}
  // Check UTF-16 length before asking TextEncoder to allocate.
  if (raw.length > MAX_VALUE_BYTES || encoder.encode(raw).length > MAX_VALUE_BYTES) return failed('too-large')
  try {
    const value = read(raw)
    return value === invalid ? failed('invalid') : { value }
  } catch {
    return failed('invalid')
  }
}

/** Run in the legacy app's main renderer, in its real storage origin. */
export const exportNativeSettings = (
  storage: Pick<Storage, 'getItem'> = { getItem: (key) => window.localStorage.getItem(key) },
): INativeSettingsExportResult => {
  const values: Record<string, unknown> = {}
  const issues: INativeSettingsExportIssue[] = []
  const emptyExport = { schemaVersion: NATIVE_SETTINGS_EXPORT_VERSION, values }
  let bytes = JSON.stringify(emptyExport).length
  for (const rule of rules) {
    const { value, issue } = readSetting(storage, rule)
    if (issue) issues.push(issue)
    if (value === undefined) continue
    const entryBytes = encoder.encode(JSON.stringify(value)).length + rule.key.length + 4
    if (bytes + entryBytes > MAX_EXPORT_BYTES) {
      issues.push({ key: rule.key, kind: 'too-large' })
      continue
    }
    bytes += entryBytes
    values[rule.key] = value
  }
  return { json: JSON.stringify(emptyExport), issues }
}

const ISSUE_COPY: Record<INativeSettingsExportIssue['kind'], string> = {
  invalid: 'Invalid format',
  'too-large': 'Size limit exceeded',
  unreadable: 'Could not read',
}

const NATIVE_ISSUE_COPY = {
  ...ISSUE_COPY,
  'unsafe-source': 'Unsafe source',
  'unrecognized-fields': 'Unrecognized fields removed',
}

interface ISavedLegacyExport {
  path: string
  nativeIssues: Array<{
    filename: 'display-preference.json' | 'pet-window-state.json' | 'battery-sleep-preference.json'
    kind: keyof typeof NATIVE_ISSUE_COPY
  }>
}

interface IReportedSetting {
  key: string
  outcome: 'Recovered' | 'Omitted' | 'Sanitized'
  reasons: Set<string>
}

export type LegacySettingsExportOutcome =
  | { kind: 'error'; message: string }
  | { kind: 'saved'; folder: string; reportedSettings: IReportedSetting[] }

const summarizeIssues = (json: string, issues: INativeSettingsExportIssue[]): IReportedSetting[] => {
  if (issues.length === 0) return []
  const { values } = JSON.parse(json) as { values: Record<string, unknown> }
  const report = new Map<string, IReportedSetting>()
  for (const { key, kind } of issues) {
    const setting = report.get(key) ?? {
      key,
      outcome: Object.hasOwn(values, key) ? 'Recovered' : 'Omitted',
      reasons: new Set<string>(),
    }
    setting.reasons.add(ISSUE_COPY[kind])
    report.set(key, setting)
  }
  return [...report.values()]
}

const saveErrorMessage = (error: unknown): string => {
  switch (error) {
    case 'invalid-export':
      return 'The settings export has an invalid format or exceeds the size limit.'
    case 'destination-unavailable':
      return 'The private export folder is unavailable.'
    case 'name-conflict':
      return 'An export with that name already exists. Try exporting again.'
    default:
      return 'Could not save the settings export.'
  }
}

export const saveNativeSettingsExport = async (): Promise<LegacySettingsExportOutcome> => {
  try {
    const { json, issues } = exportNativeSettings()
    const reportedSettings = summarizeIssues(json, issues)
    const { path, nativeIssues } = await invoke<ISavedLegacyExport>('save_legacy_settings_export', { json })
    for (const { filename, kind } of nativeIssues) {
      reportedSettings.push({
        key: filename,
        outcome: kind === 'unrecognized-fields' ? 'Sanitized' : 'Omitted',
        reasons: new Set([NATIVE_ISSUE_COPY[kind]]),
      })
    }
    return { kind: 'saved', folder: path.slice(0, path.lastIndexOf('/')), reportedSettings }
  } catch (error) {
    return { kind: 'error', message: saveErrorMessage(error) }
  }
}
