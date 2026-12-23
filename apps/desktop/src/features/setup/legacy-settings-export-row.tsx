import { Download } from 'lucide-react'
import { useEffect, useRef } from 'react'
import type { ILegacySettingsExport } from './use-legacy-settings-export'

export const LegacySettingsExportRow = ({ state, save }: ILegacySettingsExport) => {
  const status = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (state.kind === 'saved' || state.kind === 'error') {
      status.current?.scrollIntoView({ block: 'nearest' })
    }
  }, [state])

  return (
    <>
      <div className="setup-row">
        <span className="status-slot">
          <Download className="setup-icon" size={14} strokeWidth={2.3} />
        </span>
        <span className="setup-copy">
          <span className="setup-title">Native app migration</span>
          <span className="setup-detail" id="legacy-settings-export-description">
            Save a private local settings export
          </span>
        </span>
        <button
          aria-describedby="legacy-settings-export-description"
          className="pill-btn"
          data-tauri-drag-region="false"
          disabled={state.kind === 'saving'}
          type="button"
          onClick={() => void save()}
        >
          {state.kind === 'saving' ? 'Exporting…' : 'Export settings'}
        </button>
      </div>
      <div ref={status} role="status">
        {state.kind === 'error' ? <div className="notice-row">{state.message}</div> : null}
        {state.kind === 'saved' ? (
          <div className="notice-row" style={{ whiteSpace: 'normal' }}>
            <div>{state.reportedSettings.length > 0 ? 'Export saved with settings to review.' : 'Export saved.'}</div>
            <div>Choose this folder in the native app.</div>
            <code data-tauri-drag-region="false" style={{ overflowWrap: 'anywhere', userSelect: 'text' }}>
              {state.folder}
            </code>
          </div>
        ) : null}
      </div>
      {state.kind === 'saved' && state.reportedSettings.length > 0 ? (
        <details className="notice-row" style={{ whiteSpace: 'normal', overflowWrap: 'anywhere' }}>
          <summary>Settings to review ({state.reportedSettings.length})</summary>
          <ul>
            {state.reportedSettings.map(({ key, outcome, reasons }) => (
              <li key={key}>
                {key.replace(/^agent-halo\./, '')} · {outcome} · {[...reasons].join(', ')}
              </li>
            ))}
          </ul>
        </details>
      ) : null}
    </>
  )
}
