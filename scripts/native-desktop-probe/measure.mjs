import { spawn } from 'node:child_process'
import { EventEmitter } from 'node:events'
import { mkdir, mkdtemp, realpath, writeFile } from 'node:fs/promises'
import { basename, join, relative } from 'node:path'
import { createInterface } from 'node:readline'
import { setTimeout as delay } from 'node:timers/promises'
import { executableForPid, monotonicMs, quantile } from '../native-baseline/measure.mjs'
import { summarizeDesktop } from '../native-baseline/desktop-evidence.mjs'
import { repository, run } from '../native-baseline/scratch.mjs'

import { writeJson } from './build.mjs'
import { connectOwnedBridge, fixturePort, ownsListener } from './owned-bridge.mjs'

const baselineCli = join(repository, 'scripts/native-baseline/desktop-evidence.mjs')

function members(group) {
  return run('/bin/ps', ['-axo', 'pid=,pgid=,ppid=,stat=,lstart=']).trim().split('\n')
    .map((line) => line.trim().split(/\s+/))
    .filter(([, pgid, , state]) => Number(pgid) === group && !state.startsWith('Z'))
    .map(([pid, , ppid, , ...start]) => ({ pid: Number(pid), ppid: Number(ppid), start: start.join(' ') }))
    .sort((left, right) => left.pid - right.pid)
}

async function inventory(fixture) {
  const result = []
  for (const entry of members(fixture.pid)) {
    let executable
    try {
      executable = await realpath(executableForPid(entry.pid))
    } catch (error) {
      if (!members(fixture.pid).some(({ pid }) => pid === entry.pid)) continue
      throw error
    }
    result.push({ ...entry, executable: relative(fixture.directory, executable) })
  }
  return result
}

async function waitFor(predicate, timeoutMs, description) {
  const deadline = monotonicMs() + timeoutMs
  do {
    const value = await predicate()
    if (value) return value
    await delay(100)
  } while (monotonicMs() < deadline)
  throw new Error(`Timed out waiting for ${description}`)
}

async function launch(directory, bundle, mode) {
  const profile = await mkdtemp(join(directory, `${mode}-profile-`))
  const tmp = join(profile, 'tmp')
  await mkdir(tmp, { mode: 0o700 })
  const env = { HOME: profile, CFFIXED_USER_HOME: profile, TMPDIR: tmp, PATH: '/usr/bin:/bin' }
  if (mode !== 'sweep') env.HALO_DESKTOP_PROBE = mode
  const startedMs = monotonicMs()
  const child = spawn(bundle.binary, ['--smoke', '--bridge', bundle.bridge], {
    cwd: profile, env, detached: true, stdio: ['ignore', 'pipe', 'pipe'],
  })
  const lines = []
  let stderr = ''
  let ended
  const changed = new EventEmitter()
  createInterface({ input: child.stdout }).on('line', (line) => {
    lines.push({ line, observedMs: monotonicMs() })
    changed.emit('update')
  })
  child.stderr.setEncoding('utf8').on('data', (text) => { stderr += text })
  child.once('error', (error) => {
    ended = { error: error.message }
    changed.emit('update')
  })
  child.once('close', (code, signal) => {
    ended ??= { code, signal }
    changed.emit('update')
  })

  function when(read, timeoutMs, description) {
    return new Promise((resolve, reject) => {
      function settle(value, error) {
        changed.removeListener('update', check)
        clearTimeout(timeout)
        if (error) reject(error)
        else resolve(value)
      }
      function check() {
        const value = read()
        if (value) settle(value)
        else if (ended) settle(undefined, new Error(`Fixture exited before ${description}: ${stderr}`))
      }
      const timeout = setTimeout(() => settle(undefined, new Error(`Timed out waiting for ${description}`)), timeoutMs)
      changed.on('update', check)
      check()
    })
  }

  return {
    directory, profile, pid: child.pid, startedMs,
    line: (prefix, timeoutMs = 10_000) => when(
      () => lines.find(({ line }) => line === prefix || line.startsWith(prefix + ' ')), timeoutMs, prefix,
    ),
    delayUntilExit: (timeoutMs = 5_000) => when(() => ended, timeoutMs, 'clean fixture exit'),
    async close() {
      try {
        if (child.pid && members(child.pid).length) {
          try { process.kill(-child.pid, 'SIGTERM') } catch (error) {
            if (error.code !== 'ESRCH') throw error
          }
          try {
            await waitFor(() => !members(child.pid).length, 2_000, 'owned group shutdown')
          } catch {
            try { process.kill(-child.pid, 'SIGKILL') } catch (error) {
              if (error.code !== 'ESRCH') throw error
            }
            await waitFor(() => !members(child.pid).length, 2_000, 'owned group cleanup')
          }
        }
      } finally {
        await writeJson(join(profile, 'app.json'), { startedMs, lines, stderr, ended })
      }
    },
  }
}

async function expectCleanExit(fixture, timeoutMs) {
  const result = await fixture.delayUntilExit(timeoutMs)
  if (result.code !== 0) throw new Error(`AppKit fixture failed. See ${fixture.profile}/app.json`)
  if (members(fixture.pid).length) throw new Error('Owned helpers lingered after clean fixture exit')
}

function portFrom({ line }) {
  return fixturePort(Number(line.split(' ').at(-1)))
}

async function bridgeOwner(fixture, bundle) {
  const expected = relative(fixture.directory, bundle.bridge)
  const group = await inventory(fixture)
  const supervisor = group.find(({ ppid, executable }) => ppid === fixture.pid && executable === expected)
  const server = group.find(({ ppid, executable }) => ppid === supervisor?.pid && executable === expected)
  return server ? { supervisor, server } : null
}

async function ingest(fixture, bundle, owner, port, id, type, data) {
  const expected = JSON.stringify(owner)
  const post = await connectOwnedBridge(port, owner.server.pid, async () =>
    JSON.stringify(await bridgeOwner(fixture, bundle)) === expected)
  return post(JSON.stringify({
    version: 2, id, type, data,
    timestamp: new Date().toISOString(), conversationId: 'native-app-smoke', cwd: '/fixture/native-shell',
  }))
}

async function collectIdle(fixture, bundle, name) {
  const start = await fixture.line(`probe idle ${name} start`, 20_000)
  const before = await inventory(fixture)
  const requestFile = join(fixture.profile, `${name}-idle-request.json`)
  await writeJson(requestFile, {
    isolatedFixture: true,
    pid: fixture.pid, fixtureRoot: fixture.directory, binary: bundle.binary, attributedHelpers: [],
  })
  // The stock CLI owns process identity and cumulative CPU validation.
  const samples = await new Promise((resolve, reject) => {
    const sampler = spawn('rtk', ['proxy', process.execPath, baselineCli, 'collect-idle', requestFile], {
      stdio: ['ignore', 'pipe', 'pipe'],
      signal: AbortSignal.timeout(75_000),
    })
    let output = ''
    let stderr = ''
    sampler.stdout.setEncoding('utf8').on('data', (text) => { output += text })
    sampler.stderr.setEncoding('utf8').on('data', (text) => { stderr += text })
    sampler.once('error', reject)
    sampler.once('close', (code) => {
      if (code !== 0) reject(new Error(`Baseline idle collector failed: ${stderr}`))
      else {
        try { resolve(JSON.parse(output)) } catch (error) { reject(error) }
      }
    })
  })
  const collectedMs = monotonicMs()
  const after = await inventory(fixture)
  const end = await fixture.line(`probe idle ${name} end`, 10_000)
  const records = { start, end, collectedMs, before, after, samples }
  await writeJson(join(fixture.profile, `${name}-idle.json`), records)
  if (end.observedMs <= collectedMs || JSON.stringify(before) !== JSON.stringify(after)
    || samples.some(({ processCount }) => processCount !== before.length)) {
    throw new Error(`Incomplete or changed ownership during ${name} idle`)
  }
  return samples
}

function timings(rows, endKey) {
  const values = rows.map((row) => row[endKey] - row.startMs)
  return {
    samples: rows.length, minMs: Math.min(...values), p50Ms: quantile(values, 0.5),
    p95Ms: quantile(values, 0.95), maxMs: Math.max(...values),
  }
}

export async function measure(directory, bundle, sourceSha256, collectMeasurements = measureTimings) {
  // The interaction sweep runs with the original smoke driver and inert hardware backends.
  const sweep = await launch(directory, bundle, 'sweep')
  const observed = new Map()
  let scans = 0
  let sweepError = null
  try {
    const outcome = sweep.delayUntilExit(30_000)
    // Attach a rejection handler immediately, while observing executable ownership.
    outcome.catch(() => {})
    const start = monotonicMs()
    while (monotonicMs() - start < 30_000) {
      if (await Promise.race([outcome, delay(150).then(() => false)])) break
      for (const member of await inventory(sweep)) observed.set(member.pid, member)
      scans++
    }
    await expectCleanExit(sweep)
    await sweep.line('PASS integrated native AppKit smoke')
  } catch (error) {
    sweepError = error.message
    console.error(`Smoke sweep ended with an error: ${sweepError}`)
  } finally {
    await sweep.close()
    await writeJson(join(directory, 'sweep-processes.json'), {
      passed: sweepError === null, error: sweepError, profile: basename(sweep.profile), scans,
      processes: [...observed.values()],
    })
  }

  await collectMeasurements(directory, bundle, sourceSha256)
  if (sweepError !== null) {
    throw new Error(`Integrated AppKit smoke sweep failed: ${sweepError}`)
  }
}

async function measureTimings(directory, bundle, sourceSha256) {
  const startupRows = []
  for (let index = 0; index < 20; index++) {
    const fixture = await launch(directory, bundle, 'startup')
    try {
      const ready = await fixture.line('probe ready')
      await expectCleanExit(fixture)
      startupRows.push({ startMs: fixture.startedMs, readyMs: ready.observedMs, profile: basename(fixture.profile) })
    } finally {
      await fixture.close()
    }
  }
  await writeJson(join(directory, 'startup-proxy.json'), {
    method: 'Node direct spawn request to received first main-loop callback with a visible passive collapsed notch',
    ...timings(startupRows, 'readyMs'), rows: startupRows,
  })

  const fixture = await launch(directory, bundle, 'full')
  try {
    const seedPort = portFrom(await fixture.line('probe seed'))
    const owner = await waitFor(async () => {
      const candidate = await bridgeOwner(fixture, bundle)
      return candidate && ownsListener(seedPort, candidate.server.pid) && candidate
    }, 7_000, 'owned loopback listener')
    const seed = await ingest(fixture, bundle, owner, seedPort, 'fixture-idle-seed', 'tool_start', {
      toolName: 'fixture-tool', argKeys: [],
    })
    await seed.accepted
    const collapsed = await collectIdle(fixture, bundle, 'collapsed')
    const panel = await collectIdle(fixture, bundle, 'panel')
    const evidence = {
      schemaVersion: 1, build: 'native', isolatedFixture: true,
      sourceSha256,
      binarySha256: bundle.manifest.files.find(({ path }) => path === 'Contents/MacOS/halo-app').sha256,
      comparisonKey: 'native-only-synthetic-appkit-sessions-with-owned-rust-bridge',
      idle: { collapsed, panel },
      startups: [], events: [], animations: [],
    }
    await writeJson(join(directory, 'idle-evidence.json'), evidence)
    await writeJson(join(directory, 'idle-summary.json'), summarizeDesktop(evidence))

    const port = portFrom(await fixture.line('probe events'))
    if (port !== seedPort) throw new Error('Event fixture bridge port changed')
    const rows = []
    for (let index = 1; index <= 100; index++) {
      // Spread arrivals across the app's 100 ms projection timer.
      if (index > 1) await delay((index * 37) % 100)
      const id = `fixture-latency-${String(index).padStart(3, '0')}`
      const attention = index % 2 === 1
      const sent = await ingest(
        fixture, bundle, owner, port, id, attention ? 'attention_requested' : 'turn_start',
        attention
          ? { hookEventName: 'AskUserQuestion', source: 'tool', kind: 'question', toolName: 'AskUserQuestion' }
          : { inputCount: 1 },
      )
      const [acceptedMs, observed] = await Promise.all([sent.accepted, fixture.line(`probe applied ${id}`, 3_000)])
      if (observed.line !== `probe applied ${id} ${attention ? 'Attention' : 'Working'}`) {
        throw new Error(`AppKit label did not match ${id}`)
      }
      rows.push({ id, startMs: sent.startMs, acceptedMs, appliedMs: observed.observedMs })
    }
    await expectCleanExit(fixture)
    await writeJson(join(directory, 'event-proxy.json'), {
      method: 'Driver POST /ingest request.end on the verified loopback TCP socket to received marker for matching replay ID and collapsed AppKit accessibility label',
      ...timings(rows, 'appliedMs'), rows,
    })
  } finally {
    await fixture.close()
  }
}
