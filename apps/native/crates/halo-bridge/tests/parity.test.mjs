import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { setTimeout as delay } from 'node:timers/promises'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../../../../../', import.meta.url))
const binary = resolve(process.env.HALO_BRIDGE_TEST_BINARY ?? fileURLToPath(new URL('../target/debug/halo-bridge', import.meta.url)))
const testOptions = { timeout: 15_000 }
const secret = 'synthetic-content-omitted'

function processFixture(t, command, args, options) {
  const child = spawn(command, args, { cwd: root, stdio: ['pipe', 'pipe', 'pipe'], ...options })
  const streams = { out: '', err: '' }
  child.stdout.setEncoding('utf8').on('data', chunk => { streams.out += chunk })
  child.stderr.setEncoding('utf8').on('data', chunk => { streams.err += chunk })
  child.stdin.on('error', () => {})
  const exit = once(child, 'close')
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL')
    await exit
  })
  const result = async () => {
    const [code, signal] = await exit
    assert.equal(code, 0, streams.err || signal || streams.out)
    return streams.out
  }
  return { child, result, exit, streams, async close() { child.stdin.end(); return result() } }
}

async function fixture(t) {
  const home = await mkdtemp(join(tmpdir(), 'halo-native-parity-'))
  t.after(() => rm(home, { recursive: true, force: true }))
  const dir = join(home, '.letta', 'mods')
  await mkdir(dir, { recursive: true })
  return { dir, home, env: { ...process.env, HOME: home }, log: join(dir, 'agent-halo.events.ndjson'), config: join(dir, 'agent-halo.config.json'), token: join(dir, 'agent-halo.ingest-token') }
}

function serve(t, f, args = ['--port', '0']) {
  const process = processFixture(t, binary, ['serve', '--mod-dir', f.dir, '--parent-stdio', ...args])
  const lines = createInterface({ input: process.child.stdout })
  const port = Promise.race([
    once(lines, 'line').then(([line]) => Number(line.match(/127\.0\.0\.1:(\d+)$/)?.[1])),
    process.exit.then(([code]) => assert.fail(`bridge exited before binding (${code})`)),
  ]).then(value => {
    assert.ok(value > 0 && value !== 47621)
    return value
  })
  return { ...process, port }
}

function url(port, path) {
  assert.ok(port > 0 && port !== 47621)
  return `http://127.0.0.1:${port}${path}`
}

function get(port, path) {
  return fetch(url(port, path), { signal: AbortSignal.timeout(1500) })
}

function post(port, path, data, token, raw = false) {
  return fetch(url(port, path), {
    method: 'POST',
    body: raw ? data : JSON.stringify(data),
    headers: { 'content-type': 'application/json', ...(token ? { 'x-agent-halo-token': token } : {}) },
    signal: AbortSignal.timeout(1500),
  })
}

async function snapshot(port) {
  return (await (await get(port, '/snapshot')).json()).recent
}

function envelope(type, conversationId, cwd, data = {}, extra = {}) {
  return {
    version: 2, id: `id:${type}:${conversationId}`, type, timestamp: new Date().toISOString(),
    conversationId, cwd, agentId: 'agent-native', model: 'synthetic-model',
    runtime: { sourcePid: 123, sourcePpid: null, sourceStartedAtMs: 1, sourceKind: 'lettaHost' },
    data, ...extra,
  }
}

async function hook(t, f, provider, event, input) {
  const args = ['hook', provider, '--mod-dir', f.dir, ...(event ? ['--event', event] : [])]
  const process = processFixture(t, binary, args, { env: f.env })
  process.child.stdin.end(JSON.stringify(input))
  const output = await process.result()
  return output ? JSON.parse(output) : null
}

async function listeningFixture(t, handler) {
  const server = createServer(handler)
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => {
    if (server.listening) {
      server.close()
      server.closeAllConnections()
    }
  })
  const port = server.address().port
  assert.notEqual(port, 47621)
  return { port, server }
}

async function configure(f, port, overrides = {}) {
  await writeFile(f.config, JSON.stringify({ host: '0.0.0.0', port, ...overrides }))
}

async function eventually(check) {
  for (let attempt = 0; attempt < 100; attempt++) {
    try {
      const value = await check()
      if (value) return value
    } catch {}
    await delay(30)
  }
  assert.fail('timed out waiting for fixture')
}

test('provider hooks emit v2 events over live SSE and preserve privacy and allow responses', testOptions, async t => {
  const f = await fixture(t)
  const bridge = serve(t, f)
  const port = await bridge.port
  await configure(f, port)
  const sse = await fetch(url(port, '/events'), { signal: AbortSignal.timeout(10_000) })
  assert.equal(sse.status, 200)
  assert.equal(sse.headers.get('x-accel-buffering'), 'no')
  assert.match(sse.headers.get('content-type'), /text\/event-stream/)
  assert.equal((await (await get(port, '/health')).json()).clients, 1)
  const reader = sse.body.pipeThrough(new TextDecoderStream()).getReader()
  assert.match((await reader.read()).value, /standalone bridge connected/)

  const a = { conversationId: 'agy-one', workspacePaths: ['/tmp/agy-fixture'], modelName: 'fixture-agy' }
  assert.deepEqual(await hook(t, f, 'agy', 'PreInvocation', { ...a, invocationNum: 0, prompt: secret }), {})
  assert.deepEqual(await hook(t, f, 'agy', 'PreToolUse', { ...a, toolCall: { name: 'Read', args: { z: secret, a: secret } } }), { decision: 'allow' })
  await hook(t, f, 'agy', 'PostToolUse', { ...a, toolCall: { name: 'Read' }, error: secret })
  await hook(t, f, 'agy', 'PostInvocation', a)
  await hook(t, f, 'agy', 'Stop', { ...a, terminationReason: 'done' })

  const c = { sessionId: 'cursor-one', workspace_roots: ['/tmp/cursor-fixture'], model_id: 'fixture-cursor' }
  await hook(t, f, 'cursor', 'sessionStart', c)
  await hook(t, f, 'cursor', 'beforeSubmitPrompt', { ...c, prompt: secret })
  assert.deepEqual(await hook(t, f, 'cursor', null, { ...c, hook_event_name: 'preToolUse', toolCall: { name: 'Read', args: { path: secret } } }), { permission: 'allow' })
  await hook(t, f, 'cursor', 'postToolUse', { ...c, tool_output: '💠' + secret, tool_call_id: 4 })
  await hook(t, f, 'cursor', 'postToolUseFailure', c)
  await hook(t, f, 'cursor', 'afterAgentResponse', { ...c, response: secret })
  await hook(t, f, 'cursor', 'stop', { ...c, status: 'error', error: secret })
  await hook(t, f, 'cursor', 'stop', { ...c, status: 'aborted' })
  await hook(t, f, 'cursor', 'stop', c)
  await hook(t, f, 'cursor', 'sessionEnd', c)
  assert.deepEqual(await hook(t, f, 'cursor', 'preToolUse', {}), { permission: 'allow' })

  const x = { session_id: 'codex-one', working_directory: '/tmp/codex-fixture', model_name: 'fixture-codex' }
  for (const [event, data] of [
    ['SessionStart', { source: 'resume' }], ['UserPromptSubmit', { prompt: secret }],
    ['PreToolUse', { toolName: 'Read', toolInput: { path: secret } }],
    ['PostToolUse', { toolName: 'Read', tool_output: secret }], ['PostToolUseFailure', { error: secret }],
    ['PreCompact', { trigger: 'auto' }], ['PostCompact', { trigger: 'auto' }],
    ['Stop', {}], ['Interrupt', {}], ['SessionEnd', { reason: 'quit' }],
  ]) assert.deepEqual(await hook(t, f, 'codex', event, { ...x, ...data }), {})

  const recent = await snapshot(port)
  assert.deepEqual(recent.slice(1).map(event => event.type), [
    'conversation_open', 'turn_start', 'tool_start', 'tool_end', 'turn_complete',
    'conversation_open', 'turn_start', 'tool_start', 'tool_end', 'tool_end', 'llm_end',
    'bridge_error', 'conversation_close', 'turn_complete', 'conversation_close',
    'conversation_open', 'turn_start', 'tool_start', 'tool_end', 'tool_end',
    'compact_start', 'compact_end', 'turn_complete', 'conversation_close', 'conversation_close',
  ])
  const starts = recent.filter(event => event.type === 'tool_start')
  assert.deepEqual(starts.map(event => event.conversationId), ['agy-one', 'cursor:cursor-one', 'codex:codex-one'])
  assert.deepEqual(starts.map(event => event.data.argKeys), [['a', 'z'], ['path'], ['path']])
  assert.deepEqual(starts.map(event => event.model), ['fixture-agy', 'fixture-cursor', 'fixture-codex'])
  assert.equal(recent.find(event => event.data?.toolCallId === 4).data.outputLength, secret.length + 2)
  assert.equal(new Set(recent.map(event => event.id)).size, recent.length)
  assert.ok(recent.every(event => event.version === 2 && typeof event.timestamp === 'string'))
  assert.ok(!JSON.stringify(recent).includes(secret))
  const log = (await readFile(f.log, 'utf8')).trim().split('\n').map(JSON.parse)
  assert.deepEqual(log, recent)

  let payload = ''
  while (!payload.includes(`"id":"${recent.at(-1).id}"`)) {
    const chunk = await reader.read()
    assert.equal(chunk.done, false)
    payload += chunk.value
  }
  const frames = payload.trim().split('\n\n').map(frame => {
    const [name, line] = frame.split('\n')
    const event = JSON.parse(line.slice('data: '.length))
    assert.equal(name, 'event: ' + event.type)
    return event
  })
  assert.deepEqual(frames, recent.slice(1))
  await bridge.close()
  assert.equal((await reader.read()).done, true)
})

test('HTTP limits, token trust, correlation and deduplication match bridge contracts', testOptions, async t => {
  const f = await fixture(t)
  const bridge = serve(t, f)
  const port = await bridge.port
  await configure(f, port)
  const health = await (await get(port, '/health')).json()
  assert.equal(health.name, 'agent-halo')
  assert.equal(health.mode, 'standalone')
  assert.equal(health.version, 2)
  assert.deepEqual(health.capabilities.sessionActions, { focusTerminal: false, endSession: false, dismissEnded: true })
  assert.deepEqual(Object.keys(health.capabilities.endpoints).sort(), ['health', 'hookAttention', 'hookStop', 'ingest', 'snapshot', 'sse'])
  assert.equal((await get(port, '/absent')).status, 404)
  const cors = await fetch(url(port, '/anywhere'), { method: 'OPTIONS' })
  assert.equal(cors.status, 204)
  assert.equal(cors.headers.get('access-control-allow-origin'), '*')
  assert.match(cors.headers.get('access-control-allow-headers'), /x-agent-halo-token/)
  assert.equal((await stat(f.token)).mode & 0o777, 0o600)
  const token = (await readFile(f.token, 'utf8')).trim()
  assert.match(token, /^[a-f\d]{64}$/i)
  assert.equal((await post(port, '/ingest', {})).status, 400)
  assert.equal((await post(port, '/ingest', { id: 'invalid', type: 'tool_start\nevent: forged' })).status, 400)
  assert.equal((await post(port, '/ingest', '{"id":', null, true)).status, 400)
  assert.equal((await post(port, '/hook/stop', 'x'.repeat(16_385), null, true)).status, 413)
  assert.equal((await post(port, '/ingest', envelope('tool_end', 'unicode', '/unicode', { value: '語'.repeat(6_000) }))).status, 202)

  const trusted = await post(port, '/ingest', envelope('turn_start', 'default', '/fallback'), token)
  assert.deepEqual(await trusted.json(), { ok: true, type: 'turn_start', runtimeTrusted: true })
  const untrusted = await post(port, '/ingest', envelope('turn_start', 'forged', '/foreign'), 'a'.repeat(64))
  assert.deepEqual(await untrusted.json(), { ok: true, type: 'turn_start', runtimeTrusted: false })
  for (const id of ['first', 'second']) await post(port, '/ingest', envelope('turn_start', id, '/shared'), token)
  await post(port, '/hook/attention', { hookId: 'ambiguous', cwd: '/shared', runtime: 'synthetic-forgery' })
  await post(port, '/hook/attention', { hookId: 'explicit', cwd: '/shared', conversationId: 'first' })
  await post(port, '/hook/attention', { hookId: 'explicit', cwd: '/shared', conversationId: 'second' })
  await post(port, '/hook/attention', { hookId: 'rapid', cwd: '/shared', conversationId: 'first' })
  await post(port, '/hook/attention', { cwd: '/shared', conversationId: 'first' })
  await post(port, '/hook/attention', { hookId: 'conflicting', cwd: '/wrong-cwd', conversationId: 'first' })
  await post(port, '/ingest', envelope('llm_end', 'first', '/shared', { stopReason: 'STOP' }), token)
  await hook(t, f, 'letta', null, { event_type: 'Notification', working_directory: '/shared', message: 'ordinary completion' })
  await post(port, '/ingest', envelope('turn_start', 'first', '/shared'), token)
  assert.equal(await hook(t, f, 'letta', null, { event_type: 'Notification', working_directory: '/shared', conversation_id: 'first', message: 'ask' }), null)
  await post(port, '/ingest', envelope('llm_end', 'delay', '/completed', { error: { message: 'synthetic' } }), token)
  await hook(t, f, 'letta', null, { event_type: 'Stop', working_directory: '/completed' })
  for (const id of ['gone-a', 'gone-b']) await post(port, '/ingest', envelope('turn_stop', id, '/both-finished'), token)
  await hook(t, f, 'letta', null, { event_type: 'Stop', working_directory: '/both-finished' })
  await hook(t, f, 'letta', null, { event_type: 'PermissionRequest', working_directory: '/only-hook', permission: { type: 'tool', raw: secret } })

  const recent = await snapshot(port)
  const attention = recent.filter(event => event.type === 'attention_requested')
  assert.deepEqual(attention.map(event => event.conversationId), [null, 'first', 'first', 'first', 'first', null])
  assert.deepEqual(attention.map(event => event.runtime?.sourcePid ?? null), [null, 123, 123, null, 123, null])
  assert.equal(attention[4].data.kind, 'question')
  assert.equal(attention[5].data.toolName, 'tool')
  assert.deepEqual(recent.filter(event => event.type === 'turn_complete').map(event => event.conversationId), ['delay', null])
  assert.equal(recent.find(event => event.id.endsWith(':default')).conversationId, 'agent:agent-native')
  assert.equal(recent.find(event => event.conversationId === 'forged').runtime, null)
  assert.ok(!(await readFile(f.log, 'utf8')).includes(token))
  assert.ok(!JSON.stringify(recent).includes(secret))
})

test('resumes the last 500 NDJSON rows and recovers a partial tail on the configured path', testOptions, async t => {
  const f = await fixture(t)
  const custom = join(f.home, 'custom.ndjson')
  const fixtureRows = Array.from({ length: 525 }, (_, i) => envelope('turn_complete', `row-${i}`, '/log'))
  await writeFile(custom, fixtureRows.map(row => JSON.stringify(row)).join('\n') + '\n{"partial":')
  const { server, port } = await listeningFixture(t, () => {})
  await new Promise(resolve => server.close(resolve))
  await configure(f, port, { logFile: custom })
  const bridge = serve(t, f, [])
  assert.equal(await bridge.port, port)
  const replay = await (await get(port, '/snapshot')).json()
  assert.equal(replay.replayIncomplete, true)
  const recent = replay.recent
  assert.equal(recent.length, 500)
  assert.equal(recent[0].conversationId, 'row-26')
  assert.equal(recent.at(-1).data.logFile, custom)
  assert.match(await readFile(custom, 'utf8'), /\{"partial":\n\{"agentId":null/)
  assert.equal((await post(port, '/ingest', envelope('turn_start', 'after', '/reload'))).status, 202)
  await bridge.close()
  const restart = serve(t, f, [])
  const restored = await snapshot(await restart.port)
  assert.equal(restored.length, 500)
  assert.ok(restored.some(event => event.conversationId === 'after'))
  assert.equal(restored[0].conversationId, 'row-28')
})

const lettaMod = new URL('../../../../../mods/agent-halo.js', import.meta.url).href

function legacyMod(t, f, label) {
  const script = `
    import activate from ${JSON.stringify(lettaMod)}
    const handlers = new Map()
    const dispose = activate({
      capabilities: { events: { lifecycle: true, turns: true, tools: true, compact: true, llm: true } },
      events: { on(type, handler) { handlers.set(type, handler); return () => handlers.delete(type) } },
      diagnostics: { report() {} },
    })
    const ctx = { cwd: '/tmp/legacy-mod', agent: { id: 'legacy-agent', name: 'Legacy Letta' }, conversation: { id: 'default' }, model: 'synthetic' }
    handlers.get('turn_start')({ agentId: 'legacy-agent', conversationId: 'default', input: [] }, ctx)
    console.log(${JSON.stringify(label)})
    process.stdin.resume()
    process.stdin.once('end', dispose)
  `
  return processFixture(t, process.execPath, ['--input-type=module', '--eval', script], { env: f.env })
}

test('reuses a real legacy Letta owner and starts native fallback after it releases the port', testOptions, async t => {
  const f = await fixture(t)
  const { server, port } = await listeningFixture(t, () => {})
  await new Promise(resolve => server.close(resolve))
  await configure(f, port)
  const external = legacyMod(t, f, 'legacy-ready')
  await eventually(async () => (await snapshot(port)).some(event => event.agentId === 'legacy-agent'))
  const originalToken = await readFile(f.token, 'utf8')
  const legacy = await (await get(port, '/health')).json()
  assert.equal(legacy.mode, undefined)
  const supervisor = processFixture(t, binary, ['supervise', '--mod-dir', f.dir, '--parent-stdio'])
  await delay(1100)
  assert.equal((await (await get(port, '/health')).json()).mode, undefined)
  assert.equal((await snapshot(port)).filter(event => event.type === 'bridge_ready').length, 1)
  assert.deepEqual(await hook(t, f, 'codex', 'SessionStart', { session_id: 'legacy-destination' }), {})
  await hook(t, f, 'letta', null, { event_type: 'PermissionRequest', working_directory: '/tmp/legacy-mod', tool_name: 'exec_command', message: secret })
  const before = await snapshot(port)
  assert.ok(before.some(event => event.conversationId === 'codex:legacy-destination'))
  const attention = before.find(event => event.type === 'attention_requested')
  assert.equal(attention.conversationId, 'agent:legacy-agent')
  assert.equal(attention.data.toolName, 'exec_command')
  assert.equal(attention.data.message, null)
  assert.ok(!(await readFile(f.log, 'utf8')).includes(secret))

  await external.close()
  await eventually(async () => (await (await get(port, '/health')).json()).mode === 'standalone')
  assert.equal(await readFile(f.token, 'utf8'), originalToken)
  const rehydrated = await snapshot(port)
  assert.equal(rehydrated.filter(event => event.type === 'bridge_ready').length, 2)
  assert.ok(rehydrated.some(event => event.conversationId === 'codex:legacy-destination'))
  await supervisor.close()
  await assert.rejects(get(port, '/health'))
})

test('accepts forwarded legacy Letta events and the original JS hook relay', testOptions, async t => {
  const f = await fixture(t)
  const bridge = serve(t, f)
  const port = await bridge.port
  await configure(f, port)
  const legacy = legacyMod(t, f, 'legacy-forwarding')
  const forwarded = await eventually(async () => (await snapshot(port)).find(event => event.type === 'turn_start' && event.agentId === 'legacy-agent'))
  assert.equal(forwarded.conversationId, 'agent:legacy-agent')
  assert.equal(forwarded.runtime.sourceKind, 'lettaHost')
  assert.equal(forwarded.runtime.sourcePid, legacy.child.pid)
  const jsHook = processFixture(t, process.execPath, ['hooks/agent-halo-hook.mjs'], { env: f.env })
  jsHook.child.stdin.end(JSON.stringify({ event_type: 'Stop', working_directory: '/tmp/legacy-mod' }))
  assert.equal(await jsHook.result(), '')
  const stopped = (await snapshot(port)).findLast(event => event.type === 'turn_complete')
  assert.equal(stopped.conversationId, 'agent:legacy-agent')
  assert.deepEqual(stopped.runtime, forwarded.runtime)
  await legacy.close()
})

test('ambiguous ports prevent takeover and hook disclosure while providers still receive allow responses', testOptions, async t => {
  const f = await fixture(t)
  const seen = []
  const { port, server } = await listeningFixture(t, (req, res) => {
    seen.push({ method: req.method, token: req.headers['x-agent-halo-token'] })
    res.end(JSON.stringify({ ok: true, name: 'unrelated', version: 2 }))
  })
  await configure(f, port)
  await writeFile(f.token, 'a'.repeat(64) + '\n', { mode: 0o600 })
  const direct = processFixture(t, binary, ['serve', '--mod-dir', f.dir, '--parent-stdio'])
  assert.equal((await direct.exit)[0], 1)
  const supervisor = processFixture(t, binary, ['supervise', '--mod-dir', f.dir, '--parent-stdio'])
  const check = processFixture(t, binary, ['probe', '--mod-dir', f.dir])
  assert.equal((await check.exit)[0], 2)
  assert.deepEqual(await hook(t, f, 'agy', 'PreToolUse', { conversationId: 'unrelated', toolCall: { args: { secret } } }), { decision: 'allow' })
  assert.deepEqual(await hook(t, f, 'cursor', 'preToolUse', { session_id: 'unrelated' }), { permission: 'allow' })
  await delay(1100)
  assert.ok(seen.length >= 4)
  assert.ok(seen.every(request => request.method === 'GET' && request.token === undefined))
  await assert.rejects(stat(f.log), { code: 'ENOENT' })
  await supervisor.close()
  assert.equal(server.listening, true)

  const hung = await listeningFixture(t, () => {})
  await configure(f, hung.port)
  const timeoutCheck = processFixture(t, binary, ['probe', '--mod-dir', f.dir])
  assert.equal((await timeoutCheck.exit)[0], 2)
  assert.deepEqual(await hook(t, f, 'cursor', 'preToolUse', { session_id: 'unrelated' }), { permission: 'allow' })
})

test('a supervisor parent lease also bounds the lifetime of its owned child', testOptions, async t => {
  const f = await fixture(t)
  const { server, port } = await listeningFixture(t, () => {})
  await new Promise(resolve => server.close(resolve))
  await configure(f, port)
  const supervisor = processFixture(t, binary, ['supervise', '--mod-dir', f.dir, '--parent-stdio'])
  await eventually(async () => (await (await get(port, '/health')).json()).mode === 'standalone')
  assert.ok(supervisor.child.kill('SIGKILL'))
  assert.equal((await supervisor.exit)[1], 'SIGKILL')
  await eventually(async () => {
    const check = processFixture(t, binary, ['probe', '--mod-dir', f.dir])
    return (await check.exit)[0] === 3
  })
})

test('insecure existing tokens are left intact and cannot authorize runtime claims', testOptions, async t => {
  const f = await fixture(t)
  const token = 'b'.repeat(64)
  await writeFile(f.token, token, { mode: 0o644 })
  const bridge = serve(t, f)
  const port = await bridge.port
  const response = await post(port, '/ingest', envelope('turn_start', 'public-token', '/token'), token)
  assert.deepEqual(await response.json(), { ok: true, type: 'turn_start', runtimeTrusted: false })
  assert.equal((await snapshot(port)).at(-1).runtime, null)
  assert.equal(await readFile(f.token, 'utf8'), token)
})

test('trusted hook runtime uses a persistent matching host PID and OS start time', testOptions, async t => {
  const f = await fixture(t)
  const bridge = serve(t, f)
  const port = await bridge.port
  await configure(f, port)
  // Compile a small synthetic ancestor. The real provider is never invoked.
  const fakeHost = join(f.home, 'codex')
  const source = fileURLToPath(new URL('host-fixture.c', import.meta.url))
  const compiler = processFixture(t, 'cc', ['-Wall', '-Wextra', '-Werror', '-o', fakeHost, source])
  await compiler.result()
  const timeBeforeSpawn = Date.now()
  const host = processFixture(t, fakeHost, [binary, f.dir], { env: f.env })
  assert.equal(await host.result(), '{}\n{}\n')
  const events = (await snapshot(port)).filter(event => event.conversationId === 'codex:synthetic-host')
  assert.equal(events.length, 2)
  const identity = events[0].runtime
  assert.equal(identity.sourcePid, host.child.pid)
  assert.equal(identity.sourcePpid, host.child.pid)
  assert.equal(identity.sourceKind, 'codexHost')
  assert.ok(identity.sourceStartedAtMs >= timeBeforeSpawn - 2000)
  assert.ok(identity.sourceStartedAtMs <= Date.now() + 1000)
  assert.deepEqual(events[1].runtime, identity)
})

test('redacts raw questions from legacy replay and every native attention ingress', testOptions, async t => {
  const f = await fixture(t)
  const question = 'SYNTHETIC-RAW-QUESTION-2e120f'
  const cwd = '/tmp/native-question-fixture'
  const payload = {
    hookEventName: 'AskUserQuestion', source: 'tool', kind: 'question', toolName: 'AskUserQuestion',
    message: question, question, args: { prompt: question },
  }
  const legacy = envelope('attention_requested', 'legacy-replay', cwd, payload, { question })
  const legacyRow = JSON.stringify(legacy) + '\n'
  await writeFile(f.log, legacyRow)
  const bridge = serve(t, f)
  const port = await bridge.port
  await configure(f, port)
  assert.deepEqual((await snapshot(port))[0].data, {
    hookEventName: 'AskUserQuestion', source: 'tool', kind: 'question', toolName: 'AskUserQuestion', message: null,
  })

  const sse = await fetch(url(port, '/events'), { signal: AbortSignal.timeout(8000) })
  const reader = sse.body.pipeThrough(new TextDecoderStream()).getReader()
  assert.match((await reader.read()).value, /standalone bridge connected/)
  const token = (await readFile(f.token, 'utf8')).trim()
  const runtime = { ...legacy.runtime, question, herdr: {
    socketPath: '/tmp/synthetic-herdr.sock', paneId: 'synthetic-pane', sourcePid: 123, sourceStartedAtMs: 1,
    metadata: { question },
  } }
  assert.equal((await post(port, '/ingest', envelope('attention_requested', 'trusted', cwd, payload, { question, runtime }), token)).status, 202)
  assert.equal((await post(port, '/ingest', envelope('attention_requested', 'untrusted', cwd, payload, { question, runtime }))).status, 202)
  assert.equal((await post(port, '/ingest', envelope('tool_start', 'legacy-tool', cwd, {
    toolName: 'AskUserQuestion', toolCallId: 'external-1', argKeys: ['questions'],
    question, args: { questions: [question] },
  }))).status, 202)

  const oldHook = processFixture(t, process.execPath, ['hooks/agent-halo-hook.mjs'], { env: f.env })
  oldHook.child.stdin.end(JSON.stringify({
    event_type: 'Notification', working_directory: cwd, conversation_id: 'legacy-hook',
    message: question,
  }))
  assert.equal(await oldHook.result(), '')
  assert.equal(await hook(t, f, 'letta', null, {
    event_type: 'Notification', working_directory: cwd, conversation_id: 'native-hook', message: question,
  }), null)
  assert.equal((await post(port, '/hook/attention', {
    hookId: 'manual-approval', cwd, conversationId: 'approval',
    hookEventName: 'PermissionRequest', source: 'hook', toolName: 'exec_command',
    message: question, input: { question },
  })).status, 202)

  const recent = await snapshot(port)
  const live = recent.slice(2)
  const projected = live.filter(event => event.type === 'attention_requested')
  assert.deepEqual(projected.map(event => event.data.kind), ['question', 'question', 'question', 'question', 'approval'])
  assert.ok(projected.every(event => event.data.message === null))
  assert.equal(projected.at(-1).data.toolName, 'exec_command')
  assert.equal(projected[0].runtime.sourcePid, 123)
  assert.equal(projected[0].runtime.herdr.paneId, 'synthetic-pane')
  assert.equal(projected[1].runtime, null)
  assert.deepEqual(live.find(event => event.type === 'tool_start').data.argKeys, ['questions'])
  assert.ok(!JSON.stringify(recent).includes(question))
  const log = await readFile(f.log, 'utf8')
  assert.equal(log.slice(0, legacyRow.length), legacyRow)
  assert.ok(!log.slice(legacyRow.length).includes(question))

  let frames = ''
  while (!frames.includes(`"id":"${live.at(-1).id}"`)) {
    const chunk = await reader.read()
    assert.equal(chunk.done, false)
    frames += chunk.value
  }
  assert.ok(!frames.includes(question))
  assert.deepEqual(frames.trim().split('\n\n').map(frame => JSON.parse(frame.split('\n')[1].slice(6))), live)
  await reader.cancel()
})

test('malformed attention host claims retain only a safe shape in SSE, snapshots, and the log', testOptions, async t => {
  const f = await fixture(t)
  const bridge = serve(t, f)
  const port = await bridge.port
  const token = (await readFile(f.token, 'utf8')).trim()
  const question = 'SYNTHETIC-MALFORMED-PRIVATE-CONTENT'
  const input = [question, [{ question }], {
    sourcePid: 42, sourceStartedAtMs: 10, sourceKind: 'codexHost', sourcePpid: question,
  }, {
    sourcePid: 42, sourceStartedAtMs: 10, sourceKind: 'codexHost', herdr: [question],
  }]
  const sse = await fetch(url(port, '/events'), { signal: AbortSignal.timeout(8000) })
  const reader = sse.body.pipeThrough(new TextDecoderStream()).getReader()
  assert.match((await reader.read()).value, /standalone bridge connected/)
  for (const [index, runtime] of input.entries()) {
    const payload = envelope('attention_requested', `malformed-runtime-${index}`, '/tmp/privacy-fixture', {
      kind: 'question', source: 'tool', hookEventName: 'AskUserQuestion', message: question,
    }, { runtime, question })
    assert.equal((await post(port, '/ingest', payload, token)).status, 202)
  }

  const snapshotBody = await (await get(port, '/snapshot')).json()
  assert.equal(snapshotBody.replayIncomplete, undefined)
  const attention = snapshotBody.recent.filter(event => event.type === 'attention_requested')
  assert.deepEqual(attention.map(event => event.runtime), [
    {}, {}, {}, { sourcePid: 42, sourceStartedAtMs: 10, sourceKind: 'codexHost', herdr: {} },
  ])
  assert.ok(attention.every(event => event.data.message === null))
  let frames = ''
  while (!frames.includes(`"id":"${attention.at(-1).id}"`)) {
    const chunk = await reader.read()
    assert.equal(chunk.done, false)
    frames += chunk.value
  }
  assert.deepEqual(frames.trim().split('\n\n').map(frame => JSON.parse(frame.split('\n')[1].slice(6))), attention)
  for (const wire of [frames, JSON.stringify(snapshotBody), await readFile(f.log, 'utf8')]) {
    assert.ok(!wire.includes(question))
  }
  await reader.cancel()
  await bridge.close()
  const restart = serve(t, f)
  assert.deepEqual((await snapshot(await restart.port)).filter(event => event.type === 'attention_requested'), attention)
})

test('native relay preserves privacy and multiple event delivery on the shipped JS standalone owner', testOptions, async t => {
  const f = await fixture(t)
  const listener = await listeningFixture(t, () => {})
  const { port } = listener
  await new Promise(resolve => listener.server.close(resolve))
  await configure(f, port)
  const legacy = processFixture(t, process.execPath, [
    'adapters/bridge/agent-halo-bridge.mjs', '--port', String(port), '--parent-stdio',
  ], { env: f.env })
  await eventually(async () => (await (await get(port, '/health')).json()).mode === 'standalone')
  const cwd = '/tmp/legacy-standalone-question'
  assert.deepEqual(await hook(t, f, 'agy', 'PreInvocation', {
    conversationId: 'legacy-standalone', workspacePaths: [cwd], invocationNum: 0,
  }), {})
  assert.equal(await hook(t, f, 'letta', null, {
    event_type: 'Notification', working_directory: cwd, message: secret, tool_name: `raw text: ${secret}`,
  }), null)
  const recent = await snapshot(port)
  assert.deepEqual(recent.slice(1).map(event => event.type), ['conversation_open', 'turn_start', 'attention_requested'])
  assert.equal(recent.at(-1).conversationId, 'legacy-standalone')
  assert.equal(recent.at(-1).data.message, null)
  assert.equal(recent.at(-1).data.toolName, null)
  assert.ok(!(await readFile(f.log, 'utf8')).includes(secret))
  await legacy.close()
})

test('a valid closing health response reports incomplete relay without retrying on an unverified socket', testOptions, async t => {
  const f = await fixture(t)
  const requests = []
  const { port } = await listeningFixture(t, (req, res) => {
    requests.push({ method: req.method, path: req.url, token: req.headers['x-agent-halo-token'] })
    res.setHeader('Connection', 'close')
    res.end(JSON.stringify({ ok: true, name: 'agent-halo', version: 2 }))
  })
  await configure(f, port)
  await writeFile(f.token, 'a'.repeat(64) + '\n', { mode: 0o600 })
  const probe = processFixture(t, binary, ['probe', '--mod-dir', f.dir])
  assert.equal((await probe.result()).trim(), 'healthy')

  const cursor = processFixture(t, binary, ['hook', 'cursor', '--event', 'preToolUse', '--mod-dir', f.dir])
  cursor.child.stdin.end(JSON.stringify({ session_id: 'closing-owner', cwd: '/synthetic-cwd' }))
  assert.deepEqual(JSON.parse(await cursor.result()), { permission: 'allow' })
  assert.match(cursor.streams.err, /hook delivery incomplete.*closed the verified connection/)
  assert.ok(!cursor.streams.err.includes('closing-owner'))
  assert.deepEqual(requests, [
    { method: 'GET', path: '/health', token: undefined },
    { method: 'GET', path: '/health', token: undefined },
  ])
})
