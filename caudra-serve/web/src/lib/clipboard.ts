import { toast } from "sonner"

const COPY_REFUSED = "The browser refused to copy."
/** Open menus and dialogs, which take focus back from any element outside them. */
const FOCUS_TRAP = '[role="menu"], [role="dialog"], [role="alertdialog"]'

/**
 * Copies `text`. Browsers offer the Clipboard API only on HTTPS and
 * loopback, so a page served over plain HTTP from another address copies
 * through a hidden text field instead. The field goes inside the menu or
 * dialog that holds the focus, and an unfocused field copies nothing, so
 * that rejects rather than reporting a copy that never happened.
 */
export async function copyText(text: string): Promise<void> {
  if (navigator.clipboard?.writeText) return navigator.clipboard?.writeText(text)
  const focused = document.activeElement
  const field = document.createElement("textarea")
  field.value = text
  field.readOnly = true
  field.style.position = "fixed"
  field.style.opacity = "0"
  const holder = focused?.closest(FOCUS_TRAP) ?? document.body
  holder.append(field)
  field.focus({ preventScroll: true })
  field.select()
  try {
    if (document.activeElement !== field || !document.execCommand("copy")) throw new Error(COPY_REFUSED)
  } finally {
    field.remove()
    if (focused instanceof HTMLElement) focused.focus({ preventScroll: true })
  }
}

/** Copies `text`, and says whether `what` was copied. */
export function copy(text: string, what: string) {
  void copyText(text).then(() => toast(`${what} copied`)).catch(() => toast.error(`Could not copy the ${what.toLowerCase()}`))
}
