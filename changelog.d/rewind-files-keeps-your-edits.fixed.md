- "Rewind files to here" on Claude no longer drops your later edits unsaid and
  leaves behind what shell commands changed. It now restores Workspacer's own
  snapshot from before the turn: it covers every file, warns about files
  changed since, and can be undone. The same restore is on the changes card of
  Claude and Codex turns too. Claude's own rewind is used only when a turn has
  no snapshot, and says what it misses.
