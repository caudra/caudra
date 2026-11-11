import { useEffect, useRef } from "react"
import { Compartment, EditorState } from "@codemirror/state"
import { EditorView, drawSelection, highlightActiveLine, keymap, lineNumbers } from "@codemirror/view"
import { history, historyKeymap, indentWithTab } from "@codemirror/commands"
import { bracketMatching, defaultHighlightStyle, indentOnInput, syntaxHighlighting } from "@codemirror/language"
import { oneDarkHighlightStyle } from "@codemirror/theme-one-dark"
import { getNonce } from "get-nonce"

import { watchEditorSelection } from "@/chat/cite-source"
import { compareConflict, conflictMarkers } from "./conflict-markers"
import { language } from "./language"
import { minimap, minimapHighlight } from "./minimap"
import { useMinimap } from "./minimap-setting"
import { editorKeymap, multiCursor } from "./multi-cursor"
import { stickyScroll } from "./sticky-scroll"
import { setWordWrap, wordWrap, wrapSlot } from "./word-wrap"
import { useWordWrap } from "./word-wrap-setting"

const minimapSlot = new Compartment()
const compareSlot = new Compartment()

/** `reveal` scrolls to `line` again whenever it changes. Without `onChange` the text is read-only.
 * With `compare`, each conflict block offers to open the merge editor at it. */
type Props = { path: string; value: string; line: number; column?: number; reveal: number; onChange?: (value: string) => void; save?: () => void; compare?: (index: number) => void }

export const editorTheme = EditorView.theme({
  "&": { height: "100%", backgroundColor: "var(--background)", color: "var(--foreground)" },
  ".cm-scroller": { overflow: "auto", overscrollBehavior: "contain", fontFamily: "var(--font-mono)", lineHeight: "1.6" },
  ".cm-content": { padding: "12px 0", caretColor: "var(--foreground)" },
  ".cm-gutters": { backgroundColor: "var(--muted)", color: "var(--muted-foreground)", border: "none" },
  ".cm-activeLine": { backgroundColor: "color-mix(in srgb, var(--accent) 50%, transparent)" },
  ".cm-activeLineGutter": { backgroundColor: "var(--accent)" },
  ".cm-cursor, .cm-cursor-secondary": { borderLeftColor: "var(--foreground)" },
  ".cm-selectionMatch": { backgroundColor: "color-mix(in srgb, var(--primary) 12%, transparent)" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground": { backgroundColor: "color-mix(in srgb, var(--primary) 25%, transparent)" },
  "&.cm-focused": { outline: "none" },
})

export const typeOverSelection = EditorView.domEventHandlers({ beforeinput(event, view) {
  if (view.state.readOnly || !event.cancelable || event.isComposing || view.composing || event.inputType !== "insertText" || event.data === null || view.state.selection.ranges.every(range => range.empty)) return false
  // Native selection replacement copies syntax colors into inline styles blocked by CSP.
  event.preventDefault()
  view.dispatch(view.state.replaceSelection(event.data), { userEvent: "input.type", scrollIntoView: true })
  return true
} })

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
  const current = useRef(props)
  current.current = props
  const [showMinimap] = useMinimap()
  const [wrap] = useWordWrap()
  useEffect(() => {
    if (!host.current) return
    const syntax = new Compartment()
    const highlight = new Compartment()
    const editor = new EditorView({ parent: host.current, state: EditorState.create({
      doc: current.current.value,
      extensions: [
        EditorView.cspNonce.of(getNonce() ?? ""), EditorState.readOnly.of(!current.current.onChange), lineNumbers(), history(), drawSelection(), highlightActiveLine(),
        indentOnInput(), bracketMatching(), highlight.of(highlighting()), wrapSlot.of(wordWrap(wrap)), multiCursor,
        EditorState.lineSeparator.of(current.current.value.includes("\r\n") ? "\r\n" : "\n"),
        keymap.of([{ key: "Mod-s", run: () => { current.current.save?.(); return true } }, ...editorKeymap, ...historyKeymap, indentWithTab]),
        EditorView.contentAttributes.of({ "aria-label": `Editor for ${props.path}`, spellcheck: "false", autocapitalize: "off", autocorrect: "off" }),
        typeOverSelection,
        EditorView.updateListener.of(update => { if (update.docChanged) current.current.onChange?.(update.state.sliceDoc()) }),
        editorTheme, syntax.of([]), minimapSlot.of([]), compareSlot.of([]), stickyScroll, conflictMarkers,
      ],
    }) })
    view.current = editor
    const unwatch = watchEditorSelection(host.current, () => {
      const { from, to, empty } = editor.state.selection.main
      const { doc } = editor.state
      return empty ? null : { text: editor.state.sliceDoc(from, to), from: doc.lineAt(from).number, to: doc.lineAt(Math.max(from, to - 1)).number }
    })
    const unfollow = followTheme(editor, highlight)
    let disposed = false
    void language(props.path).then(extension => { if (!disposed) editor.dispatch({ effects: syntax.reconfigure(extension ?? []) }) })
    return () => { disposed = true; unwatch(); unfollow(); view.current = null; editor.destroy() }
  }, [props.path])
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
    const editor = view.current
    if (!editor) return
    const line = editor.state.doc.line(Math.min(props.line, editor.state.doc.lines))
    const position = line.from + Math.min((props.column ?? 1) - 1, line.length)
    editor.dispatch({ selection: { anchor: position }, effects: EditorView.scrollIntoView(position, { y: "center" }) })
  }, [props.line, props.column, props.reveal, props.path])
  return <div className="wb-editor min-h-0 flex-1" ref={host} data-cite={props.path} />
}
