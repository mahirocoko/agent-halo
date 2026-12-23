on run argv
  set conversationID to item 1 of argv
  set wantedCwd to item 2 of argv
  set terminalRows to {}
  set terminalTargets to {}
  with timeout of 1 second
    tell application "Ghostty"
      repeat with candidateWindow in windows
        set windowTitle to name of candidateWindow as text
        set windowId to id of candidateWindow as text
        repeat with candidateTab in tabs of candidateWindow
          set tabTitle to name of candidateTab as text
          set tabId to id of candidateTab as text
          repeat with candidateTerminal in terminals of candidateTab
            if (count terminalRows) is 512 then return "unmatched"
            set terminalTitle to name of candidateTerminal as text
            set terminalId to id of candidateTerminal as text
            set terminalCwd to working directory of candidateTerminal as text
            set end of terminalRows to {terminalCwd, terminalTitle, tabTitle, windowTitle, terminalId, tabId, windowId}
            set end of terminalTargets to {contents of candidateWindow, contents of candidateTab, contents of candidateTerminal}
          end repeat
        end repeat
      end repeat
      set matchIndex to my exactMatchIndex(terminalRows, conversationID, wantedCwd)
      if matchIndex is 0 then return "unmatched"
      set targetRow to item matchIndex of terminalRows
      set targetWindow to item 1 of item matchIndex of terminalTargets
      set targetTab to item 2 of item matchIndex of terminalTargets
      set targetTerminal to item 3 of item matchIndex of terminalTargets
      select tab targetTab
      focus targetTerminal
      activate window targetWindow
      return "matched:" & item 1 of targetRow & " · " & item 2 of targetRow
    end tell
  end timeout
end run
