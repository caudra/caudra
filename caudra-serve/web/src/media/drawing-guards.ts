import { fileSize, IMAGE_TYPES, imageSize } from "@/drawing/image-size"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { DROP_REFUSED, EMBED_REFUSED, IMAGE_REFUSED, IMAGE_UNREADABLE, imageTooLarge, PASTE_REFUSED, pasteTooLarge, UNFILED_IMAGE, WEB_IMAGE_REFUSED } from "./drawing-words"

/** The image types an editor takes: those a picture of the drawing draws. */
const TAKEN_IMAGES: ReadonlySet<string> = new Set(IMAGE_TYPES)
/** The element types a paste never brings in: web embeds, web pages, and AI frames. */
const REFUSED_ELEMENTS: ReadonlySet<unknown> = new Set(["embeddable", "iframe", "magicframe"])
/** The node the pinned Excalidraw makes of an image in pasted HTML, whose URL it fetches. */
const WEB_IMAGE = "imageUrl"
const IMAGE = "image"
/** The name an image the editor verified goes into the drawing under, which says nothing of its type. */
const VERIFIED_NAME = "image"
/** The digest the pinned Excalidraw names an image file by, and its length. */
const FILE_ID_DIGEST = "SHA-1"
const FILE_ID_BYTES = 20
const BASE64_QUANTUM = 4
const BYTES_PER_QUANTUM = 3
const PADDING = "="
/** The files `verifiedImage` made, whose bytes need no second check. */
const verifiedFiles = new WeakSet<Blob>()

type Record_ = Readonly<Record<string, unknown>>

/** An image file of a paste that `pasteRefusal` took. */
export interface PastedFile {
  id: string
  mimeType: string
  dataURL: string
}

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
  const records = Object.entries(files)
  const bytes = records.reduce((total, [, file]) => total + (isRecord(file) && typeof file.dataURL === "string" ? base64Bytes(file.dataURL, file.dataURL.indexOf(",") + 1) : 0), 0)
  if (bytes > DRAWING_LIMITS.bytes) return pasteTooLarge(DRAWING_LIMITS.bytes)
  for (const [id, file] of records) {
    const refusal = pastedFileRefusal(id, file, maxImageBytes)
    if (refusal) return refusal
  }
  return null
}

function pastedFileRefusal(id: string, file: unknown, maxImageBytes: number): string | null {
  if (!isRecord(file) || file.id !== id || typeof file.mimeType !== "string" || typeof file.dataURL !== "string") return PASTE_REFUSED
  const prefix = `data:${file.mimeType};base64,`
  if (!TAKEN_IMAGES.has(file.mimeType) || !file.dataURL.startsWith(prefix)) return IMAGE_REFUSED
  if (base64Bytes(file.dataURL, prefix.length) > maxImageBytes) return imageTooLarge(maxImageBytes)
  const size = imageSize(file.dataURL)
  if (size?.type !== file.mimeType) return IMAGE_REFUSED
  return size.bytes > maxImageBytes ? imageTooLarge(maxImageBytes) : null
}

/** How many bytes the base64 that `text` holds from `start` decodes to: three for each four of its
 * characters before the padding. */
function base64Bytes(text: string, start: number): number {
  let end = text.length
  while (end > start && text[end - 1] === PADDING) end--
  return Math.floor(((end - start) * BYTES_PER_QUANTUM) / BASE64_QUANTUM)
}

/** Gives each image file of the paste `pasted`, which `pasteRefusal` took, whose id `taken` says
 * the drawing holds other bytes under, or that a plain object holds whatever it holds, a fresh id,
 * which the pasted elements showing it name instead. The pinned Excalidraw keeps the first file it
 * holds under an id, so the paste would otherwise show the drawing's image in place of its own. */
export function rekeyPaste(pasted: { elements?: readonly Placed[] | null; files?: Readonly<Record<string, PastedFile>> | null }, taken: (id: string, file: PastedFile) => boolean) {
  if (!pasted.files) return
  const { elements, files } = rekeyed(pasted.elements ?? [], pasted.files, (id, file) => !taken(id, file))
  if (files === pasted.files) return
  pasted.files = files
  if (pasted.elements) pasted.elements = elements
}

/** `elements` and the image files `files` they show by id, with each file `keep` refuses, or whose
 * id a plain object holds whatever it holds (such as `constructor` or `__proto__`), under a fresh
 * id that the elements showing it name instead. The pinned Excalidraw keeps its files in a plain
 * object, where such an id reads as a file it has. */
export function rekeyed<E extends Placed, F extends { id: string }>(elements: readonly E[], files: Readonly<Record<string, F>>, keep: (id: string, file: F) => boolean = () => true): { elements: readonly E[]; files: Readonly<Record<string, F>> } {
  const renamed = new Map<string, string>()
  const entries = Object.entries(files).map(([id, file]): [string, F] => {
    if (!(id in Object.prototype) && keep(id, file)) return [id, file]
    const fresh = freshFileId()
    renamed.set(id, fresh)
    return [fresh, { ...file, id: fresh }]
  })
  if (renamed.size === 0) return { elements, files }
  return {
    elements: elements.map((element) => {
      const fresh = typeof element.fileId === "string" && Object.hasOwn(files, element.fileId) ? renamed.get(element.fileId) : undefined
      return fresh === undefined ? element : { ...element, fileId: fresh }
    }),
    files: Object.fromEntries(entries),
  }
}

/** An image file id no drawing holds: random bytes in hex, as long as the digest the pinned
 * Excalidraw names a file by, from a source every page has, secure or not. */
export function freshFileId(): string {
  return hex(crypto.getRandomValues(new Uint8Array(FILE_ID_BYTES)))
}

/** The id an image of `bytes`, which the editor verified, goes into the drawing under: the digest
 * the pinned Excalidraw names one by, unless `foreign` says the drawing holds a file under it that
 * the editor did not name from these bytes, which the package would show in its place, neither
 * shrunk nor weighed; or a fresh id then, and where the page has no Web Crypto. */
export async function imageFileId(bytes: Uint8Array<ArrayBuffer>, foreign: (id: string) => boolean): Promise<string> {
  if (!globalThis.crypto?.subtle) return freshFileId()
  const digest = hex(new Uint8Array(await crypto.subtle.digest(FILE_ID_DIGEST, bytes)))
  return foreign(digest) ? freshFileId() : digest
}

function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")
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
  const bytes = await verifiedBytes(file)
  if (typeof bytes === "string") return bytes
  const verified = new File([bytes], VERIFIED_NAME, { type: file.type })
  verifiedFiles.add(verified)
  return verified
}

/** The bytes of `file` once they are an image of the type it claims and one a picture draws, read
 * once; or why the editor refuses it. A file `verifiedImage` made is read without a second check. */
export async function verifiedBytes(file: Blob): Promise<Uint8Array<ArrayBuffer> | string> {
  if (!TAKEN_IMAGES.has(file.type)) return IMAGE_REFUSED
  const bytes = new Uint8Array(await file.arrayBuffer())
  return verifiedFiles.has(file) || fileSize(bytes)?.type === file.type ? bytes : IMAGE_REFUSED
}

/** Keeps an editor's drawing one the viewer opens as a picture again, and so one it lets you edit.
 * The images the drawing opened with, which the viewer admitted, need no check. A scene that shows
 * any image added since goes into what the editor saves only once `check` admits that very scene, as
 * `snapshot` took it, never a scene that moved, cropped, or brought back an image after the check.
 * Images wait for their file, those on their way in, and those placed before their file is named.
 * One check runs at a time, on the latest scene: at once when it shows an image no check admitted,
 * and otherwise only when a save asks for it. `refuse` takes the images a check refused out of the
 * editor, with the check's reason, and again whenever one comes back, as by redo; a check of a scene
 * the editor no longer shows refuses nothing, and the latest is checked instead. Once the editor is
 * gone, a save waits for nothing it would still bring in. */
export class Admission<S extends Shown, T> {
  readonly #snapshot: (scene: S) => T
  readonly #check: (snapshot: T) => Promise<string | null>
  readonly #refuse: (ids: ReadonlySet<string>, reason: string) => void
  /** The images the drawing opened with, by `imageKey`. */
  #opening: ReadonlySet<string> | null = null
  /** The images added since that a check admitted, and those refused with why. */
  readonly #passed = new Set<string>()
  readonly #refused = new Map<string, string>()
  #latest: S | null = null
  /** Counts the scenes the editor showed. */
  #revision = 0
  /** The last scene a check admitted: the scene it came from, and how many images were refused then. */
  #admitted: { revision: number; refusals: number; snapshot: T } | null = null
  #running: Promise<void> | null = null
  /** Images on their way into the editor, which have no element yet. */
  readonly #arriving = new Set<Promise<unknown>>()
  /** Who waits for the next scene, for an image placed that has no file yet. */
  #waiters: (() => void)[] = []
  #gone = false
  #leave: () => void = () => {}
  #left = new Promise<void>((leave) => (this.#leave = leave))

  constructor(snapshot: (scene: S) => T, check: (snapshot: T) => Promise<string | null>, refuse: (ids: ReadonlySet<string>, reason: string) => void) {
    this.#snapshot = snapshot
    this.#check = check
    this.#refuse = refuse
  }

  /** Takes the scene the editor shows now. The first is the one the drawing opened with. */
  change(scene: S) {
    if (this.#gone) return
    this.#opening ??= new Set(shownImages(scene).keys())
    this.#latest = scene
    this.#revision++
    const back = new Map<string, Set<string>>()
    for (const [key, { id }] of shownImages(scene)) {
      const reason = this.#refused.get(key)
      if (reason !== undefined) back.set(reason, (back.get(reason) ?? new Set()).add(id))
    }
    for (const [reason, ids] of back) this.#refuse(ids, reason)
    if (this.#unchecked()) void this.#run()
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

  /** Whether images are on their way in, or placed without their file. */
  pending(): boolean {
    return !this.#gone && (this.#arriving.size > 0 || (this.#latest !== null && this.#placing(this.#latest)))
  }

  /** Lets go of the editor, which is gone: nothing it would still bring in comes, and a save waits
   * for it no longer. */
  release() {
    this.#gone = true
    this.#leave()
    for (const wake of this.#waiters.splice(0)) wake()
  }

  /** Takes the editor back after `release`, as React does when it runs an effect's setup again
   * after its cleanup. */
  resume() {
    if (!this.#gone) return
    this.#gone = false
    this.#left = new Promise<void>((leave) => (this.#leave = leave))
  }

  /** The snapshot of the latest scene, without the images refused or still without their file, once
   * a check admitted it whenever it shows an added image. It waits for every image on its way in or
   * placed without its file, unless the editor is gone, and for the check of a scene at least as new
   * as the one shown when asked, or when the images it waited for came in. */
  async settled(): Promise<T | null> {
    for (let since = this.#revision; ; ) {
      if (this.#running) await this.#running
      else if (this.pending()) {
        await Promise.race([this.#arriving.size > 0 ? Promise.all(this.#arriving) : new Promise<void>((wake) => this.#waiters.push(wake)), this.#left])
        since = this.#revision
      } else if (this.#latest === null) return null
      else {
        const candidate = this.#candidate(this.#latest)
        if (this.#added(candidate).size === 0) return this.#snapshot(candidate)
        const admitted = this.#admitted
        if (admitted && admitted.revision >= since && admitted.refusals === this.#refused.size) return admitted.snapshot
        await this.#run()
      }
    }
  }

  /** Checks the latest scene, and the latest again while it shows an image no check admitted. */
  #run(): Promise<void> {
    this.#running ??= this.#checking().finally(() => (this.#running = null))
    return this.#running
  }

  async #checking(): Promise<void> {
    do {
      const revision = this.#revision
      const refusals = this.#refused.size
      const candidate = this.#candidate(this.#latest!)
      const added = this.#added(candidate)
      if (added.size === 0) return
      const snapshot = this.#snapshot(candidate)
      const reason = await this.#check(snapshot).catch(() => IMAGE_UNREADABLE)
      if (reason === null) {
        for (const key of added.keys()) this.#passed.add(key)
        this.#admitted = { revision, refusals, snapshot }
        continue
      }
      if (revision !== this.#revision) continue
      const unpassed = [...added].filter(([key]) => !this.#passed.has(key))
      const blamed = unpassed.length > 0 ? unpassed : [...added]
      for (const [key] of blamed) this.#refused.set(key, reason)
      this.#refuse(new Set(blamed.map(([, { id }]) => id)), reason)
    } while (this.#unchecked())
  }

  /** Whether the latest scene shows an added image with its file that no check admitted. */
  #unchecked(): boolean {
    for (const key of this.#added(this.#candidate(this.#latest!)).keys()) if (!this.#passed.has(key)) return true
    return false
  }

  /** Whether `scene` shows a new image the editor placed before it named its file. */
  #placing(scene: S): boolean {
    for (const [key, { fileId }] of shownImages(scene)) if (!fileId && !this.#opening!.has(key) && !this.#refused.has(key)) return true
    return false
  }

  /** `scene` without the images added since the drawing opened that were refused or have no file in it. */
  #candidate(scene: S): S {
    const elements = scene.elements.filter((element) => {
      if (!shows(element) || this.#opening!.has(imageKey(element))) return true
      return !this.#refused.has(imageKey(element)) && typeof element.fileId === "string" && Object.hasOwn(scene.files, element.fileId)
    })
    return elements.length === scene.elements.length ? scene : ({ ...scene, elements } as S)
  }

  /** The image elements `scene` shows that the drawing did not open with, by `imageKey`. */
  #added(scene: S): Map<string, Placed> {
    const added = new Map<string, Placed>()
    for (const [key, element] of shownImages(scene)) if (!this.#opening!.has(key)) added.set(key, element)
    return added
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
