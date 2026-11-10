import { toast } from "sonner"

const COPY_REFUSED = "The browser refused to copy."

/**
 * Copies `text`. Browsers offer the Clipboard API only on HTTPS and
 * loopback, so a page served over plain HTTP from another address copies
 * through a hidden text field instead.
 */
export async function copyText(text: string): Promise<void> {
  if (navigator.clipboard?.writeText) return navigator.clipboard?.writeText(text)
  const focused = document.activeElement
  const field = document.createElement("textarea")
  field.value = text
  field.readOnly = true
  field.style.position = "fixed"
  field.style.opacity = "0"
  document.body.append(field)
  field.focus({ preventScroll: true })
  field.select()
  try {
    if (!document.execCommand("copy")) throw new Error(COPY_REFUSED)
  } finally {
    field.remove()
    if (focused instanceof HTMLElement) focused.focus({ preventScroll: true })
  }
}

/** Copies `text`, and says whether `what` was copied. */
export function copy(text: string, what: string) {
  void copyText(text).then(() => toast(`${what} copied`)).catch(() => toast.error(`Could not copy the ${what.toLowerCase()}`))
}
