import { useEffect, useRef } from "react"
import { Compartment, EditorState } from "@codemirror/state"
import { EditorView, drawSelection, highlightActiveLine, keymap, lineNumbers } from "@codemirror/view"
import { history, historyKeymap, indentWithTab } from "@codemirror/commands"
import { bracketMatching, defaultHighlightStyle, indentOnInput, syntaxHighlighting } from "@codemirror/language"
import { oneDarkHighlightStyle } from "@codemirror/theme-one-dark"
import { getNonce } from "get-nonce"

import { watchEditorSelection } from "@/chat/cite-source"
import { conflictMarkers } from "./conflict-markers"
import { minimap, minimapHighlight } from "./minimap"
import { useMinimap } from "./minimap-setting"
import { editorKeymap, multiCursor } from "./multi-cursor"
import { stickyScroll } from "./sticky-scroll"

const minimapSlot = new Compartment()

/** `reveal` scrolls to `line` again whenever it changes. Without `onChange` the text is read-only. */
type Props = { path: string; value: string; line: number; column?: number; reveal: number; onChange?: (value: string) => void; save?: () => void }

async function language(path: string) {
  const extension = path.split(".").at(-1)?.toLowerCase()
  switch (extension) {
    case "js": case "jsx": case "mjs": case "ts": case "tsx":
      return (await import("@codemirror/lang-javascript")).javascript({ jsx: extension.endsWith("x"), typescript: extension === "ts" || extension === "tsx" })
    case "rs": return (await import("@codemirror/lang-rust")).rust()
    case "json": return (await import("@codemirror/lang-json")).json()
    case "py": return (await import("@codemirror/lang-python")).python()
    case "md": case "mdx": return (await import("@codemirror/lang-markdown")).markdown()
    case "css": return (await import("@codemirror/lang-css")).css()
    case "html": case "htm": return (await import("@codemirror/lang-html")).html()
    default: return []
  }
}

export default function CodeEditor(props: Props) {
  const host = useRef<HTMLDivElement>(null)
  const view = useRef<EditorView | null>(null)
  const current = useRef(props)
  current.current = props
  const [showMinimap] = useMinimap()
  useEffect(() => {
    if (!host.current) return
    const syntax = new Compartment()
    const highlight = new Compartment()
    const highlighting = () => {
      const style = document.documentElement.classList.contains("dark") ? oneDarkHighlightStyle : defaultHighlightStyle
      return [syntaxHighlighting(style), minimapHighlight.of(style)]
    }
    const editor = new EditorView({ parent: host.current, state: EditorState.create({
      doc: current.current.value,
      extensions: [
        EditorView.cspNonce.of(getNonce() ?? ""), EditorState.readOnly.of(!current.current.onChange), lineNumbers(), history(), drawSelection(), highlightActiveLine(),
        indentOnInput(), bracketMatching(), highlight.of(highlighting()), EditorView.lineWrapping, multiCursor,
        EditorState.lineSeparator.of(current.current.value.includes("\r\n") ? "\r\n" : "\n"),
        keymap.of([{ key: "Mod-s", run: () => { current.current.save?.(); return true } }, ...editorKeymap, ...historyKeymap, indentWithTab]),
        EditorView.contentAttributes.of({ "aria-label": `Editor for ${props.path}`, spellcheck: "false", autocapitalize: "off", autocorrect: "off" }),
        EditorView.domEventHandlers({ beforeinput(event, view) {
          if (view.state.readOnly || !event.cancelable || event.isComposing || view.composing || event.inputType !== "insertText" || event.data === null || view.state.selection.ranges.every(range => range.empty)) return false
          // Native selection replacement copies syntax colors into inline styles blocked by CSP.
          event.preventDefault()
          view.dispatch(view.state.replaceSelection(event.data), { userEvent: "input.type", scrollIntoView: true })
          return true
        } }),
        EditorView.updateListener.of(update => { if (update.docChanged) current.current.onChange?.(update.state.sliceDoc()) }),
        EditorView.theme({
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
        }), syntax.of([]), minimapSlot.of([]), stickyScroll, conflictMarkers,
      ],
    }) })
    view.current = editor
    const unwatch = watchEditorSelection(host.current, () => {
      const { from, to, empty } = editor.state.selection.main
      const { doc } = editor.state
      return empty ? null : { text: editor.state.sliceDoc(from, to), from: doc.lineAt(from).number, to: doc.lineAt(Math.max(from, to - 1)).number }
    })
    const theme = new MutationObserver(() => editor.dispatch({ effects: highlight.reconfigure(highlighting()) }))
    theme.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] })
    let disposed = false
    void language(props.path).then(extension => { if (!disposed) editor.dispatch({ effects: syntax.reconfigure(extension) }) })
    return () => { disposed = true; unwatch(); theme.disconnect(); view.current = null; editor.destroy() }
  }, [props.path])
  useEffect(() => {
    view.current?.dispatch({ effects: minimapSlot.reconfigure(showMinimap ? minimap : []) })
  }, [showMinimap, props.path])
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
