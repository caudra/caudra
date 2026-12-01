import { saveConflict } from "@/media/sheet"

import { KeptList } from "./kept-list"

/** How long after the last edit its save starts. */
export const SAVE_DELAY_MS = 1_000

/** Writes a drawing file's text over the file version `base`, answering the hash of the file it wrote. */
export type WriteDrawing = (text: string, base: string) => Promise<string>

/** Where an editor's edits are: all in the file, waiting for their save, in a save, refused by what
 * the file holds now, or not saved for another reason. */
export type SaveState = { status: "saved" | "unsaved" | "saving" } | { status: "conflict" | "failed"; error: unknown }

/** Edits an editor let go of before its file took them: the drawing's text, and why the file did
 * not take it. */
export type Unsaved = { text: string; error: unknown }
/** Unsaved edits an editor of the drawing file `file` let go of. */
export type Kept = Unsaved & { file: string }

const SAVED: SaveState = { status: "saved" }
const UNSAVED: SaveState = { status: "unsaved" }
const SAVING: SaveState = { status: "saving" }

/** Saves the edits made in a drawing editor to its file: a second after the last, one save at a
 * time, each with every edit made before it began. The editor reports each change of its scene by a
 * signature that changes whenever what a save writes does. Until the person first touches the
 * editor, a change is the editor settling the file it opened, never an edit, so opening and closing
 * the editor writes nothing. Once the file refuses a save for what it holds now, edits wait in the
 * editor until a save the person asks for. */
export class DrawingSaver {
  private base: string
  private text: string
  /** The versions of the file this editor's saves wrote, oldest first, that the editor has not yet
   * seen the file at, nor taken another writer's version over. */
  private echoes: string[] = []
  /** The version the editor last saw the file at, of those it knew, or null once the file went back
   * to it after the editor's saves. */
  private onDisk: string | null
  /** A version a read found the file back at, which the next read confirms or not. */
  private doubted: string | null = null
  /** The agent's writes of the file, by key, that the editor merged in or opened after, so a file
   * back at one of their versions is no longer the agent's. */
  private readonly taken = new Set<string>()
  private scene: (() => Promise<string>) | null = null
  private pending: () => boolean = () => false
  private touched = false
  /** The signature of the scene the file holds, as far as the saver knows. */
  private filed: string | null = null
  private latest: string | null = null
  private edited = false
  private failure: unknown = null
  private flight: Promise<void> | null = null
  private queued: Promise<void> | null = null
  private delay: ReturnType<typeof setTimeout> | undefined
  private released = false
  private shown = SAVED
  private readonly listeners = new Set<() => void>()

  private readonly write: WriteDrawing

  /** A saver of the file version `base`, which holds `text`, that saves through `write`. */
  constructor(base: string, text: string, write: WriteDrawing) {
    this.base = base
    this.onDisk = base
    this.text = text
    this.write = write
  }

  readonly subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  readonly state = (): SaveState => this.shown

  /** The file's text and hash as the editor last opened or saved it. */
  get saved(): { text: string; hash: string } {
    return { text: this.text, hash: this.base }
  }

  /** Whether the file version `hash` is the one the editor's edits build on, the one it last saw the
   * file at, or one its saves wrote that the file may still show on its way to the latest. A file
   * back at an earlier version is news. */
  knows(hash: string): boolean {
    return hash === this.base || hash === this.onDisk || this.echoes.includes(hash)
  }

  /** Tells the saver that a read of the file found the version `hash`, so that, when it knows that
   * version, the versions its saves wrote before it are no longer on their way. A read that finds
   * the file back at the version it showed before the saves still on their way may have started
   * before they landed, or come after another writer put that version back: answers true when it
   * takes another read to tell, and once a second read finds it again, the version is news. */
  seen(hash: string): boolean {
    if (hash === this.onDisk && hash !== this.base && this.echoes.length > 0) {
      if (this.doubted !== hash) {
        this.doubted = hash
        return true
      }
      this.onDisk = null
    }
    this.doubted = null
    if (this.knows(hash)) {
      this.onDisk = hash
      this.echoes = this.echoes.slice(this.echoes.indexOf(hash) + 1)
    }
    return false
  }

  /** Tells the saver that the editor merged in, or opened after, the agent's writes `keys`. */
  take(keys: Iterable<string>) {
    for (const key of keys) this.taken.add(key)
  }

  /** Whether the editor merged in, or opened after, the agent's write `key`. */
  took(key: string): boolean {
    return this.taken.has(key)
  }

  /** Reads the editor's scene as the file's text whenever a save starts, once the editor has
   * admitted what the scene holds. While `pending` says input is on its way into the editor, such
   * as an image it verifies, the editor holds an edit, whatever the scene shows yet. */
  attach(scene: () => Promise<string>, pending: () => boolean = () => false) {
    this.scene = scene
    this.pending = pending
  }

  /** Tells the saver that the person pointed or typed in the editor. */
  touch() {
    this.touched = true
  }

  /** Tells the saver that the editor's scene changed to `signature`. */
  change(signature: string) {
    this.latest = signature
    if (!this.touched) this.filed = signature
    if (signature === this.filed || this.released) return
    this.edited = true
    this.saveSoon()
    this.publish()
  }

  /** Takes the version `hash` of the file, which holds `text` and which another writer left, as the
   * one the editor's edits build on, once the editor merged it into its scene, which now shows
   * `signature`. Unless the editor held `edited` work the file lacked, that scene is the file's and
   * nothing saves; else it saves a second later. */
  rebase(hash: string, text: string, signature: string, edited: boolean) {
    this.echoes = []
    this.base = hash
    this.onDisk = hash
    this.text = text
    this.failure = null
    this.latest = signature
    this.edited = edited
    if (edited) this.saveSoon()
    else {
      clearTimeout(this.delay)
      this.filed = signature
    }
    this.publish()
  }

  /** Resolves once no save runs or waits to start, however the last ended. */
  async idle(): Promise<void> {
    while (this.queued !== null || this.flight !== null) await (this.queued ?? this.flight)!.catch(() => {})
  }

  /** Whether the editor holds nothing the file lacks, with no save on its way. */
  clean(): boolean {
    return !this.edited && !this.pending() && this.flight === null && this.queued === null
  }

  /** Saves the edits now, once the save in flight ends. Resolves once the file holds them, and
   * rejects with why it does not. */
  save(): Promise<void> {
    this.queued ??= this.settled().then(() => {
      this.queued = null
      return this.send()
    })
    return this.queued
  }

  /** Saves until the file holds every edit, those made while a save runs among them. Resolves once
   * it does, and rejects with why a save failed. */
  async drain(): Promise<void> {
    do await this.save()
    while (this.scene !== null && !this.clean())
  }

  /** The file's text for the scene the editor admitted last. */
  current(): Promise<string> {
    return this.scene?.() ?? Promise.resolve(this.text)
  }

  /** Drops the edits the file lacks, as the person asked, and saves nothing more. */
  discard() {
    clearTimeout(this.delay)
    this.released = true
    this.edited = false
    this.failure = null
    this.publish()
  }

  /** Lets go of the editor, which is going: once the save on its way ends, saves what it holds,
   * unless the file refused it for what it holds now. Answers null when it leaves nothing to save,
   * or else a promise of the edits the file did not take, or of null once it holds them all. */
  release(): Promise<Unsaved | null> | null {
    clearTimeout(this.delay)
    this.released = true
    if (this.clean()) return null
    const text = this.current()
    const ended = this.queued?.catch(() => {}) ?? this.settled()
    const saved = ended.then(() => (saveConflict(this.failure) ? Promise.reject(this.failure) : this.save()))
    return saved.then(
      () => null,
      async (error: unknown) => ({ text: await text, error })
    )
  }

  private saveSoon() {
    if (saveConflict(this.failure) || this.released) return
    clearTimeout(this.delay)
    this.delay = setTimeout(() => void this.save().catch(() => {}), SAVE_DELAY_MS)
  }

  private settled(): Promise<unknown> {
    return (this.flight ?? Promise.resolve()).catch(() => {})
  }

  private send(): Promise<void> {
    const { scene, base } = this
    if ((!this.edited && !this.pending()) || scene === null) return Promise.resolve()
    clearTimeout(this.delay)
    this.edited = false
    this.filed = this.latest
    this.flight = this.written(scene, base).finally(() => {
      this.flight = null
      this.publish()
    })
    this.publish()
    return this.flight
  }

  /** Writes the text `scene` answers over the file version `base`, unless the file holds it. */
  private async written(scene: () => Promise<string>, base: string): Promise<void> {
    try {
      const text = await scene()
      if (text !== this.text) {
        const hash = await this.write(text, base)
        this.echoes.push(hash)
        this.base = hash
        this.text = text
      }
      this.failure = null
    } catch (error) {
      this.edited = true
      this.failure = error
      throw error
    }
  }

  private publish() {
    const { failure } = this
    const next: SaveState =
      this.flight !== null ? SAVING : failure !== null ? { status: saveConflict(failure) ? "conflict" : "failed", error: failure } : this.edited ? UNSAVED : SAVED
    const shown = this.shown
    if (next.status === shown.status && ("error" in next ? next.error : null) === ("error" in shown ? shown.error : null)) return
    this.shown = next
    for (const listener of this.listeners) listener()
  }
}

/** The unsaved edits the page's drawing editors let go of, oldest first, which wait for the person
 * to save them as a copy or discard them. They last until the page reloads. */
export const keptDrawings = new KeptList<Kept>()
