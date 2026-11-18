import { undoHistory } from "@/lib/undo"
import type { Update } from "@/store/status"

/** How the store tells the user something: toasts on the web, the
 * platform's own notices in the app. */
export interface Notifier {
  message: (text: string) => void
  success?: (text: string) => void
  error: (text: string) => void
  /** Offers `undo`, already in the undo history, under `text`. */
  undo: (text: string, undo: () => Promise<void>) => void
  /** Tells the user the server runs a version or build this page was not made for. */
  update: (update: Update) => void
}

export const SILENT: Notifier = {
  message: () => {},
  error: () => {},
  undo: () => {},
  update: () => {},
}

/** Keeps `undo` in the undo history, so the shortcut reaches it, and offers it under `text`. */
export function offerUndo(notify: Notifier, text: string, undo: () => void | Promise<void>) {
  notify.undo(text, undoHistory.add(undo))
}
