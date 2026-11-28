import { useEffect, useRef } from "react"
import { history, historyKeymap, simplifySelection } from "@codemirror/commands"
import { markdown } from "@codemirror/lang-markdown"
import { languages } from "@codemirror/language-data"
import { Compartment, EditorState } from "@codemirror/state"
import { EditorView, drawSelection, keymap, lineNumbers, placeholder } from "@codemirror/view"
import { getNonce } from "get-nonce"

import { editorTheme } from "#web/workbench/editor-theme"
import { followTheme, highlighting } from "#web/workbench/highlighting"
import { editorKeymap, multiCursor } from "#web/workbench/multi-cursor"

export const DESCRIPTION_LABEL = "Description"
export const DESCRIPTION_PLACEHOLDER = "Describe the work in Markdown"

const descriptionTheme = EditorView.theme({
  "&": { height: "auto" },
  ".cm-scroller": { minHeight: "10rem" },
  ".cm-gutters": { backgroundColor: "transparent" },
})

function editable(disabled: boolean) {
  return [EditorState.readOnly.of(disabled), EditorView.editable.of(!disabled)]
}

/** Leaves one cursor when an Escape pressed in the editor at `target` finds
 * several; true when it did, so the key goes no further. A dialog sees Escape
 * before the editor does, so it asks this first. */
export function collapseCursors(target: EventTarget | null): boolean {
  const editor = target instanceof Element ? target.closest<HTMLElement>(".cm-editor") : null
  const view = editor && EditorView.findFromDOM(editor)
  return !!view && view.state.selection.ranges.length > 1 && simplifySelection(view)
}

/** A card's description as Markdown, highlighted, with line numbers and
 * the workbench editor's multi-cursor keys, holding `value` and
 * reporting every edit to `onChange`. Read-only while `disabled`. */
export function DescriptionEditor({ value, onChange, disabled }: { value: string; onChange: (value: string) => void; disabled: boolean }) {
  const host = useRef<HTMLDivElement>(null)
  const view = useRef<EditorView | null>(null)
  const editing = useRef(new Compartment())
  const changed = useRef(onChange)
  changed.current = onChange
  const initial = useRef({ value, disabled })

  useEffect(() => {
    if (!host.current) return
    const highlight = new Compartment()
    const editor = new EditorView({
      parent: host.current,
      state: EditorState.create({
        doc: initial.current.value,
        extensions: [
          EditorView.cspNonce.of(getNonce() ?? ""),
          editing.current.of(editable(initial.current.disabled)),
          lineNumbers(),
          history(),
          multiCursor,
          drawSelection(),
          EditorView.lineWrapping,
          keymap.of([...editorKeymap, ...historyKeymap]),
          editorTheme,
          descriptionTheme,
          highlight.of(highlighting()),
          markdown({ codeLanguages: languages }),
          placeholder(DESCRIPTION_PLACEHOLDER),
          EditorView.contentAttributes.of({ "aria-label": DESCRIPTION_LABEL }),
          EditorView.updateListener.of(update => {
            if (update.docChanged) changed.current(update.state.sliceDoc())
          }),
        ],
      }),
    })
    const unfollow = followTheme(editor, highlight)
    view.current = editor
    return () => {
      unfollow()
      view.current = null
      editor.destroy()
    }
  }, [])

  useEffect(() => {
    const editor = view.current
    if (!editor || editor.state.sliceDoc() === value) return
    editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: value } })
  }, [value])

  useEffect(() => {
    view.current?.dispatch({ effects: editing.current.reconfigure(editable(disabled)) })
  }, [disabled])

  return <div ref={host} data-testid="card-description"
    className="overflow-hidden rounded-lg border border-input transition-colors focus-within:border-ring focus-within:ring-3 focus-within:ring-ring/50 text-sm" />
}
