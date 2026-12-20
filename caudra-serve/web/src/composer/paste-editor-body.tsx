import { useEffect, useRef, type RefObject } from "react"
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands"
import { Compartment, EditorState } from "@codemirror/state"
import { EditorView, drawSelection, highlightActiveLine, keymap, lineNumbers } from "@codemirror/view"
import { getNonce } from "get-nonce"

import { editorTheme } from "#web/workbench/editor-theme"
import { find } from "#web/workbench/find"
import { followTheme, highlighting } from "#web/workbench/highlighting"
import { language } from "#web/workbench/language"

export const PASTE_EDITOR_LABEL = "Pasted text"

/** Text with line numbers, find, and its own undo, starting from `value`.
 * `path` names the file whose language colours it, if any. Without
 * `onChange` the text is read-only and the editor leaves focus where it is;
 * with it, the editor takes focus on mount unless `autoFocus` is false. `view` holds the editor while it shows. */
export function PasteEditorBody({
  value,
  onChange,
  view,
  label = PASTE_EDITOR_LABEL,
  path,
  autoFocus = true
}: {
  value: string
  onChange?: (value: string) => void
  view?: RefObject<EditorView | null>
  label?: string
  path?: string
  autoFocus?: boolean
}) {
  const host = useRef<HTMLDivElement>(null)
  const changed = useRef(onChange)
  changed.current = onChange
  const initial = useRef({ value, editable: onChange !== undefined, label, path, autoFocus })

  useEffect(() => {
    if (!host.current) return
    const { value, editable, label, path, autoFocus } = initial.current
    const highlight = new Compartment()
    const syntax = new Compartment()
    const editor = new EditorView({
      parent: host.current,
      state: EditorState.create({
        doc: value,
        extensions: [
          EditorView.cspNonce.of(getNonce() ?? ""),
          EditorState.readOnly.of(!editable),
          EditorView.editable.of(editable),
          lineNumbers(),
          history(),
          drawSelection(),
          highlightActiveLine(),
          EditorView.lineWrapping,
          find,
          keymap.of([...defaultKeymap, ...historyKeymap]),
          editorTheme,
          highlight.of(highlighting()),
          syntax.of([]),
          EditorView.contentAttributes.of({ "aria-label": label, spellcheck: "false", autocapitalize: "off", autocorrect: "off" }),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) changed.current?.(update.state.sliceDoc())
          })
        ]
      })
    })
    let live = true
    if (path)
      void language(path).then((support) => {
        if (live && support) editor.dispatch({ effects: syntax.reconfigure(support) })
      })
    const unfollow = followTheme(editor, highlight)
    if (view) view.current = editor
    if (editable && autoFocus) editor.focus()
    return () => {
      live = false
      unfollow()
      if (view) view.current = null
      editor.destroy()
    }
  }, [view])

  return <div ref={host} className="min-h-0 flex-1 overflow-hidden rounded-md border" data-testid="paste-editor-body" />
}
