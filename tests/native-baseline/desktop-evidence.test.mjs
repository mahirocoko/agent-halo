import { strict as assert } from 'node:assert'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { realpath } from 'node:fs/promises'
import { test } from 'node:test'
import { compareDesktop, summarizeDesktop } from '../../scripts/native-baseline/desktop-evidence.mjs'
import { executableForPid, sampleOwnedGroup } from '../../scripts/native-baseline/measure.mjs'
import { baseline } from '../../scripts/native-baseline/scratch.mjs'

function fixture(build, rssKiB, cpuMsPerSecond) {
  const idle = Array.from({ length: 61 }, (_, index) => ({
    elapsedMs: index * 1000, rssKiB, cpuMs: index * cpuMsPerSecond, processCount: 2,
  }))
  return {
    schemaVersion: 1,
    build,
    commit: baseline,
    isolatedFixture: true,
    comparisonKey: 'synthetic-apple-silicon-60hz',
    sourceSha256: '1'.repeat(64),
    binarySha256: '2'.repeat(64),
    idle: { collapsed: idle, panel: idle },
    startups: Array.from({ length: 20 }, () => ({ startMs: 10, presentMs: 409 })),
    events: Array.from({ length: 100 }, (_, index) => ({ id: `fixture-${index}`, startMs: 11, presentMs: 60 })),
    animations: ['panel-toggle', 'tab-change', 'pet-motion', 'movement-transition'].map((scenario) => ({
      scenario, refreshHz: 60, framesMs: Array.from({ length: 100 }, (_, index) => index * 1000 / 60),
    })),
  }
}

test('compares measured desktop gates at the documented sample counts', () => {
  const baselineMetrics = summarizeDesktop(fixture('legacy', 1000, 10))
  const nativeMetrics = summarizeDesktop(fixture('native', 600, 4))
  const pair = compareDesktop(baselineMetrics, nativeMetrics)
  assert.equal(pair.collapsedRssRatio, 0.6)
  assert.equal(pair.meetsRssGate, true)
  assert.equal(pair.native.idle.collapsed.oneCoreCpuPercent, 0.4)
  assert.equal(pair.legacy.idle.panel.meetsCpuGate, false)
  assert.equal(pair.native.startup.meetsGate, true)
  assert.equal(pair.native.eventToPaint.meetsGate, true)
  assert.equal(pair.native.meets60FpsGate, true)
})

test('leaves short samples open and detects missing presentation intervals', () => {
  const input = fixture('native', 600, 4)
  input.startups.pop()
  input.events.pop()
  input.idle.collapsed = input.idle.collapsed.slice(0, 10)
  input.animations[1].framesMs.splice(25, 1)
  const metrics = summarizeDesktop(input)
  assert.equal(metrics.startup.meetsGate, null)
  assert.equal(metrics.eventToPaint.meetsGate, null)
  assert.equal(metrics.idle.collapsed.meetsCpuGate, null)
  assert.equal(metrics.animation[1].missedRefreshes, 1)
  assert.equal(metrics.meets60FpsGate, false)
})

test('a sustained 50 fps capture fails even when no whole refresh can be counted in a single gap', () => {
  const input = fixture('native', 600, 4)
  for (const run of input.animations) {
    run.framesMs = Array.from({ length: 100 }, (_, index) => index * 20)
  }
  const metrics = summarizeDesktop(input)
  assert.equal(metrics.animation[0].averageFps, 50)
  assert.equal(metrics.animation[0].missedRefreshes, 0)
  assert.equal(metrics.animation[0].offCadenceIntervals, 99)
  assert.equal(metrics.meets60FpsGate, false)
})

test('an isolated late frame fails even when average cadence still clears the floor', () => {
  const input = fixture('native', 600, 4)
  const frames = input.animations[0].framesMs
  frames[25] += 1
  const metrics = summarizeDesktop(input)
  assert.ok(metrics.animation[0].averageFps >= 59.9)
  assert.equal(metrics.animation[0].missedRefreshes, 0)
  assert.equal(metrics.animation[0].offCadenceIntervals, 2)
  assert.equal(metrics.meets60FpsGate, false)
})

test('short clips and sparse samples leave individual animation scenarios unverified', () => {
  const input = fixture('native', 600, 4)
  for (const timestamps of [[0, 16.667], [0, 20, 40, 60], [0, 300, 600, 900, 1200]]) {
    input.animations[2].framesMs = timestamps
    assert.equal(summarizeDesktop(input).meets60FpsGate, null)
  }

  // Sixty intervals alone do not prove a full second of active presentation.
  input.animations[2].framesMs = Array.from({ length: 61 }, (_, index) => index * 16)
  assert.equal(summarizeDesktop(input).meets60FpsGate, null)

  const shortRun = { ...input.animations[2], framesMs: [0, 1000 / 60] }
  input.animations.splice(2, 1, ...Array.from({ length: 61 }, () => shortRun))
  const metrics = summarizeDesktop(input)
  assert.equal(metrics.animationCoverage[2].intervals, 0)
  assert.equal(metrics.meets60FpsGate, null)
})

test('nominal 59.94 Hz with rounded timestamps passes across repeated active clips', () => {
  const input = fixture('native', 600, 4)
  input.animations = input.animations.flatMap(({ scenario }) => Array.from({ length: 6 }, (_, clip) => ({
    scenario, refreshHz: 59.94,
    framesMs: Array.from({ length: 11 }, (_, index) => Math.round((clip * 5_000 + index * 1000 / 59.94) * 10) / 10),
  })))
  const metrics = summarizeDesktop(input)
  assert.deepEqual(metrics.animationCoverage.map(({ clips, intervals }) => [clips, intervals]), Array(4).fill([6, 60]))
  assert.ok(metrics.animationCoverage.every(({ elapsedMs }) => elapsedMs >= 1000 && elapsedMs < 1002))
  assert.equal(metrics.meets60FpsGate, true)
})

test('regular pacing just below the measured cadence floor fails', () => {
  const input = fixture('native', 600, 4)
  input.animations[1].framesMs = Array.from({ length: 100 }, (_, index) => index * 1000 / 59.8)
  const metrics = summarizeDesktop(input)
  assert.equal(metrics.animation[1].missedRefreshes, 0)
  assert.equal(metrics.meets60FpsGate, false)
})

test('rejects out-of-range refresh rates mixed with complete nominal evidence', () => {
  for (const refreshHz of [50, 59.899, 60.101, 120]) {
    const input = fixture('native', 600, 4)
    input.animations.push({
      scenario: 'panel-toggle',
      refreshHz,
      framesMs: Array.from({ length: 201 }, (_, index) => (index * 1000) / refreshHz),
    })
    assert.throws(() => summarizeDesktop(input), /Animation refresh rate must be within 59\.9–60\.1 Hz/)
  }
})

test('accepts mixed nominal clips at both inclusive refresh boundaries', () => {
  const input = fixture('native', 600, 4)
  for (const refreshHz of [59.9, 60.1]) {
    input.animations.push({
      scenario: 'panel-toggle',
      refreshHz,
      framesMs: Array.from({ length: 100 }, (_, index) => (index * 1000) / refreshHz),
    })
  }
  const metrics = summarizeDesktop(input)
  assert.equal(metrics.animationCoverage[0].clips, 3)
  assert.equal(metrics.meets60FpsGate, true)
})

test('rejects nonpersistent cohorts and unordered presentation pairs', () => {
  const input = fixture('native', 600, 4)
  input.events[0].presentMs = 1
  assert.throws(() => summarizeDesktop(input), /Invalid monotonic presentation pair/)
  input.events[0].presentMs = 60
  input.idle.collapsed[10].processCount = 3
  assert.throws(() => summarizeDesktop(input), /Inconsistent idle timeline/)
})

test('macOS sampler counts only the synthetic launched process group', { skip: process.platform !== 'darwin' }, async () => {
  const child = spawn(process.execPath, [
    '-e',
    "const task = require('node:child_process').spawn('/bin/sleep', ['10']); task.once('spawn', () => console.log('ready'));",
  ], { detached: true, stdio: ['ignore', 'pipe', 'ignore'] })
  const closed = once(child, 'close')
  try {
    await Promise.race([
      once(child.stdout, 'data'),
      closed.then(() => { throw new Error('Synthetic group exited early') }),
    ])
    assert.equal(await realpath(executableForPid(child.pid)), await realpath(process.execPath))
    const samples = await sampleOwnedGroup(child.pid, { count: 3, intervalMs: 100 })
    assert.equal(samples.length, 3)
    assert.ok(samples.every((sample) => sample.processCount === 2 && sample.rssKiB > 0))
  } finally {
    try {
      process.kill(-child.pid, 'SIGTERM')
    } catch (error) {
      if (error.code !== 'ESRCH') throw error
    }
    await closed
  }
})
