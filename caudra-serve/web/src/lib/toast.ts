import { toast } from "sonner"
import type { Notifier } from "@/lib/notifier"
import { undoHistory } from "@/lib/undo"

const UNDO_TOAST_ID = "undo"

export function undoToast(message: string, undo: () => void | Promise<void>) {
  return showUndo(message, undoHistory.add(undo))
}

function showUndo(message: string, run: () => Promise<void>) {
  return toast(message, {
    id: UNDO_TOAST_ID,
    position: "bottom-center",
    className: "pointer-events-auto",
    action: {
      label: "Undo",
      onClick: () => {
        void run().catch(undoFailed)
      },
    },
  })
}

export function updateText(version: string): string {
  return `The server now runs Caudra ${version}. Refresh to load it.`
}

/** Stays until the page reloads, as the page was built for another version
 * than the server runs. One toast per version, however often it is shown. */
export function updateToast(version: string) {
  toast(updateText(version), {
    id: `update:${version}`,
    duration: Infinity,
    action: { label: "Refresh", onClick: () => location.reload() },
  })
}

export function undoFailed(error: unknown) {
  toast.error(error instanceof Error ? error.message : "Could not undo the change")
}

export const toastNotifier: Notifier = {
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
