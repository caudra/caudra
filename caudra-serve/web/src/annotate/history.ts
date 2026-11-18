import type { Mark } from "@/annotate/marks"

/** The marks now, with the lists undo and redo go back and forward to. */
export type History = { list: Mark[]; past: Mark[][]; future: Mark[][] }

export function startHistory(list: Mark[]): History {
  return { list, past: [], future: [] }
}

export function commit(history: History, next: Mark[]): History {
  if (next === history.list) return history
  return { list: next, past: [...history.past, history.list], future: [] }
}

/** Steps back one change. The marks the editor opened with have no change recorded, so undo takes
 * the last of them off instead. */
export function undo(history: History): History {
  const previous = history.past.at(-1) ?? (history.list.length ? history.list.slice(0, -1) : null)
  if (!previous) return history
  return { list: previous, past: history.past.slice(0, -1), future: [history.list, ...history.future] }
}

export function redo(history: History): History {
  const [next, ...future] = history.future
  if (!next) return history
  return { list: next, past: [...history.past, history.list], future }
}

export const canUndo = (history: History) => history.past.length > 0 || history.list.length > 0
export const canRedo = (history: History) => history.future.length > 0
