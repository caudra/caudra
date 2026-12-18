import { useCallback, useRef, type Ref, type RefCallback } from "react"

export const COARSE_POINTER = "(pointer: coarse)"
/** Marks a control that acts on the focused field, so pressing it leaves the field the keyboard. */
export const KEEPS_KEYBOARD = "data-keeps-keyboard"
/** Marks what a focused field belongs to: a finger dragging or tapping in it leaves the keyboard open. */
export const KEYBOARD_SURFACE = "data-keyboard-surface"
/** Every surface, a code editor among them, where scrolling and selecting go on while typing. */
export const KEYBOARD_SURFACES = `[${KEYBOARD_SURFACE}], .cm-editor`
/** What a tap works on, rather than lands beside, so it leaves the keyboard alone. */
export const INTERACTIVE = [
  "a[href]", "button", "input", "textarea", "select", "label", "summary", "[tabindex]",
  '[contenteditable]:not([contenteditable="false"])',
  ...["button", "link", "tab", "option", "menuitem", "treeitem", "checkbox", "switch", "slider"].map(role => `[role="${role}"]`)
].join(", ")
/** What a dialog's focus trap reaches first when it opens: its first control that takes the Tab key. */
const FIRST_FOCUS = [
  "input:not([type=hidden]):not(:disabled)", "textarea:not(:disabled)", "select:not(:disabled)", 'button:not(:disabled):not([tabindex="-1"])',
  '[tabindex]:not([tabindex="-1"])', '[contenteditable]:not([contenteditable="false"])',
].join(", ")
const KEYLESS_INPUTS = new Set(["button", "checkbox", "color", "file", "hidden", "image", "radio", "range", "reset", "submit"])

/** Whether focusing `element` puts an on-screen keyboard up. */
export function isTextField(element: Element | null): element is HTMLElement {
  if (element instanceof HTMLTextAreaElement) return !element.readOnly && !element.disabled
  if (element instanceof HTMLInputElement) return !KEYLESS_INPUTS.has(element.type) && !element.readOnly && !element.disabled
  return element instanceof HTMLElement && element.isContentEditable
}

/** Whether focusing `element` would raise a keyboard that is down now. */
export function wouldOpenKeyboard(element: Element | null): boolean {
  return matchMedia(COARSE_POINTER).matches && isTextField(element) && !isTextField(document.activeElement)
}

/** Focuses `element` unless that would raise the keyboard, which only a finger on a field does. */
export function moveKeyboardTo(element: HTMLElement | null | undefined, options?: FocusOptions): boolean {
  if (!element || wouldOpenKeyboard(element)) return false
  element.focus(options)
  return true
}

/** A ref that forwards to `ref` and, the first time `autoFocus` holds as the
 * element mounts, focuses it as {@link moveKeyboardTo} would. */
export function useAutoFocus<T extends HTMLElement>(ref: Ref<T> | undefined, autoFocus: boolean | undefined): RefCallback<T> {
  const focused = useRef(false)
  return useCallback(
    (element: T | null) => {
      if (element && autoFocus && !focused.current) {
        focused.current = true
        moveKeyboardTo(element)
      }
      if (typeof ref === "function") ref(element)
      else if (ref) ref.current = element
    },
    [ref, autoFocus]
  )
}

/** For a dialog's or popover's `onOpenAutoFocus`: where its first control is
 * a field that would raise the keyboard, focuses the content itself instead. */
export function keepKeyboardDown(event: Event) {
  const content = event.currentTarget
  if (event.defaultPrevented || !(content instanceof HTMLElement)) return
  if (!wouldOpenKeyboard(content.querySelector(FIRST_FOCUS))) return
  event.preventDefault()
  content.focus({ preventScroll: true })
}

export function hideKeyboard() {
  const active = document.activeElement
  if (isTextField(active)) active.blur()
}
