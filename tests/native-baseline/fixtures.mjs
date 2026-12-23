const epoch = 1_700_000_000_000
const at = (offset) => new Date(epoch + offset).toISOString()
const workspace = '/fixtures/workspaces/atlas'

const hosts = {
  letta: { name: 'Letta', sourceKind: 'lettaHost', pid: 41001, conversationId: 'default', cwd: workspace },
  agy: { name: null, sourceKind: 'agyHost', pid: 41002, conversationId: 'fixture-agy-conversation', cwd: workspace },
  cursor: { name: 'Cursor', sourceKind: 'cursorHost', pid: 41003, conversationId: 'cursor:fixture', cwd: workspace },
  codex: {
    name: 'Codex',
    sourceKind: 'codexHost',
    pid: 41004,
    conversationId: 'codex:fixture',
    cwd: '/fixtures/workspaces/boreal',
  },
  pi: { name: 'Pi', sourceKind: 'piHost', pid: 41005, conversationId: 'pi:fixture', cwd: workspace },
}

const event = (provider, id, offset, type, data, overrides = {}) => {
  const host = hosts[provider]
  return {
    version: 2,
    id,
    type,
    timestamp: at(offset),
    agentId: provider === 'letta' ? 'fixture-letta' : host.name === null ? null : host.conversationId,
    agentName: host.name,
    conversationId: host.conversationId,
    cwd: host.cwd,
    model: `${provider}/fixture-model`,
    permissionMode: null,
    runtime: {
      sourcePid: host.pid,
      sourcePpid: null,
      sourceStartedAtMs: epoch - 60_000,
      sourceKind: host.sourceKind,
    },
    data,
    ...overrides,
  }
}

const opened = { reason: 'startup', previousConversationId: null }
const started = { inputCount: 1 }
const completed = { hookEventName: 'Stop', source: 'hook', message: null }
const approval = {
  hookEventName: 'PermissionRequest',
  source: 'hook',
  kind: 'approval',
  toolName: 'exec_command',
  message: null,
}
const question = {
  hookEventName: 'AskUserQuestion',
  source: 'tool',
  kind: 'question',
  toolName: 'AskUserQuestion',
  message: null,
}
const tool = { toolCallId: 'fixture-call', toolName: 'ApplyPatch' }
const request = (provider, id, offset) =>
  event(provider, id, offset, 'llm_start', {
    model: `${provider}/fixture-model`,
    messageCount: 2,
    contextWindow: 100_000,
  })

const events = [
  event('letta', 'letta-open', 1, 'conversation_open', opened),
  event('letta', 'letta-tool', 2, 'tool_start', { ...tool, argKeys: [] }),
  event('letta', 'letta-question', 3, 'attention_requested', question),
  event('agy', 'agy-open', 4, 'conversation_open', opened),
  event('agy', 'agy-turn', 5, 'turn_start', started),
  event('cursor', 'cursor-open', 6, 'conversation_open', opened),
  event('cursor', 'cursor-tool', 7, 'tool_start', { ...tool, argKeys: [] }),
  event('letta', 'letta-approval', 8, 'attention_requested', approval, {
    agentId: 'fixture-letta-approval',
  }),
  event('codex', 'codex-open', 9, 'conversation_open', opened),
  event('codex', 'codex-compact', 10, 'compact_start', { trigger: 'fixture' }),
  event('pi', 'pi-open', 11, 'conversation_open', opened),
  event('pi', 'pi-turn', 12, 'turn_start', started),
  event('pi', 'pi-tasks-old', 13, 'task_snapshot', { availability: 'unavailable', tasks: [] }),
  event('pi', 'pi-tasks', 14, 'task_snapshot', {
    availability: 'available',
    tasks: [{ id: 'fixture-task', role: 'reviewer', status: 'running', startedAt: epoch + 12, completedAt: null }],
  }),
  event('letta', 'letta-resume', 15, 'tool_end', {
    toolCallId: 'fixture-question',
    toolName: 'AskUserQuestion',
    status: 'success',
    outputLength: 0,
  }),
  event('letta', 'letta-done', 16, 'turn_stop', completed),
  event('cursor', 'cursor-done', 17, 'turn_complete', completed),
  event('codex', 'codex-error', 18, 'tool_end', {
    ...tool,
    status: 'error',
    outputLength: null,
  }),
  event('pi', 'pi-abort', 19, 'llm_end', {
    model: 'pi/fixture-model',
    stopReason: 'aborted_stop',
    durationMs: 7,
    usage: null,
  }),
  event('agy', 'agy-new-host', 20, 'turn_start', started, {
    runtime: { sourcePid: hosts.agy.pid, sourcePpid: null, sourceStartedAtMs: epoch + 19, sourceKind: 'agyHost' },
  }),
  event('letta', 'letta-other', 21, 'conversation_open', opened, {
    agentId: 'fixture-letta-other',
    cwd: '/fixtures/workspaces/boreal',
    runtime: null,
  }),
  event('letta', 'letta-workspace', 22, 'conversation_open', opened, {
    agentId: null,
    cwd: '/fixtures/workspaces/cascade',
    runtime: null,
  }),
  event('letta', 'letta-unscoped', 23, 'attention_requested', approval, {
    agentId: null,
    conversationId: null,
    cwd: null,
    runtime: null,
  }),
  event('agy', 'agy-done', 24, 'turn_complete', completed),
  request('letta', 'letta-model', 25),
  event('letta', 'letta-error', 26, 'llm_end', {
    model: 'letta/fixture-model',
    stopReason: 'llm_api_error',
    durationMs: 1,
    usage: null,
    error: { message: 'Fixture request failed', errorType: 'llm_error', retryable: true },
  }),
  event('cursor', 'cursor-close', 27, 'conversation_close', {
    reason: 'quit',
    durationMs: 20,
    messageCount: 2,
    toolCallCount: 0,
  }),
]

const checkpoint = (name, offset, deliver = [], samples = []) => ({ name, now: at(offset), deliver, samples })

export const inputs = {
  schemaVersion: 1,
  protocolVersion: 2,
  baselineCommit: '7420211d00fdea70c83a4acdb733d28997bb3b28',
  events,
  projection: [
    checkpoint(
      'interleaved-active',
      14,
      events.slice(0, 14).map(({ id }) => id),
    ),
    checkpoint('attention-resolves', 15, ['letta-resume']),
    checkpoint(
      'native-sample',
      15,
      [],
      [
        { conversationId: 'fixture-agy-conversation', status: 'pidReused' },
        { conversationId: 'agent:fixture-letta-approval', status: 'missing' },
        { conversationId: 'codex:fixture', status: 'unavailable' },
      ],
    ),
    checkpoint(
      'terminal-states-and-pid-replacement',
      20,
      events.slice(15, 20).map(({ id }) => id),
    ),
    checkpoint(
      'legacy-and-unscoped-identities',
      23,
      events.slice(20, 23).map(({ id }) => id),
    ),
    checkpoint('provider-error', 26, ['agy-done', 'letta-model', 'letta-error']),
    checkpoint('sticky-completion', 40 * 60_000, ['cursor-close', 'pi-tasks-old', 'letta-done']),
  ],
  timeoutProjections: [
    { event: 'agy-turn', timeoutMs: 120_000 },
    { event: 'letta-model', timeoutMs: 600_000 },
    { event: 'codex-compact', timeoutMs: 600_000 },
    { event: 'cursor-tool', timeoutMs: 1_800_000 },
    { event: 'letta-approval', timeoutMs: 30_000 },
  ],
  reconnect: [
    { name: 'initial-snapshot', snapshotRequest: 1, snapshot: ['letta-open', 'letta-tool'] },
    { name: 'open-resnapshots', signal: 'open', snapshotRequest: 2, snapshot: ['letta-open', 'letta-tool'] },
    { name: 'retryable-error', signal: 'error' },
    {
      name: 'reopen-races-snapshot',
      signal: 'open',
      snapshotRequest: 3,
      live: 'letta-done',
      snapshot: ['letta-open', 'letta-tool', 'letta-other'],
    },
    { name: 'malformed-live-event', malformed: true },
    { name: 'closed-stream', signal: 'closed' },
    {
      name: 'reopen-hydrates-missed-event',
      signal: 'open',
      snapshotRequest: 4,
      snapshot: ['letta-open', 'letta-tool', 'cursor-open', 'letta-done', 'letta-other', 'cursor-close'],
    },
  ],
}
