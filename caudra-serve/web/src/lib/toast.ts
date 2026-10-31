import { toast } from "sonner"
import { undoHistory } from "@/lib/undo"

const UNDO_TOAST_ID = "undo"

export function undoToast(message: string, undo: () => void | Promise<void>) {
  const run = undoHistory.add(undo)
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

export function undoFailed(error: unknown) {
  toast.error(error instanceof Error ? error.message : "Could not undo the change")
}
