import { toast } from "sonner"

/** A reader of the toasts shown or changed after this call. Every test file shares sonner's
 * history, which drops dismissed toasts once it holds 100, so a length taken before can point
 * past the newest. */
export function toastsFromNow(): () => ReturnType<typeof toast.getHistory> {
  const before = new Set(toast.getHistory())
  return () => toast.getHistory().filter((entry) => !before.has(entry))
}
