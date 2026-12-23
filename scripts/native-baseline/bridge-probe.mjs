import { spawn } from 'node:child_process'
import { copyFile, mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import { dirname, join, relative } from 'node:path'
import { createInterface } from 'node:readline'
import { setTimeout as delay } from 'node:timers/promises'
import { idleMetrics, monotonicMs, quantile, sampleOwnedGroup } from './measure.mjs'
import { archiveLegacy, baseline, privateDirectory, repository, run, sha256 } from './scratch.mjs'

const directory = await privateDirectory('native-bridge-probe-')
const { source, tree, archiveSha256 } = await archiveLegacy(directory)
const bridgeRelative = 'apps/native/crates/halo-bridge'
const nativeSource = join(directory, 'native-bridge')
const target = join(directory, 'cargo-target')
const nativeInputs = run('git', ['ls-files', '--cached', '--others', '--exclude-standard', '-z', '--', bridgeRelative])
  .split('\0')
  .filter((path) => /\/(?:Cargo\.(?:lock|toml)|src\/.+\.rs)$/.test(path))
  .sort()
const artifacts = []
for (const path of nativeInputs) {
  const destination = join(nativeSource, relative(bridgeRelative, path))
  await mkdir(dirname(destination), { recursive: true })
  await copyFile(join(repository, path), destination)
  artifacts.push({ file: path, sha256: sha256(await readFile(destination)) })
}
run('cargo', ['build', '--release', '--locked', '--offline', '--target-dir', target], {
  cwd: nativeSource,
  stdio: ['ignore', 'ignore', 'inherit'],
})
const nativeBinary = join(target, 'release', 'halo-bridge')

async function unusedPort() {
  const socket = createServer()
  await new Promise((done, reject) => {
    socket.once('error', reject)
    socket.listen(0, '127.0.0.1', done)
  })
  const { port } = socket.address()
  await new Promise((done) => socket.close(done))
  if (port === 47621 || port === 47622) throw new Error('OS selected a reserved legacy port')
  return port
}

function readiness(child, port) {
  const lines = createInterface({ input: child.stdout })
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => settle(new Error('Owned bridge readiness timed out')), 5000)
    function settle(error) {
      clearTimeout(timer)
      child.off('exit', exited)
      lines.close()
      if (error) reject(error)
      else resolve(monotonicMs())
    }
    const exited = () => settle(new Error('Owned bridge exited before readiness'))
    child.once('error', settle)
    child.once('exit', exited)
    lines.on('line', (line) => {
      if (line.includes('Agent Halo standalone bridge running on') && line.endsWith(`127.0.0.1:${port}`)) settle()
    })
  })
}

async function eventLatencies(origin, count) {
  const signal = AbortSignal.timeout(15_000)
  const stream = await fetch(`${origin}/events`, { signal })
  if (!stream.ok || !stream.body) throw new Error('Owned bridge rejected the event stream')
  const reader = stream.body.pipeThrough(new TextDecoderStream()).getReader()
  let buffered = ''
  const latencies = []
  try {
    for (let index = 0; index < count; index++) {
      const id = `fixture-transition-${index}`
      const startedAt = monotonicMs()
      const posted = fetch(`${origin}/ingest`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          version: 2,
          id,
          type: index % 2 ? 'turn_complete' : 'turn_start',
          timestamp: new Date().toISOString(),
          agentId: 'fixture-agent',
          conversationId: 'fixture-conversation',
          cwd: '/fixtures/workspaces/atlas',
          data: index % 2 ? { source: 'hook', hookEventName: 'Stop' } : { inputCount: 1 },
        }),
        signal,
      })
      // Consume both sides together so a rejection on either request is observed.
      const [, arrivedAt] = await Promise.all([
        posted.then(async (response) => {
          await response.arrayBuffer()
          if (response.status !== 202) throw new Error('Owned bridge rejected a fixture event')
        }),
        (async () => {
          for (;;) {
            const boundary = buffered.indexOf('\n\n')
            if (boundary < 0) {
              const next = await reader.read()
              if (next.done) throw new Error('Owned bridge stream ended early')
              buffered += next.value
              continue
            }
            const frame = buffered.slice(0, boundary)
            buffered = buffered.slice(boundary + 2)
            const data = frame.split('\n').find((line) => line.startsWith('data: '))
            if (data && JSON.parse(data.slice(6)).id === id) return monotonicMs()
          }
        })(),
      ])
      latencies.push(arrivedAt - startedAt)
    }
  } finally {
    await reader.cancel().catch(() => {})
  }
  return { count, p50Ms: quantile(latencies, 0.5), p95Ms: quantile(latencies, 0.95), maxMs: Math.max(...latencies) }
}

async function measure(name, executable, argumentsFor) {
  const profile = join(directory, name)
  const mods = join(profile, '.letta', 'mods')
  await mkdir(mods, { recursive: true, mode: 0o700 })
  const startups = []
  let idle
  let transit
  try {
    for (let index = 0; index < 5; index++) {
      const port = await unusedPort()
      const startedAt = monotonicMs()
      const child = spawn(executable, argumentsFor(port, mods), {
        cwd: profile,
        detached: true,
        stdio: ['pipe', 'pipe', 'ignore'],
        env: { HOME: profile, TMPDIR: profile, PATH: '/usr/bin:/bin', LANG: 'C', TZ: 'UTC' },
      })
      const closed = new Promise((done) => child.once('close', done))
      child.stdin.on('error', () => {})
      try {
        startups.push((await readiness(child, port)) - startedAt)
        if (index === 4) {
          transit = await eventLatencies(`http://127.0.0.1:${port}`, 100)
          await delay(1000)
          idle = idleMetrics(await sampleOwnedGroup(child.pid, { count: 11, intervalMs: 1000 }))
        }
      } finally {
        child.stdin.end()
        const ended = await Promise.race([closed.then(() => true), delay(2000, false, { ref: false })])
        if (!ended) {
          child.kill('SIGTERM')
          const terminated = await Promise.race([closed.then(() => true), delay(2000, false, { ref: false })])
          if (!terminated) {
            child.kill('SIGKILL')
            await closed
          }
        }
      }
    }
  } finally {
    await rm(profile, { recursive: true, force: true })
  }
  return {
    name,
    startupReady: { count: startups.length, runsMs: startups, p50Ms: quantile(startups, 0.5) },
    idle,
    driverPostToSse: transit,
  }
}

const legacyEntry = join(source, 'adapters/bridge/agent-halo-bridge.mjs')
const result = {
  schemaVersion: 1,
  workload: 'isolated standalone bridge only',
  system: {
    macOS: run('/usr/bin/sw_vers', ['-productVersion']).trim(),
    architecture: process.arch,
    node: process.version,
  },
  legacy: {
    baseline,
    tree,
    archiveSha256,
    scriptSha256: sha256(await readFile(legacyEntry)),
    ...(await measure('legacy-bridge', process.execPath, (port) => [
      legacyEntry,
      '--port',
      String(port),
      '--parent-stdio',
    ])),
  },
  native: {
    sourceSha256: sha256(JSON.stringify(artifacts)),
    artifacts,
    binarySha256: sha256(await readFile(nativeBinary)),
    rustc: run('rustc', ['--version']).trim(),
    ...(await measure('rust-bridge', nativeBinary, (port, mods) => [
      'serve',
      '--mod-dir',
      mods,
      '--port',
      String(port),
      '--parent-stdio',
    ])),
  },
}
await writeFile(join(directory, 'metrics.json'), `${JSON.stringify(result, null, 2)}\n`)
console.log(relative(repository, join(directory, 'metrics.json')))
