import { toast } from "sonner"

export function undoToast(message: string, undo: () => void) {
  return toast(message, { action: { label: "Undo", onClick: undo } })
}
