import { EditorView } from "@codemirror/view"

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
