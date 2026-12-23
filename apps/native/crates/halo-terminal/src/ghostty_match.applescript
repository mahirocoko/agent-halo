-- Each row contains cwd, then the titles and IDs of the terminal, tab and window.
on exactMatchIndex(terminalRows, conversationID, wantedCwd)
  set matchIndex to 0
  considering case, diacriticals, hyphens, punctuation and white space
    repeat with rowIndex from 1 to count terminalRows
      set terminalRow to item rowIndex of terminalRows
      set matched to wantedCwd is not "" and item 1 of terminalRow is wantedCwd
      if conversationID is not "" and conversationID is in items 2 thru 7 of terminalRow then set matched to true
      if matched then
        if matchIndex is not 0 then return 0
        set matchIndex to rowIndex
      end if
    end repeat
  end considering
  return matchIndex
end exactMatchIndex
