const HISTORY_LIMIT = 20

export function createUndoHistory() {
  const entries: { run: () => void | Promise<void> }[] = []
  let running = false
  async function undo(entry = entries.at(-1)) {
    if (!entry || running || !entries.includes(entry)) return
    running = true
    try {
      await entry.run()
      entries.splice(entries.indexOf(entry), 1)
    } finally {
      running = false
    }
  }
  return {
    add(run: () => void | Promise<void>) {
      const entry = { run }
      entries.push(entry)
      if (entries.length > HISTORY_LIMIT) entries.shift()
      return () => undo(entry)
    },
    undo: () => undo(),
  }
}

export const undoHistory = createUndoHistory()
