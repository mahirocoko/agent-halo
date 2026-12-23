import { once } from 'node:events'
import { request } from 'node:http'
import { connect } from 'node:net'
import { setTimeout as delay } from 'node:timers/promises'
import { monotonicMs } from '../native-baseline/measure.mjs'
import { run } from '../native-baseline/scratch.mjs'

const host = '127.0.0.1'

export function fixturePort(value) {
  if (!Number.isInteger(value) || value < 1024 || value > 65535 || value === 47621) {
    throw new Error('Invalid fixture-only bridge port')
  }
  return value
}

function socketRecords(port, pid) {
  if (!Number.isSafeInteger(pid) || pid < 2) throw new Error('Invalid fixture bridge PID')
  let listing
  try {
    listing = run('/usr/sbin/lsof', [
      '-nP', '-S', '2', '-F0pfnT', '-a', '-p', String(pid), `-iTCP:${fixturePort(port)}`,
    ], { timeout: 3_000 })
  } catch {
    return []
  }
  const records = []
  let owner
  for (const line of listing.split('\n')) {
    const fields = line.split('\0')
    if (line.startsWith('p')) {
      owner = Number(fields[0].slice(1))
    } else if (owner === pid && line.startsWith('f')) {
      records.push({
        endpoint: fields.find((field) => field.startsWith('n'))?.slice(1),
        state: fields.find((field) => field.startsWith('TST='))?.slice(4),
      })
    }
  }
  return records
}

function hasSocket(records, endpoint, state) {
  return records.some((record) => record.endpoint === endpoint && record.state === state)
}

export function ownsListener(port, pid) {
  fixturePort(port)
  return hasSocket(socketRecords(port, pid), `${host}:${port}`, 'LISTEN')
}

function isLive(socket) {
  return !socket.destroyed && !socket.readableEnded && socket.readable && socket.writable
}

export async function connectOwnedBridge(port, pid, verifyOwner) {
  fixturePort(port)
  const remote = `${host}:${port}`
  if (!ownsListener(port, pid)) throw new Error('Fixture port is not owned by this app’s bridge')
  const socket = connect({ host, port, family: 4 })
  // An error may arrive after verification and before HTTP attaches its listener.
  socket.on('error', () => {})
  try {
    await once(socket, 'connect', { signal: AbortSignal.timeout(1_000) })
    if (socket.remoteAddress !== host || socket.remotePort !== port || socket.localAddress !== host) {
      throw new Error('Unexpected fixture TCP endpoint')
    }
    const reverse = `${remote}->${host}:${socket.localPort}`
    const deadline = monotonicMs() + 1_000
    do {
      const records = socketRecords(port, pid)
      if (!hasSocket(records, remote, 'LISTEN') || !isLive(socket)) break
      if (hasSocket(records, reverse, 'ESTABLISHED')) {
        if (!await verifyOwner() || !isLive(socket)) break
        return requestOnSocket(socket, port)
      }
      // The handshake can complete before the server accepts the TCP socket.
      await delay(25)
    } while (monotonicMs() < deadline)
    throw new Error('Fixture bridge did not own the established TCP connection')
  } catch (error) {
    socket.destroy()
    throw error
  }
}

function requestOnSocket(socket, port) {
  let used = false
  return (body) => {
    if (used || !isLive(socket)) {
      socket.destroy()
      throw new Error('Verified fixture socket is no longer available')
    }
    used = true
    const { promise, resolve, reject } = Promise.withResolvers()
    const req = request({
      host, port, path: '/ingest', method: 'POST',
      // This bypasses pooled connections. A failed request cannot reconnect.
      createConnection: () => socket,
      headers: {
        'Content-Type': 'application/json',
        'Content-Length': Buffer.byteLength(body),
        Connection: 'close',
      },
      signal: AbortSignal.timeout(3_000),
    }, (response) => {
      response.on('error', reject)
      response.on('end', () => {
        if (response.statusCode === 202) resolve(monotonicMs())
        else reject(new Error(`Fixture ingest returned ${response.statusCode}`))
      })
      response.resume()
    })
    req.on('error', reject)
    const accepted = promise.finally(() => socket.destroy())
    const startMs = monotonicMs()
    req.end(body)
    return { startMs, accepted }
  }
}
