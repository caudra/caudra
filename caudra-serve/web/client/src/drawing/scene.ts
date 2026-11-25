/** The largest drawing file that opens: the bound the `drawing` module and the workbench read
 * files within. */
export const MAX_DRAWING_BYTES = 8 * 1024 * 1024
/** The most elements a drawing that opens may hold, as the `drawing` module bounds them. */
export const MAX_DRAWING_ELEMENTS = 20_000
/** The file format version the pinned Excalidraw reads and writes. */
const FORMAT_VERSION = 2
const FILE_TYPE = "excalidraw"
const DEFAULT_BACKGROUND = "#ffffff"
/** The element types the pinned version restores. It drops any other type on open. */
const KNOWN_TYPES: ReadonlySet<string> = new Set([
  "rectangle", "diamond", "ellipse", "text", "arrow", "line", "draw", "freedraw", "image", "frame", "magicframe",
  "iframe", "embeddable", "stickynote",
])
const BINDINGS = ["startBinding", "endBinding"]
/** Binding fields of the schema 0.18.1 and older write, which the pinned version rewrites. */
const OTHER_BINDING_FIELDS = ["focus", "gap"]
/** The unknown element types a reason names before it counts the rest. */
const MAX_NAMED_TYPES = 5
/** The characters of the file's own text a reason quotes before it cuts the rest. */
const MAX_QUOTED_CHARS = 200
const ELLIPSIS = "…"
const NO_VERSION = "none"
/** What starts the address of an image the file holds itself. */
const DATA_URL = "data:"
export const TOO_LARGE = `it is over the ${MAX_DRAWING_BYTES / 1024 / 1024} MiB limit for drawings`
export const OTHER_BINDINGS = "its arrow bindings use the schema of another Excalidraw version"
export const UNADDRESSED = "some of its elements have no id or share one"
export const IMAGE_ELSEWHERE = "it names an image the file does not hold"
export const UNKNOWN_TYPES = "it holds element types this build does not know"

type Fields = Readonly<Record<string, unknown>>

/** A drawing's scene as its file holds it: the elements for the package's own restore, which
 * checks each one, and the settings an export reads. */
export interface DrawingScene {
  elements: readonly Fields[]
  /** The canvas colour the file sets. */
  background: string
  /** The images the file embeds, by id. */
  files: Fields
}

/** A drawing file once opened: its scene with the reasons this build must not write it back,
 * or the reason it does not draw at all, which keeps a render from ever leaving part out. */
export type OpenedDrawing = { scene: DrawingScene; readOnly: string[] } | { refused: string }

/** The drawing the file `text` of `size` bytes holds, read the way the `drawing` module reads it. */
export function openDrawing(text: string, size: number): OpenedDrawing {
  if (size > MAX_DRAWING_BYTES) return { refused: TOO_LARGE }
  let document: unknown
  try {
    document = JSON.parse(text)
  } catch (error) {
    return { refused: notDrawing(error instanceof Error ? error.message : String(error)) }
  }
  if (!isFields(document)) return { refused: notDrawing("the file is not a JSON object") }
  if (document.type !== FILE_TYPE) return { refused: notDrawing(`its type is not "${FILE_TYPE}"`) }
  const { elements, appState, files } = document
  if (!Array.isArray(elements)) return { refused: notDrawing("it has no elements list") }
  if (!elements.every(isFields)) return { refused: notDrawing("an element is not a JSON object") }
  if (elements.length > MAX_DRAWING_ELEMENTS)
    return { refused: `it holds ${elements.length} elements, over the ${MAX_DRAWING_ELEMENTS}-element limit` }
  const unknown = [...new Set(elements.map(kindOf).filter((kind) => !KNOWN_TYPES.has(kind)))].sort()
  if (unknown.length > 0) return { refused: `${UNKNOWN_TYPES}: ${named(unknown)}` }
  const images = isFields(files) ? files : {}
  if (!Object.values(images).every(heldImage)) return { refused: IMAGE_ELSEWHERE }
  const background = isFields(appState) && typeof appState.viewBackgroundColor === "string" ? appState.viewBackgroundColor : DEFAULT_BACKGROUND
  return { scene: { elements, background, files: images }, readOnly: readOnly(document.version, elements) }
}

/** Whether `file` is an image the drawing holds as a `data:` URL, which drawing it never fetches. */
function heldImage(file: unknown): boolean {
  return isFields(file) && typeof file.dataURL === "string" && file.dataURL.startsWith(DATA_URL)
}

/** Whether `scene` draws nothing: it holds no elements, or only deleted ones. */
export function emptyScene({ elements }: DrawingScene): boolean {
  return elements.every((element) => element.isDeleted === true)
}

/** Why the editor must not write a drawing back that it can draw: a format version other than the
 * one it writes, the binding schema of another version, or elements it could not address. */
function readOnly(version: unknown, elements: readonly Fields[]): string[] {
  const reasons: string[] = []
  if (version !== FORMAT_VERSION)
    reasons.push(`it is format version ${version === undefined ? NO_VERSION : capped(JSON.stringify(version))}, and this build writes only version ${FORMAT_VERSION}`)
  const otherBindings = elements.some((element) =>
    BINDINGS.some((key) => {
      const binding = element[key]
      return isFields(binding) && OTHER_BINDING_FIELDS.some((field) => Object.hasOwn(binding, field))
    }))
  if (otherBindings) reasons.push(OTHER_BINDINGS)
  const ids = elements.map(({ id }) => id)
  if (ids.some((id) => typeof id !== "string" || id === "") || new Set(ids).size !== ids.length) reasons.push(UNADDRESSED)
  return reasons
}

function notDrawing(problem: string): string {
  return `it is not an Excalidraw drawing: ${problem}`
}

function kindOf(element: Fields): string {
  return typeof element.type === "string" ? element.type : ""
}

function named(kinds: string[]): string {
  const shown = kinds.slice(0, MAX_NAMED_TYPES).map((kind) => JSON.stringify(capped(kind)))
  if (kinds.length > MAX_NAMED_TYPES) shown.push(`and ${kinds.length - MAX_NAMED_TYPES} more`)
  return shown.join(", ")
}

function capped(text: string): string {
  let cut = 0
  let count = 0
  for (const character of text) {
    if (count === MAX_QUOTED_CHARS) return `${text.slice(0, cut)}${ELLIPSIS}`
    cut += character.length
    count++
  }
  return text
}

function isFields(value: unknown): value is Fields {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}
