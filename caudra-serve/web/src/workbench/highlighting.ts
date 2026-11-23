import { defaultHighlightStyle, syntaxHighlighting } from "@codemirror/language"
import type { Compartment } from "@codemirror/state"
import type { EditorView } from "@codemirror/view"
import { oneDarkHighlightStyle } from "@codemirror/theme-one-dark"

import { minimapHighlight } from "./minimap-frame"

export function highlighting() {
  const style = document.documentElement.classList.contains("dark") ? oneDarkHighlightStyle : defaultHighlightStyle
  return [syntaxHighlighting(style), minimapHighlight.of(style)]
}

/** Recolours `view` through `slot` whenever the page turns light or dark. */
export function followTheme(view: EditorView, slot: Compartment): () => void {
  const observer = new MutationObserver(() => view.dispatch({ effects: slot.reconfigure(highlighting()) }))
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] })
  return () => observer.disconnect()
}
