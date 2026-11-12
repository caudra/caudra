import { EditorView } from "@codemirror/view"

/** CodeMirror hides its gutters from assistive technology. Gutters of buttons must be found, so
 * this shows the gutters and hides only the line numbers. */
export const gutterButtons = EditorView.updateListener.of(({ view }) => {
  view.dom.querySelector(".cm-gutters")?.removeAttribute("aria-hidden")
  view.dom.querySelector(".cm-lineNumbers")?.setAttribute("aria-hidden", "true")
})
