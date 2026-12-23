import { pathToFileURL } from 'node:url'
import { mkdir, readFile, realpath, writeFile } from 'node:fs/promises'
import { isAbsolute, join, relative } from 'node:path'
import { executableForPid, idleMetrics, quantile, sampleOwnedGroup } from './measure.mjs'
import { archiveLegacy, baseline, privateDirectory, repository, sha256 } from './scratch.mjs'

const hexDigest = /^[0-9a-f]{64}$/
const phases = ['collapsed', 'panel']
const animationScenarios = ['panel-toggle', 'tab-change', 'pet-motion', 'movement-transition']
const minimumNominalFps = 59.9
const minimumNominalRefreshHz = 59.9
const maximumNominalRefreshHz = 60.1
const frameToleranceMs = 0.5
const minimumClipFrames = 5
const minimumScenarioIntervals = 60
const minimumScenarioElapsedMs = 1000

function intervals(values, name) {
  if (!Array.isArray(values)) throw new Error(`Expected an array for ${name}`)
  return values.map((row) => {
    if (
      !Number.isFinite(row.startMs) ||
      !Number.isFinite(row.presentMs) ||
      row.startMs < 0 ||
      row.presentMs < row.startMs
    ) {
      throw new Error(`Invalid monotonic presentation pair in ${name}`)
    }
    return row.presentMs - row.startMs
  })
}

function timedMetric(timings, minimum, ceilingMs) {
  const p95Ms = quantile(timings, 0.95)
  return { samples: timings.length, p95Ms, meetsGate: timings.length >= minimum ? p95Ms < ceilingMs : null }
}

function validatedIdle(samples) {
  if (!Array.isArray(samples)) throw new Error('Expected idle sample array')
  for (const [index, sample] of samples.entries()) {
    if (
      !Number.isFinite(sample.rssKiB) ||
      sample.rssKiB < 0 ||
      !Number.isFinite(sample.elapsedMs) ||
      sample.elapsedMs < 0 ||
      !Number.isFinite(sample.cpuMs) ||
      sample.cpuMs < 0 ||
      !Number.isSafeInteger(sample.processCount) ||
      sample.processCount < 1
    )
      throw new Error('Invalid idle sample')
    const previous = samples[index - 1]
    if (
      previous &&
      (sample.elapsedMs <= previous.elapsedMs ||
        sample.cpuMs < previous.cpuMs ||
        sample.processCount !== previous.processCount)
    )
      throw new Error('Inconsistent idle timeline')
  }
  const metric = idleMetrics(samples)
  if (!metric) return null
  const complete = metric.samples >= 61 && metric.elapsedMs >= 59_000
  return { ...metric, complete, meetsCpuGate: complete ? metric.oneCoreCpuPercent < 0.5 : null }
}

function animationRun({ scenario, refreshHz, framesMs }) {
  if (
    !animationScenarios.includes(scenario) ||
    !Number.isFinite(refreshHz) ||
    refreshHz <= 0 ||
    !Array.isArray(framesMs) ||
    framesMs.length < 2 ||
    framesMs.some((time, index) => !Number.isFinite(time) || time < 0 || (index && time <= framesMs[index - 1]))
  ) {
    throw new Error('Invalid animation presentation trace')
  }
  if (refreshHz < minimumNominalRefreshHz || refreshHz > maximumNominalRefreshHz) {
    throw new Error(
      `Animation refresh rate must be within ${minimumNominalRefreshHz}–${maximumNominalRefreshHz} Hz (${scenario}: ${refreshHz} Hz)`,
    )
  }
  const frameBudgetMs = 1000 / refreshHz
  const intervals = framesMs.slice(1).map((time, index) => time - framesMs[index])
  const elapsedMs = framesMs.at(-1) - framesMs[0]
  const offCadenceIntervals = intervals.filter(
    (interval) => Math.abs(interval - frameBudgetMs) > frameToleranceMs,
  ).length
  const missedRefreshes = intervals.reduce(
    (sum, interval) => sum + Math.max(0, Math.floor((interval + frameToleranceMs) / frameBudgetMs) - 1),
    0,
  )
  return {
    scenario,
    refreshHz,
    frames: framesMs.length,
    elapsedMs,
    p95FrameIntervalMs: quantile(intervals, 0.95),
    averageFps: (1000 * intervals.length) / elapsedMs,
    offCadenceIntervals,
    missedRefreshes,
  }
}

function animationCoverage(animation) {
  return animationScenarios.map((scenario) => {
    const clips = animation.filter((run) => run.scenario === scenario && run.frames >= minimumClipFrames)
    const intervals = clips.reduce((sum, run) => sum + run.frames - 1, 0)
    const elapsedMs = clips.reduce((sum, run) => sum + run.elapsedMs, 0)
    return {
      scenario,
      clips: clips.length,
      intervals,
      elapsedMs,
      averageFps: elapsedMs > 0 ? (1000 * intervals) / elapsedMs : null,
      complete: intervals >= minimumScenarioIntervals && elapsedMs >= minimumScenarioElapsedMs - frameToleranceMs,
    }
  })
}

export function summarizeDesktop(evidence) {
  if (
    evidence.schemaVersion !== 1 ||
    !['legacy', 'native'].includes(evidence.build) ||
    ![evidence.sourceSha256, evidence.binarySha256].every((digest) => hexDigest.test(digest)) ||
    (evidence.build === 'legacy' && evidence.commit !== baseline) ||
    evidence.isolatedFixture !== true ||
    typeof evidence.comparisonKey !== 'string' ||
    !/^[a-z0-9-]{1,80}$/.test(evidence.comparisonKey)
  ) {
    throw new Error('Missing pinned build, fixture isolation or SHA-256 provenance')
  }
  const eventIds = evidence.events.map((event) => event.id)
  if (
    eventIds.some((id) => typeof id !== 'string' || !/^fixture-[a-z0-9-]{1,80}$/.test(id)) ||
    new Set(eventIds).size !== eventIds.length
  )
    throw new Error('Expected unique synthetic event identifiers')
  const animation = evidence.animations.map(animationRun)
  const coverage = animationCoverage(animation)
  return {
    build: evidence.build,
    sourceSha256: evidence.sourceSha256,
    binarySha256: evidence.binarySha256,
    comparisonKey: evidence.comparisonKey,
    idle: Object.fromEntries(phases.map((phase) => [phase, validatedIdle(evidence.idle[phase])])),
    startup: timedMetric(intervals(evidence.startups, 'startup'), 20, 500),
    eventToPaint: timedMetric(intervals(evidence.events, 'event to paint'), 100, 50),
    animation,
    animationCoverage: coverage,
    meets60FpsGate: coverage.every(({ complete }) => complete)
      ? coverage.every(({ averageFps }) => averageFps >= minimumNominalFps) &&
        animation.every(
          ({ offCadenceIntervals, missedRefreshes }) => offCadenceIntervals === 0 && missedRefreshes === 0,
        )
      : null,
  }
}

export function compareDesktop(legacy, native) {
  if (legacy.build !== 'legacy' || native.build !== 'native' || legacy.comparisonKey !== native.comparisonKey) {
    throw new Error('Use legacy/native captures with the same hardware, profile and workload key')
  }
  const oldIdle = legacy.idle.collapsed
  const newIdle = native.idle.collapsed
  const rssRatio =
    oldIdle?.complete && newIdle?.complete && oldIdle.medianRssKiB > 0
      ? newIdle.medianRssKiB / oldIdle.medianRssKiB
      : null
  return { legacy, native, collapsedRssRatio: rssRatio, meetsRssGate: rssRatio === null ? null : rssRatio <= 0.6 }
}

async function prepare() {
  const directory = await privateDirectory('native-desktop-fixture-')
  const { tree, archiveSha256 } = await archiveLegacy(directory)
  await mkdir(join(directory, 'legacy-home', '.letta', 'mods'), { recursive: true, mode: 0o700 })
  const native = join(directory, 'native-fixture')
  await mkdir(join(native, 'settings'), { recursive: true, mode: 0o700 })
  await mkdir(join(native, 'mods'), { mode: 0o700 })
  const fixture = await readFile(join(repository, 'tests/native-baseline/replay-input.json'))
  await writeFile(join(directory, 'replay-input.json'), fixture, { mode: 0o600 })
  await writeFile(
    join(directory, 'reference.json'),
    JSON.stringify(
      {
        schemaVersion: 1,
        baseline,
        tree,
        sourceSha256: archiveSha256,
        fixturesSha256: sha256(fixture),
        profiles: { legacy: 'legacy-home', native: 'native-fixture' },
      },
      null,
      2,
    ) + '\n',
    { mode: 0o600 },
  )
  console.log(relative(repository, directory))
}

async function collectIdle(input) {
  if (
    input.isolatedFixture !== true ||
    !Number.isSafeInteger(input.pid) ||
    input.pid < 2 ||
    typeof input.fixtureRoot !== 'string' ||
    typeof input.binary !== 'string' ||
    !isAbsolute(input.fixtureRoot) ||
    !isAbsolute(input.binary) ||
    !Array.isArray(input.attributedHelpers) ||
    input.attributedHelpers.some((pid) => !Number.isSafeInteger(pid) || pid < 2)
  ) {
    throw new Error(
      'Supply an isolated fixture root, owned process-group leader, scratch executable and attributed helpers',
    )
  }
  const root = await realpath(input.fixtureRoot)
  const binary = await realpath(input.binary)
  const fromRoot = relative(root, binary)
  if (!fromRoot || fromRoot.split('/')[0] === '..') throw new Error('Executable is outside the fixture root')
  const observed = await realpath(executableForPid(input.pid))
  if (observed !== binary) throw new Error('PID executable does not match the scratch build')
  return sampleOwnedGroup(input.pid, { count: 61, intervalMs: 1000, helpers: input.attributedHelpers })
}

async function cli([command, first, second, ...extra]) {
  if (extra.length) throw new Error('Unexpected argument')
  if (command === 'prepare' && !first && !second) return prepare()
  const readJson = async (path) => JSON.parse(await readFile(path, 'utf8'))
  let result
  if (command === 'collect-idle' && first && !second) result = await collectIdle(await readJson(first))
  else if (command === 'summarize' && first && !second) result = summarizeDesktop(await readJson(first))
  else if (command === 'compare' && first && second)
    result = compareDesktop(summarizeDesktop(await readJson(first)), summarizeDesktop(await readJson(second)))
  else
    throw new Error(
      'Use prepare, collect-idle <request.json>, summarize <evidence.json>, or compare <legacy.json> <native.json>',
    )
  console.log(JSON.stringify(result, null, 2))
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) await cli(process.argv.slice(2))
