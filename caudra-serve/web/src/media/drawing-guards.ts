import { byteLength } from "@/composer/draft"
import { IMAGE_TYPES } from "@/drawing/image-size"
import { openDrawing, readOnlyReasons } from "@/drawing/scene"
import { undecodedImages } from "./drawing-images"
import { DROP_REFUSED, EMBED_REFUSED, IMAGE_REFUSED, SCENE_REFUSED, WEB_IMAGE_REFUSED } from "./drawing-words"

/** The image types an editor takes: those a picture of the drawing draws. */
const TAKEN_IMAGES: ReadonlySet<string> = new Set(IMAGE_TYPES)
/** The element types a paste never brings in: web embeds, web pages, and AI frames. */
const REFUSED_ELEMENTS: ReadonlySet<string> = new Set(["embeddable", "iframe", "magicframe"])
/** The node the pinned Excalidraw makes of an image in pasted HTML, whose URL it fetches. */
const WEB_IMAGE = "imageUrl"
/** The keyword of the text chunk in which Excalidraw keeps a whole scene inside a PNG it exports. */
const PNG_SCENE = new TextEncoder().encode("application/vnd.excalidraw+json")
const PNG = "image/png"
const IMAGE = "image"
const NONE: ReadonlySet<string> = new Set()

/** An element of an editor's scene, as far as the image check reads it. */
export interface Placed {
  id: string
  type: string
  isDeleted?: boolean
  fileId?: string | null
}

/** What a paste hands the editor, as the pinned Excalidraw parses it. */
export interface Pasted {
  elements?: readonly { type: string }[]
  files?: Readonly<Record<string, { mimeType: string }>>
  mixedContent?: readonly { type: string }[]
}

/** Why the editor refuses a paste of `pasted`, or null for one it takes: its own elements, apart
 * from web embeds and AI frames, with images only of the types a picture draws, and pasted HTML
 * without images, which the package would fetch from the web. */
export function pasteRefusal({ elements = [], files = {}, mixedContent = [] }: Pasted): string | null {
  if (elements.some(({ type }) => REFUSED_ELEMENTS.has(type))) return EMBED_REFUSED
  if (Object.values(files).some(({ mimeType }) => !TAKEN_IMAGES.has(mimeType))) return IMAGE_REFUSED
  if (mixedContent.some(({ type }) => type === WEB_IMAGE)) return WEB_IMAGE_REFUSED
  return null
}

/** Why the editor refuses a drop of `files`, or null for image files of the types a picture draws.
 * The editor hands on only the files, never a link or markup dropped with them. */
export function dropRefusal(files: ArrayLike<{ type: string }>): string | null {
  if (files.length === 0) return DROP_REFUSED
  return Array.from(files).every(({ type }) => TAKEN_IMAGES.has(type)) ? null : IMAGE_REFUSED
}

/** Why the editor refuses to put `file` into the drawing as an image, or null for an image of a
 * type a picture draws. The pinned Excalidraw asks for each image it inserts, however it came. */
export function imageRefusal({ type }: { type: string }): string | null {
  return TAKEN_IMAGES.has(type) ? null : IMAGE_REFUSED
}

/** Why the editor refuses a drop of `files` after reading them, or null: a PNG that holds a whole
 * Excalidraw scene, which the pinned Excalidraw opens in place of the drawing. */
export async function sceneRefusal(files: readonly Blob[]): Promise<string | null> {
  for (const file of files) if (file.type === PNG && holds(new Uint8Array(await file.arrayBuffer()), PNG_SCENE)) return SCENE_REFUSED
  return null
}

function holds(bytes: Uint8Array, part: Uint8Array): boolean {
  outer: for (let start = 0; start + part.length <= bytes.length; start++) {
    for (let at = 0; at < part.length; at++) if (bytes[start + at] !== part[at]) continue outer
    return true
  }
  return false
}

/** Keeps an editor's drawing one the viewer opens as a picture again, and so one it lets you edit:
 * each image added to the scene, however it came, must leave the file within the gate the viewer
 * opens drawings with. That is the bytes limit, the work the picture costs, and the pixels images
 * decode to, with each added image decoding whole in this browser. */
export class ImageGate {
  #shown: ReadonlySet<string> | null = null

  /** The image elements of `elements` shown since the last call that the drawing would not take,
   * all of them when the file `text()` writes for the scene is past the gate, else none. The first
   * call takes the images the drawing opened with. */
  async refused(elements: readonly Placed[], files: Readonly<Record<string, unknown>>, text: () => string): Promise<ReadonlySet<string>> {
    const shown = shownImages(elements, files)
    const before = this.#shown ?? shown
    this.#shown = shown
    const added = new Set([...shown].filter((id) => !before.has(id)))
    if (added.size === 0) return NONE
    return (await opensWhole(text(), elements, added)) ? NONE : added
  }
}

/** The ids of the image elements in `elements` that show an image `files` holds. */
function shownImages(elements: readonly Placed[], files: Readonly<Record<string, unknown>>): Set<string> {
  const shown = new Set<string>()
  for (const { id, type, isDeleted, fileId } of elements) if (type === IMAGE && !isDeleted && fileId && Object.hasOwn(files, fileId)) shown.add(id)
  return shown
}

/** Whether the drawing file `text` opens as a picture that shows every element, the images of the
 * elements `added` decoding whole. */
async function opensWhole(text: string, elements: readonly Placed[], added: ReadonlySet<string>): Promise<boolean> {
  const opened = openDrawing(text, byteLength(text))
  if ("refused" in opened || readOnlyReasons(opened).length > 0) return false
  const files = new Set(elements.flatMap(({ id, fileId }) => (added.has(id) && fileId ? [fileId] : [])))
  const { images } = opened.scene
  const undecoded = await undecodedImages({ files: opened.scene.files, images: new Map([...images].filter(([id]) => files.has(id))) })
  return undecoded.size === 0
}
