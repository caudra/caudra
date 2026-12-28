import { toast } from "sonner"
import type { Notifier } from "@/lib/notifier"
import { undoHistory } from "@/lib/undo"
import type { Update } from "@/store/status"

let shownUndo: string | number | undefined

export function undoToast(message: string, undo: () => void | Promise<void>) {
  showUndo(message, undoHistory.add(undo))
}

/** Replaces the undo shown before. Not under one shared id, as a toast that is
 * already leaving would take the new message with it. */
function showUndo(message: string, run: () => Promise<void>) {
  if (shownUndo !== undefined) toast.dismiss(shownUndo)
  shownUndo = toast(message, {
    position: "bottom-center",
    className: "pointer-events-auto",
    action: {
      label: "Undo",
      onClick: (event) => {
        // The toaster returns the focus as soon as it loses it, which would take it from a dialog that the undo opens.
        event.currentTarget.blur()
        void run().catch(undoFailed)
      },
    },
  })
}

export const REBUILT_TEXT = "The server now runs another build of the Caudra web UI. Refresh to load it."

export function updateText(update: Update): string {
  return update.kind === "version" ? `The server now runs Caudra ${update.version}. Refresh to load it.` : REBUILT_TEXT
}

/** Stays until the page reloads, as the page was built for another version
 * or build than the server runs. One toast per update, however often it is shown. */
export function updateToast(update: Update) {
  toast(updateText(update), {
    id: update.kind === "version" ? `update:${update.version}` : `update:build:${update.build}`,
    duration: Infinity,
    action: { label: "Refresh", onClick: () => location.reload() },
  })
}

export function undoFailed(error: unknown) {
  toast.error(error instanceof Error ? error.message : "Could not undo the change")
}

export const toastNotifier: Notifier = {
  success: (text) => toast.success(text),
  message: (text) => {
    toast(text)
  },
  error: (text) => {
    toast.error(text)
  },
  undo: (text, run) => {
    showUndo(text, run)
  },
  update: updateToast,
}
