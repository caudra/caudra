import { useEffect, useRef, type RefObject } from "react"
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands"
import { EditorState } from "@codemirror/state"
import { EditorView, drawSelection, highlightActiveLine, keymap, lineNumbers } from "@codemirror/view"
import { getNonce } from "get-nonce"

import { editorTheme } from "#web/workbench/editor-theme"
import { find } from "#web/workbench/find"

export const PASTE_EDITOR_LABEL = "Pasted text"

/** Plain text with line numbers, find, and its own undo, starting from
 * `value` and focused on mount. `view` holds the editor while it shows. */
export function PasteEditorBody({
  value,
  onChange,
  view
}: {
  value: string
  onChange: (value: string) => void
  view: RefObject<EditorView | null>
}) {
  const host = useRef<HTMLDivElement>(null)
  const changed = useRef(onChange)
  changed.current = onChange
  const initial = useRef(value)

  useEffect(() => {
    if (!host.current) return
    const editor = new EditorView({
      parent: host.current,
      state: EditorState.create({
        doc: initial.current,
        extensions: [
          EditorView.cspNonce.of(getNonce() ?? ""),
          lineNumbers(),
          history(),
          drawSelection(),
          highlightActiveLine(),
          EditorView.lineWrapping,
          find,
          keymap.of([...defaultKeymap, ...historyKeymap]),
          editorTheme,
          EditorView.contentAttributes.of({ "aria-label": PASTE_EDITOR_LABEL, spellcheck: "false", autocapitalize: "off", autocorrect: "off" }),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) changed.current(update.state.sliceDoc())
          })
        ]
      })
    })
    view.current = editor
    editor.focus()
    return () => {
      view.current = null
      editor.destroy()
    }
  }, [view])

  return <div ref={host} className="min-h-0 flex-1 overflow-hidden rounded-md border" data-testid="paste-editor-body" />
}
