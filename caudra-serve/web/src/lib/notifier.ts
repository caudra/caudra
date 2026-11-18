import { undoHistory } from "@/lib/undo"

/** How the store tells the user something: toasts on the web, the
 * platform's own notices in the app. */
export interface Notifier {
  message: (text: string) => void
  error: (text: string) => void
  /** Offers `undo`, already in the undo history, under `text`. */
  undo: (text: string, undo: () => Promise<void>) => void
  /** Tells the user the server runs `version`, which this build was not made for. */
  update: (version: string) => void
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
