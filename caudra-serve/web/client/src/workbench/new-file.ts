/** The kinds of file the New menu and Home create on disk, each from an empty document but a
 * Typst document, which starts from a template. */
export type NewFileKind = "markdown" | "sheet" | "drawing" | "document"

export interface NewFileType {
  /** What the New menu offers, ending in an ellipsis because a dialog asks where it goes. */
  menuLabel: string
  /** Home's shorter name for it. */
  shortLabel: string
  title: string
  extension: string
}

export const NEW_FILE_TYPES: Record<NewFileKind, NewFileType> = {
  markdown: { menuLabel: "Markdown file…", shortLabel: "Markdown", title: "New Markdown file", extension: "md" },
  sheet: { menuLabel: "Spreadsheet…", shortLabel: "Spreadsheet", title: "New spreadsheet", extension: "xlsx" },
  drawing: { menuLabel: "Excalidraw drawing…", shortLabel: "Drawing", title: "New Excalidraw drawing", extension: "excalidraw" },
  document: { menuLabel: "Typst document…", shortLabel: "Document", title: "New Typst document", extension: "typ" },
}

export const NEW_FILE_KINDS = Object.keys(NEW_FILE_TYPES) as NewFileKind[]

const NEW_FILE_STEM = "untitled"

/** The name a new file of `kind` starts with. */
export function newFileName(kind: NewFileKind): string {
  return `${NEW_FILE_STEM}.${NEW_FILE_TYPES[kind].extension}`
}

/** The text of a drawing with nothing drawn yet, as the drawing editor saves one. */
export const EMPTY_DRAWING = JSON.stringify(
  { type: "excalidraw", version: 2, source: "https://caudra.ai", elements: [], appState: { viewBackgroundColor: "#ffffff" }, files: {} },
  null,
  2
)
