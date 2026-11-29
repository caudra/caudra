import { fileSize, IMAGE_TYPES, imageSize } from "@/drawing/image-size"
import { DROP_REFUSED, EMBED_REFUSED, IMAGE_REFUSED, IMAGE_UNREADABLE, imageTooLarge, PASTE_REFUSED, UNFILED_IMAGE, WEB_IMAGE_REFUSED } from "./drawing-words"

/** The image types an editor takes: those a picture of the drawing draws. */
const TAKEN_IMAGES: ReadonlySet<string> = new Set(IMAGE_TYPES)
/** The element types a paste never brings in: web embeds, web pages, and AI frames. */
const REFUSED_ELEMENTS: ReadonlySet<unknown> = new Set(["embeddable", "iframe", "magicframe"])
/** The node the pinned Excalidraw makes of an image in pasted HTML, whose URL it fetches. */
const WEB_IMAGE = "imageUrl"
const IMAGE = "image"
/** The name an image the editor verified goes into the drawing under, which says nothing of its type. */
const VERIFIED_NAME = "image"

type Record_ = Readonly<Record<string, unknown>>

/** An element of an editor's scene, as far as admission reads it. */
export interface Placed {
  id: string
  type: string
  isDeleted?: boolean
  fileId?: string | null
}

/** A scene an editor shows: its elements and the image files it holds by id. */
export interface Shown<E extends Placed = Placed> {
  elements: readonly E[]
  files: Readonly<Record<string, unknown>>
}

/** Why the editor refuses a paste of `pasted`, as the pinned Excalidraw parsed it, or null for one it
 * takes: plain text, a spreadsheet, or its own elements, apart from web embeds and AI frames, with
 * each image they show in a file of its own that holds a whole image, in a `data:` URL of the type it
 * claims, of at most `maxImageBytes`; and pasted HTML without images, which the package would fetch
 * from the web. Whatever it cannot read is refused. */
export function pasteRefusal(pasted: unknown, maxImageBytes: number): string | null {
  try {
    return refusalOf(pasted, maxImageBytes)
  } catch {
    return PASTE_REFUSED
  }
}

function refusalOf(pasted: unknown, maxImageBytes: number): string | null {
  if (!isRecord(pasted)) return PASTE_REFUSED
  const elements = listOf(pasted.elements)
  const mixed = listOf(pasted.mixedContent)
  const files = pasted.files ?? {}
  if (elements === null || mixed === null || !isRecord(files)) return PASTE_REFUSED
  if (elements.some(({ type }) => REFUSED_ELEMENTS.has(type))) return EMBED_REFUSED
  if (mixed.some(({ type }) => type === WEB_IMAGE)) return WEB_IMAGE_REFUSED
  for (const { type, isDeleted, fileId } of elements)
    if (type === IMAGE && isDeleted !== true && (typeof fileId !== "string" || !Object.hasOwn(files, fileId))) return UNFILED_IMAGE
  for (const [id, file] of Object.entries(files)) {
    const refusal = pastedFileRefusal(id, file, maxImageBytes)
    if (refusal) return refusal
  }
  return null
}

function pastedFileRefusal(id: string, file: unknown, maxImageBytes: number): string | null {
  if (!isRecord(file) || file.id !== id || typeof file.mimeType !== "string" || typeof file.dataURL !== "string") return PASTE_REFUSED
  if (!TAKEN_IMAGES.has(file.mimeType) || !file.dataURL.startsWith(`data:${file.mimeType};base64,`)) return IMAGE_REFUSED
  const size = imageSize(file.dataURL)
  if (size?.type !== file.mimeType) return IMAGE_REFUSED
  return size.bytes > maxImageBytes ? imageTooLarge(maxImageBytes) : null
}

function isRecord(value: unknown): value is Record_ {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function listOf(value: unknown): readonly Record_[] | null {
  if (value === undefined || value === null) return []
  return Array.isArray(value) && value.every(isRecord) ? value : null
}

/** Why the editor refuses a drop of `files`, or null for files that each claim an image type a
 * picture draws. The editor hands on only the files, never a link or markup dropped with them. */
export function dropRefusal(files: ArrayLike<{ type: string }>): string | null {
  if (files.length === 0) return DROP_REFUSED
  return Array.from(files).every(({ type }) => TAKEN_IMAGES.has(type)) ? null : IMAGE_REFUSED
}

/** `file` as an image the editor puts into the drawing: its bytes, under the type they say they are,
 * once that is the type it claims and one a picture draws; or why the editor refuses it. Its name,
 * which the pinned Excalidraw would read a type from, stays behind. */
export async function verifiedImage(file: Blob): Promise<File | string> {
  if (!TAKEN_IMAGES.has(file.type)) return IMAGE_REFUSED
  const bytes = new Uint8Array(await file.arrayBuffer())
  return fileSize(bytes)?.type === file.type ? new File([bytes], VERIFIED_NAME, { type: file.type }) : IMAGE_REFUSED
}

/** Keeps an editor's drawing one the viewer opens as a picture again, and so one it lets you edit:
 * each image element shown since the drawing opened goes into what the editor saves only once
 * `check` admits a scene of it and of every image admitted before it. Images wait for their file, and
 * those shown together are checked together, one check at a time, on the latest scene. `refuse` takes
 * the elements a check refused out of the editor, with the check's reason, and again whenever one
 * comes back, as by redo. */
export class Admission<S extends Shown> {
  readonly #check: (scene: S) => Promise<string | null>
  readonly #refuse: (ids: ReadonlySet<string>, reason: string) => void
  /** The images admitted, and those refused with why, by `imageKey`. */
  readonly #admitted = new Set<string>()
  readonly #refused = new Map<string, string>()
  #latest: S | null = null
  #running: Promise<void> | null = null
  /** Images on their way into the editor, which have no element yet. */
  readonly #arriving = new Set<Promise<unknown>>()
  /** Who waits for the next scene, for an image placed that has no file yet. */
  #waiters: (() => void)[] = []

  constructor(check: (scene: S) => Promise<string | null>, refuse: (ids: ReadonlySet<string>, reason: string) => void) {
    this.#check = check
    this.#refuse = refuse
  }

  /** Takes the scene the editor shows now. The first is the one the drawing opened with, whose images
   * the viewer admitted. */
  change(scene: S) {
    if (this.#latest === null) for (const key of shownImages(scene).keys()) this.#admitted.add(key)
    this.#latest = scene
    const back = new Map<string, Set<string>>()
    for (const [key, { id }] of shownImages(scene)) {
      const reason = this.#refused.get(key)
      if (reason !== undefined) back.set(reason, (back.get(reason) ?? new Set()).add(id))
    }
    for (const [reason, ids] of back) this.#refuse(ids, reason)
    if (this.#running === null && this.#waiting(scene).size > 0) this.#running = this.#checkWaiting()
    for (const wake of this.#waiters.splice(0)) wake()
  }

  /** Takes `insert`, which puts images into the editor, as images on their way until it ends. */
  arriving(insert: Promise<unknown>) {
    const ended: Promise<unknown> = insert.then(
      () => this.#arriving.delete(ended),
      () => this.#arriving.delete(ended)
    )
    this.#arriving.add(ended)
  }

  /** The latest scene without the images not admitted yet, once every image on its way, placed
   * without its file, or in a check has an answer. */
  async settled(): Promise<S | null> {
    for (;;) {
      if (this.#running) await this.#running
      else if (this.#arriving.size > 0) await Promise.all(this.#arriving)
      else if (this.#latest && this.#placing(this.#latest)) await new Promise<void>((wake) => this.#waiters.push(wake))
      else return this.#latest && this.#within(this.#latest, this.#admitted)
    }
  }

  /** Whether `scene` shows a new image the editor placed before it named its file. */
  #placing(scene: S): boolean {
    for (const [key, { fileId }] of shownImages(scene)) if (!fileId && !this.#admitted.has(key)) return true
    return false
  }

  async #checkWaiting(): Promise<void> {
    for (let scene = this.#latest!, waiting = this.#waiting(scene); waiting.size > 0; scene = this.#latest!, waiting = this.#waiting(scene)) {
      const reason = await this.#check(this.#within(scene, new Set([...this.#admitted, ...waiting.keys()]))).catch(() => IMAGE_UNREADABLE)
      if (reason === null) for (const key of waiting.keys()) this.#admitted.add(key)
      else {
        for (const key of waiting.keys()) this.#refused.set(key, reason)
        this.#refuse(new Set([...waiting.values()].map(({ id }) => id)), reason)
      }
    }
    this.#running = null
  }

  /** The image elements of `scene` with their file in it that wait for a check, by `imageKey`. */
  #waiting(scene: S): Map<string, Placed> {
    const waiting = new Map<string, Placed>()
    for (const [key, element] of shownImages(scene))
      if (!this.#admitted.has(key) && !this.#refused.has(key) && element.fileId && Object.hasOwn(scene.files, element.fileId)) waiting.set(key, element)
    return waiting
  }

  /** `scene` without the image elements it shows that `kept` does not name. */
  #within(scene: S, kept: ReadonlySet<string>): S {
    const elements = scene.elements.filter((element) => !shows(element) || kept.has(imageKey(element)))
    return elements.length === scene.elements.length ? scene : ({ ...scene, elements } as S)
  }
}

/** The image elements `scene` shows, by `imageKey`. */
function shownImages({ elements }: Shown): Map<string, Placed> {
  const shown = new Map<string, Placed>()
  for (const element of elements) if (shows(element)) shown.set(imageKey(element), element)
  return shown
}

function shows({ type, isDeleted }: Placed): boolean {
  return type === IMAGE && !isDeleted
}

/** What tells one shown image from another: its element, and the file it shows. */
function imageKey({ id, fileId }: Placed): string {
  return JSON.stringify([fileId ?? "", id])
}
