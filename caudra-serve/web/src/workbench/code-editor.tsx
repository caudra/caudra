import { useEffect, useRef, useState } from "react"
import { Compartment, EditorState } from "@codemirror/state"
import { EditorView, drawSelection, highlightActiveLine, lineNumbers } from "@codemirror/view"
import { defaultHighlightStyle, syntaxHighlighting } from "@codemirror/language"
import { openSearchPanel } from "@codemirror/search"
import { oneDarkHighlightStyle } from "@codemirror/theme-one-dark"
import { getNonce } from "get-nonce"

import { watchEditorSelection } from "#web/chat/cite-source"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { configureIntel, intelSlot, updateDiagnostics, type IntelBinding } from "#web/intel/extensions"
import { positionAt } from "#web/intel/positions"
import { changeGutter, setChanges, type FileChanges } from "./change-gutter"
import { compareConflict, conflictMarkers } from "./conflict-markers"
import { editing, reading } from "./editing"
import { find } from "./find"
import { folding } from "./fold"
import { editorLanguage } from "./language"
import { PLAIN_TEXT } from "./language-names"
import { minimap } from "./minimap"
import { minimapHighlight } from "./minimap-frame"
import { useMinimap } from "./minimap-setting"
import { occurrences } from "./occurrences"
import { stickyScroll } from "./sticky-scroll"
import { setWordWrap, wordWrap, wrapSlot } from "./word-wrap"
import { useWordWrap } from "./word-wrap-setting"

const minimapSlot = new Compartment()
const compareSlot = new Compartment()

/** `reveal` scrolls to `line` again whenever it changes, and `find` opens the find panel. Without
 * `onChange` the text is read-only. With `compare`, each conflict block offers to open the merge editor at it.
 * `language` names the syntax to show over the one `path` suggests, and `onLanguage` hears the name of the one shown.
 * `autoFocus` takes the keyboard on mount. */
type Props = { path: string; language?: string; onLanguage?: (name: string) => void; autoFocus?: boolean; value: string; line: number; column?: number; reveal: number; find?: number; onChange?: (value: string) => void; save?: () => void; compare?: (index: number) => void; changes?: FileChanges; intel?: IntelBinding }

export const editorTheme = EditorView.theme({
  "&": { height: "100%", backgroundColor: "var(--background)", color: "var(--foreground)" },
  ".cm-scroller": { overflow: "auto", overscrollBehavior: "contain", fontFamily: "var(--font-mono)", lineHeight: "1.6" },
  ".cm-content": { padding: "12px 0", caretColor: "var(--foreground)" },
  ".cm-gutters": { backgroundColor: "var(--muted)", color: "var(--muted-foreground)", border: "none" },
  ".cm-activeLine": { backgroundColor: "color-mix(in srgb, var(--accent) 50%, transparent)" },
  ".cm-activeLineGutter": { backgroundColor: "var(--accent)" },
  ".cm-cursor, .cm-cursor-secondary": { borderLeftColor: "var(--foreground)" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground": { backgroundColor: "color-mix(in srgb, var(--primary) 25%, transparent)" },
  "&.cm-focused": { outline: "none" },
})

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

export default function CodeEditor(props: Props) {
  const host = useRef<HTMLDivElement>(null)
  const view = useRef<EditorView | null>(null)
  const [syntax] = useState(() => new Compartment())
  const current = useRef(props)
  current.current = props
  const [showMinimap] = useMinimap()
  const [wrap] = useWordWrap()
  useEffect(() => {
    if (!host.current) return
    const highlight = new Compartment()
    const editor = new EditorView({ parent: host.current, state: EditorState.create({
      doc: current.current.value,
      extensions: [
        EditorView.cspNonce.of(getNonce() ?? ""), EditorState.readOnly.of(!current.current.onChange), lineNumbers(), changeGutter, folding, drawSelection(), highlightActiveLine(),
        highlight.of(highlighting()), wrapSlot.of(wordWrap(wrap)), occurrences,
        EditorState.lineSeparator.of(current.current.value.includes("\r\n") ? "\r\n" : "\n"),
        find, current.current.onChange ? editing({ path: props.path, save: () => current.current.save?.() }) : reading({ path: props.path }),
        EditorView.contentAttributes.of({ "aria-label": `Editor for ${props.path}`, spellcheck: "false", autocapitalize: "off", autocorrect: "off" }),
        EditorView.updateListener.of(update => {
          if (update.docChanged) current.current.onChange?.(update.state.sliceDoc())
          if (update.selectionSet || update.docChanged) current.current.intel?.cursor?.(positionAt(update.state.doc, update.state.selection.main.head))
        }),
        editorTheme, syntax.of([]), minimapSlot.of([]), compareSlot.of([]), intelSlot.of([]), stickyScroll, conflictMarkers,
      ],
    }) })
    view.current = editor
    const focusing = current.current.autoFocus ? requestAnimationFrame(() => moveKeyboardTo(editor.contentDOM)) : null
    const unwatch = watchEditorSelection(host.current, () => {
      const { from, to, empty } = editor.state.selection.main
      const { doc } = editor.state
      return empty ? null : { text: editor.state.sliceDoc(from, to), from: doc.lineAt(from).number, to: doc.lineAt(Math.max(from, to - 1)).number }
    })
    const unfollow = followTheme(editor, highlight)
    return () => { if (focusing !== null) cancelAnimationFrame(focusing); unwatch(); unfollow(); view.current = null; editor.destroy() }
  }, [props.path])
  useEffect(() => {
    if (view.current && props.onChange) configureIntel(view.current, props.path, props.intel && { ...props.intel, open: target => current.current.intel?.open(target), references: position => current.current.intel?.references?.(position), problem: (position, direction) => current.current.intel?.problem?.(position, direction) })
  }, [props.path, props.intel?.runtime, props.intel?.state?.phase, props.intel?.state?.capabilities, props.intel?.state?.status?.state, props.intel?.preferences])
  useEffect(() => {
    const editor = view.current
    let disposed = false
    void editorLanguage(props.language, props.path).then(async description => {
      const extension = description && await description.load()
      if (disposed) return
      editor?.dispatch({ effects: syntax.reconfigure(extension ?? []) })
      current.current.onLanguage?.(description?.name ?? PLAIN_TEXT)
    })
    return () => { disposed = true }
  }, [props.language, props.path])
  useEffect(() => {
    view.current?.dispatch({ effects: minimapSlot.reconfigure(showMinimap ? minimap : []) })
  }, [showMinimap, props.path])
  useEffect(() => {
    if (view.current) setWordWrap(view.current, wrap)
  }, [wrap, props.path])
  const comparable = props.compare !== undefined
  useEffect(() => {
    view.current?.dispatch({ effects: compareSlot.reconfigure(comparable ? compareConflict.of(index => current.current.compare?.(index)) : []) })
  }, [comparable, props.path])
  useEffect(() => {
    const editor = view.current
    if (editor && editor.state.sliceDoc() !== props.value) editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: props.value } })
  }, [props.value])
  useEffect(() => {
    if (view.current && props.intel) updateDiagnostics(view.current, props.path, props.intel)
  }, [props.intel, props.path, props.value])
  useEffect(() => {
    view.current?.dispatch({ effects: setChanges.of(props.changes ?? null) })
  }, [props.changes, props.path])
  useEffect(() => {
    const editor = view.current
    if (!editor) return
    const line = editor.state.doc.line(Math.min(props.line, editor.state.doc.lines))
    const position = line.from + Math.min((props.column ?? 1) - 1, line.length)
    editor.dispatch({ selection: { anchor: position }, effects: EditorView.scrollIntoView(position, { y: "center" }) })
  }, [props.line, props.column, props.reveal, props.path])
  useEffect(() => {
    if (props.find && view.current) openSearchPanel(view.current)
  }, [props.find])
  return <div className="wb-editor min-h-0 flex-1" ref={host} data-cite={props.path} />
}
