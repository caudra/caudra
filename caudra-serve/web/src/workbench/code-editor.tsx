import { useEffect, useRef, useState } from "react"
import { Compartment, EditorState } from "@codemirror/state"
import { EditorView, drawSelection, highlightActiveLine, lineNumbers } from "@codemirror/view"
import { openSearchPanel } from "@codemirror/search"
import { getNonce } from "get-nonce"

import { watchEditorSelection, type EditorCite } from "#web/chat/cite-source"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { configureIntel, intelSlot, updateDiagnostics, type IntelBinding, type Problems } from "#web/intel/extensions"
import { positionAt } from "#web/intel/positions"
import { changeGutter, setChanges, type FileChanges } from "./change-gutter"
import { compareConflict, conflictMarkers } from "./conflict-markers"
import { editing, reading } from "./editing"
import { editorTheme } from "./editor-theme"
import { find } from "./find"
import { folding } from "./fold"
import { followTheme, highlighting } from "./highlighting"
import { editorLanguage } from "./language"
import { PLAIN_TEXT } from "./language-names"
import { minimap } from "./minimap"
import { useMinimap } from "./minimap-setting"
import { occurrences } from "./occurrences"
import { stickyScroll } from "./sticky-scroll"
import { setWordWrap, wordWrap, wrapSlot } from "./word-wrap"
import { useWordWrap } from "./word-wrap-setting"

const minimapSlot = new Compartment()
const compareSlot = new Compartment()
const separatorSlot = new Compartment()
const CRLF = "\r\n"
const LF = "\n"

/** The line break `text` uses, which the editor splits it by and joins it with again. */
const lineBreakOf = (text: string) => (text.includes(CRLF) ? CRLF : LF)

/** `cite` makes what the person selects into the context the composer quotes, in place of lines of `path`.
 * `reveal` scrolls to `line` again whenever it changes, and `find` opens the find panel. Without
 * `onChange` the text is read-only. With `compare`, each conflict block offers to open the merge editor at it.
 * `language` names the syntax to show over the one `path` suggests, and `onLanguage` hears the name of the one shown.
 * `autoFocus` takes the keyboard on mount. `problems` marks what an owner found beside the code intelligence.
 * `onTopLine` hears the first line shown each time the person scrolls, at most once a frame, and
 * `scrollTo` brings its line to the top whenever its nonce changes, leaving the cursor and focus alone. */
type Props = { path: string; cite?: EditorCite; language?: string; onLanguage?: (name: string) => void; autoFocus?: boolean; value: string; line: number; column?: number; reveal: number; find?: number; onChange?: (value: string) => void; save?: () => void; compare?: (index: number) => void; changes?: FileChanges; intel?: IntelBinding; problems?: Problems; onTopLine?: (line: number) => void; scrollTo?: { line: number; nonce: number } }

export default function CodeEditor(props: Props) {
  const host = useRef<HTMLDivElement>(null)
  const view = useRef<EditorView | null>(null)
  const [syntax] = useState(() => new Compartment())
  const current = useRef(props)
  current.current = props
  /** The line `scrollTo` last brought to the top, whose scroll is no person's. */
  const placed = useRef<number | null>(null)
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
        separatorSlot.of(EditorState.lineSeparator.of(lineBreakOf(current.current.value))),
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
    }, picked => current.current.cite?.(picked) ?? null)
    const unfollow = followTheme(editor, highlight)
    let scrolled = 0
    const onScroll = () => {
      if (scrolled || !current.current.onTopLine) return
      scrolled = requestAnimationFrame(() => {
        scrolled = 0
        const top = editor.state.doc.lineAt(editor.lineBlockAtHeight(editor.scrollDOM.scrollTop).from).number
        if (top === placed.current) return
        placed.current = null
        current.current.onTopLine?.(top)
      })
    }
    editor.scrollDOM.addEventListener("scroll", onScroll, { passive: true })
    return () => { if (focusing !== null) cancelAnimationFrame(focusing); cancelAnimationFrame(scrolled); editor.scrollDOM.removeEventListener("scroll", onScroll); unwatch(); unfollow(); view.current = null; editor.destroy() }
  }, [props.path])
  useEffect(() => {
    const editor = view.current
    if (!editor || !props.scrollTo) return
    const line = editor.state.doc.line(Math.max(1, Math.min(props.scrollTo.line, editor.state.doc.lines)))
    placed.current = line.number
    editor.dispatch({ effects: EditorView.scrollIntoView(line.from, { y: "start" }) })
  }, [props.scrollTo?.nonce])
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
    if (!editor || editor.state.sliceDoc() === props.value) return
    const lineBreak = lineBreakOf(props.value)
    if (editor.state.lineBreak !== lineBreak) editor.dispatch({ effects: separatorSlot.reconfigure(EditorState.lineSeparator.of(lineBreak)) })
    editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: props.value } })
  }, [props.value])
  useEffect(() => {
    if (view.current && (props.intel || props.problems)) updateDiagnostics(view.current, props.path, props.intel, props.problems)
  }, [props.intel, props.path, props.value, props.problems])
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
