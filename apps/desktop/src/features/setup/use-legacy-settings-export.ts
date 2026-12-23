import { useRef, useState } from 'react'
import type { LegacySettingsExportOutcome } from '../../native-settings-export'

type ExportState = { kind: 'idle' | 'saving' } | LegacySettingsExportOutcome

export interface ILegacySettingsExport {
  state: ExportState
  save: () => Promise<void>
}

export const useLegacySettingsExport = (): ILegacySettingsExport => {
  const [state, setState] = useState<ExportState>({ kind: 'idle' })
  const saving = useRef(false)

  const save = async () => {
    if (saving.current) return
    saving.current = true
    setState({ kind: 'saving' })

    try {
      const { saveNativeSettingsExport } = await import('../../native-settings-export')
      setState(await saveNativeSettingsExport())
    } catch {
      setState({ kind: 'error', message: 'Could not save the settings export.' })
    } finally {
      saving.current = false
    }
  }

  return { state, save }
}
