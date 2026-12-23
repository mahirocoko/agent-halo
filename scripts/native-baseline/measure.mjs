import { execFileSync } from 'node:child_process'
import { setTimeout as delay } from 'node:timers/promises'

export const monotonicMs = () => Number(process.hrtime.bigint()) / 1e6

export function executableForPid(pid) {
  if (process.platform !== 'darwin' || !Number.isSafeInteger(pid) || pid < 2) {
    throw new Error('Executable attribution requires a valid macOS PID')
  }
  const query = [
    'import ctypes, os, sys',
    'path = ctypes.create_string_buffer(4096)',
    'libproc = ctypes.CDLL("/usr/lib/libSystem.B.dylib")',
    'if libproc.proc_pidpath(int(sys.argv[1]), path, len(path)) <= 0: sys.exit(1)',
    'print(os.fsdecode(path.value))',
  ].join('\n')
  return execFileSync('rtk', ['proxy', '/usr/bin/python3', '-I', '-c', query, String(pid)], { encoding: 'utf8' }).trim()
}

export function quantile(values, fraction) {
  if (values.length === 0) return null
  const ordered = [...values].sort((a, b) => a - b)
  return ordered[Math.ceil(ordered.length * fraction) - 1]
}

function cpuMilliseconds(value) {
  if (!/^(?:\d+:){1,2}\d+(?:\.\d+)?$/.test(value)) throw new Error('Unexpected macOS ps CPU time format')
  return value.split(':').reduce((total, field) => total * 60 + Number(field), 0) * 1000
}

function processGroup(group, helpers) {
  const lines = execFileSync('rtk', ['proxy', '/bin/ps', '-axo', 'pid=,pgid=,rss=,time=,lstart='], { encoding: 'utf8' })
  const members = new Map()
  for (const line of lines.trim().split('\n')) {
    const [pidText, groupText, rssText, timeText, ...startedAt] = line.trim().split(/\s+/)
    const pid = Number(pidText)
    if (Number(groupText) !== group && !helpers.includes(pid)) continue
    members.set(pid, { rssKiB: Number(rssText), cpuMs: cpuMilliseconds(timeText), start: startedAt.join(' ') })
  }
  if (!members.has(group) || helpers.some((pid) => !members.has(pid)))
    throw new Error('Measured process group or attributed helper exited')
  return members
}

export async function sampleOwnedGroup(group, { count, intervalMs, helpers = [] }) {
  if (process.platform !== 'darwin') throw new Error('Native group sampling requires macOS ps')
  if (
    !Number.isSafeInteger(group) ||
    group < 2 ||
    !Number.isSafeInteger(count) ||
    count < 2 ||
    !Number.isFinite(intervalMs) ||
    intervalMs <= 0 ||
    helpers.some((pid) => !Number.isSafeInteger(pid) || pid < 2)
  )
    throw new Error('Invalid process sample configuration')

  const samples = []
  let previous = null
  const startAt = monotonicMs()
  for (let index = 0; index < count; index++) {
    if (index !== 0) await delay(Math.max(0, startAt + index * intervalMs - monotonicMs()))
    const now = monotonicMs()
    const members = processGroup(group, helpers)
    if (
      previous &&
      (previous.size !== members.size ||
        [...members].some(
          ([pid, member]) =>
            !previous.has(pid) || member.start !== previous.get(pid).start || member.cpuMs < previous.get(pid).cpuMs,
        ))
    )
      throw new Error('Process membership or CPU counters changed during the idle window')
    let rssKiB = 0
    let cpuMs = 0
    for (const member of members.values()) {
      rssKiB += member.rssKiB
      cpuMs += member.cpuMs
    }
    samples.push({ elapsedMs: now - startAt, rssKiB, cpuMs, processCount: members.size })
    previous = members
  }
  return samples
}

export function idleMetrics(samples) {
  if (samples.length < 2) return null
  const first = samples[0]
  const last = samples.at(-1)
  const rss = samples.map(({ rssKiB }) => rssKiB).sort((a, b) => a - b)
  const middle = Math.floor(rss.length / 2)
  return {
    samples: samples.length,
    elapsedMs: last.elapsedMs - first.elapsedMs,
    processes: first.processCount,
    medianRssKiB: rss.length % 2 ? rss[middle] : (rss[middle - 1] + rss[middle]) / 2,
    oneCoreCpuPercent: ((last.cpuMs - first.cpuMs) * 100) / (last.elapsedMs - first.elapsedMs),
  }
}
