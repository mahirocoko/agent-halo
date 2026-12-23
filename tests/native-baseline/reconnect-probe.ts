import { createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { useAgentHaloPresence } from '../../apps/desktop/src/features/presence/use-agent-halo-presence'

function Probe() {
  const state = useAgentHaloPresence({ demoMode: false, demoScenario: null })
  return createElement('pre', { id: 'projection' }, JSON.stringify({
    connection: state.connection,
    presence: { status: state.presence.status, conversationId: state.presence.conversationId },
    lastLiveEvent: state.lastLiveEvent?.id ?? null,
    recent: state.recentEvents.map(({ id }) => id),
    registry: Object.fromEntries(
      Object.entries(state.sessionEventRegistry).map(([id, events]) => [id, events.map((event) => event.id)]),
    ),
  }))
}

createRoot(document.getElementById('root')!).render(createElement(Probe))
