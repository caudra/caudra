import { toast } from "sonner"

const COPY_REFUSED = "The browser refused to copy."
/** Open menus and dialogs, which take focus back from any element outside them. */
const FOCUS_TRAP = '[role="menu"], [role="dialog"], [role="alertdialog"]'
const COPIED_TOAST = "copied"
const COPIED_TOAST_MS = 2000
const COUNT = new Intl.NumberFormat()
const NEWLINE = "\n"
const SURROGATE_PAIR = /[\uD800-\uDBFF][\uDC00-\uDFFF]/g

/** Copies `text` by filling the copy event the copy command sends, which
 * leaves the focus where it is, so a terminal that reports focus to its
 * program never reports a move. False where the browser sends no event. */
function copyInPlace(text: string): boolean {
  let written = false
  const enable = (event: Event) => event.preventDefault()
  const write = (event: ClipboardEvent) => {
    if (event.clipboardData === null) return
    event.clipboardData.setData("text/plain", text)
    event.preventDefault()
    event.stopImmediatePropagation()
    written = true
  }
  document.addEventListener("beforecopy", enable, true)
  document.addEventListener("copy", write, true)
  try {
    return document.execCommand("copy") && written
  } finally {
    document.removeEventListener("beforecopy", enable, true)
    document.removeEventListener("copy", write, true)
  }
}

/**
 * Copies `text`. Browsers offer the Clipboard API only on HTTPS and
 * loopback, so a page served over plain HTTP from another address copies
 * through the copy event, else through a hidden text field. The field goes
 * inside the menu or dialog that holds the focus, and an unfocused field
 * copies nothing, so that rejects rather than reporting a copy that never
 * happened.
 */
export async function copyText(text: string): Promise<void> {
  if (navigator.clipboard?.writeText) return navigator.clipboard?.writeText(text)
  if (copyInPlace(text)) return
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

/** `count` of a unit, as in "1 line" or "1,204 characters". */
export function counted(count: number, one: string, many: string): string {
  return `${COUNT.format(count)} ${count === 1 ? one : many}`
}

/** How big `text` is: its lines when it has more than one, else its characters. */
export function sizeOf(text: string): string {
  const lines = text.split(NEWLINE).length - (text.endsWith(NEWLINE) ? 1 : 0)
  if (lines > 1) return counted(lines, "line", "lines")
  return counted(text.length - (text.match(SURROGATE_PAIR)?.length ?? 0), "character", "characters")
}

/** What a copy says it copied: a name such as a path by its kind, as in
 * "Path copied", and other text by its size, as in "Copied 3 lines". Never
 * the text itself, which can be a token or a password, and a toast is read
 * aloud. */
export function copiedLabel(text: string, what: string, sized: boolean): string {
  return sized ? `Copied ${sizeOf(text)}` : `${what} copied`
}

/** What copying an image of `width` by `height` pixels says. */
export function copiedImage(width: number, height: number): string {
  return `Copied a ${COUNT.format(width)} × ${COUNT.format(height)} image`
}

/** Says `label` in a toast that a later copy from the same `source` replaces. */
export function sayCopied(label: string, source: string) {
  toast(label, { id: `${COPIED_TOAST}-${source}`, duration: COPIED_TOAST_MS })
}

/** Copies `text`, and says what was copied: `what` names it, or its size
 * when `sized`. Copies from one `source` share a toast. */
export function copy(text: string, what: string, sized = false, source = what) {
  copyText(text).then(
    () => sayCopied(copiedLabel(text, what, sized), source),
    () => toast.error(couldNotCopy(what))
  )
}

/** What a failed copy of `what` says. */
export function couldNotCopy(what: string): string {
  return `Could not copy the ${what.charAt(0).toLowerCase()}${what.slice(1)}`
}
