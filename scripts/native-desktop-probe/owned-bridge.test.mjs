import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { createServer } from 'node:http'
import { test } from 'node:test'
import { monotonicMs } from '../native-baseline/measure.mjs'
import { connectOwnedBridge } from './owned-bridge.mjs'

const macOS = { skip: process.platform !== 'darwin' }
const body = JSON.stringify({ id: 'fixture-owned-connection-test' })

async function httpFixture(port = 0) {
  const receipts = []
  let connections = 0
  let bytes = 0
  const server = createServer(async (request, response) => {
    const chunks = []
    for await (const chunk of request) chunks.push(chunk)
    receipts.push({
      method: request.method, path: request.url, host: request.headers.host,
      body: Buffer.concat(chunks).toString(),
    })
    response.writeHead(202).end()
  })
  server.on('connection', (socket) => {
    connections++
    socket.on('data', (chunk) => { bytes += chunk.length })
  })
  server.listen(port, '127.0.0.1')
  await once(server, 'listening', { signal: AbortSignal.timeout(3_000) })
  return {
    receipts,
    port: server.address().port,
    connections: () => connections,
    bytes: () => bytes,
    close: () => new Promise((resolve, reject) => {
      server.close((error) => error ? reject(error) : resolve())
      server.closeAllConnections()
    }),
  }
}

test('a fake listener in another fixture process receives neither a connection nor data', macOS, async () => {
  const child = spawn(process.execPath, ['-e', `
    const { createServer } = require('node:net')
    let connections = 0
    let bytes = 0
    const server = createServer(socket => {
      connections++
      socket.on('data', chunk => { bytes += chunk.length })
    }).listen(0, '127.0.0.1', () => process.send(server.address().port))
    process.on('message', () => process.send({ connections, bytes }))
  `], { stdio: ['ignore', 'ignore', 'inherit', 'ipc'] })
  const exited = once(child, 'exit')
  try {
    const [port] = await once(child, 'message', { signal: AbortSignal.timeout(3_000) })
    await assert.rejects(
      connectOwnedBridge(port, process.pid, () => assert.fail('unexpected ownership check')),
      /Fixture port is not owned/,
    )
    const receipt = once(child, 'message', { signal: AbortSignal.timeout(3_000) })
    child.send('receipt')
    const [counts] = await receipt
    assert.deepEqual(counts, { connections: 0, bytes: 0 })
  } finally {
    child.kill()
    await exited
  }
})

test('a verified single-use socket starts timing after ownership verification', macOS, async () => {
  const server = await httpFixture()
  try {
    let verifiedAt
    const post = await connectOwnedBridge(server.port, process.pid, () => {
      verifiedAt = monotonicMs()
      return true
    })
    const { startMs, accepted } = post(body)
    assert.ok(startMs >= verifiedAt)
    assert.ok(await accepted >= startMs)
    assert.throws(() => post(body), /Verified fixture socket is no longer available/)
    assert.equal(server.connections(), 1)
    assert.deepEqual(server.receipts, [{
      method: 'POST', path: '/ingest', host: `127.0.0.1:${server.port}`, body,
    }])
  } finally {
    await server.close()
  }
})

test('an established socket whose process identity changed gets no HTTP bytes', macOS, async () => {
  const server = await httpFixture()
  try {
    let identityChecked = false
    await assert.rejects(connectOwnedBridge(server.port, process.pid, () => {
      identityChecked = true
      return false
    }), /Fixture bridge did not own the established TCP connection/)
    assert.equal(identityChecked, true)
    assert.equal(server.connections(), 1)
    assert.equal(server.bytes(), 0)
    assert.deepEqual(server.receipts, [])
  } finally {
    await server.close()
  }
})

test('a stale verified socket never reconnects to a replacement on the same port', macOS, async () => {
  const original = await httpFixture()
  let post
  try {
    post = await connectOwnedBridge(original.port, process.pid, () => true)
  } finally {
    await original.close()
  }
  const replacement = await httpFixture(original.port)
  try {
    await assert.rejects(async () => post(body).accepted)
    assert.deepEqual(original.receipts, [])
    assert.equal(original.bytes(), 0)
    assert.equal(replacement.connections(), 0)
    assert.equal(replacement.bytes(), 0)
    assert.deepEqual(replacement.receipts, [])
  } finally {
    await replacement.close()
  }
})
