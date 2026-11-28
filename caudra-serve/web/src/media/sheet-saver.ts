import { saveConflict } from "@/media/sheet"

import { EngineStopped } from "./sheet-faults"

/** How long after the last edit its save starts. */
export const SAVE_DELAY_MS = 1_000
/** How often a view asks the engine for the edits made since it last asked. */
export const EDIT_POLL_MS = 250
/** The length of the engine's queue of edits with none in it. */
const EMPTY_QUEUE = 1

/** The part of IronCalc's model a save reads. */
export interface SheetEngine {
  flushSendQueue(): Uint8Array
  toBytes(): Uint8Array
}

/** Writes a workbook in the engine's encoding over the file version `base`, answering the hash of
 * the file it wrote. */
export type WriteSheet = (bytes: Uint8Array<ArrayBuffer>, base: string) => Promise<string>

/** Where a view's edits are: all in the file, waiting for their save, in a save, lost with the
 * engine that held them, refused by what the file holds now, or not saved for another reason. */
export type SaveState = { status: "saved" | "unsaved" | "saving" | "stopped" } | { status: "conflict" | "failed"; error: unknown }

/** Edits a view let go of before its file took them: the workbook in the engine's encoding, and why
 * the file did not take it. */
export type Unsaved = { bytes: Uint8Array<ArrayBuffer>; error: unknown }
/** Unsaved edits a view of the workbook file `file` let go of. */
export type Kept = Unsaved & { file: string }

const SAVED: SaveState = { status: "saved" }
const UNSAVED: SaveState = { status: "unsaved" }
const SAVING: SaveState = { status: "saving" }
const STOPPED: SaveState = { status: "stopped" }

/** Saves the edits made in a workbook view to its file: a second after the last, one save at a
 * time, each with every edit made before it began. Once the file refuses a save for what it holds
 * now, edits wait in the view until a save the person asks for. */
export class SheetSaver {
  private editable = false
  private engine: SheetEngine | null = null
  private write: WriteSheet | null = null
  private generation = 0
  private base = ""
  /** The file versions the view's saves wrote that it has not taken as its base yet. */
  private readonly landing = new Set<string>()
  private edited = false
  /** How many times it took edits from an engine. */
  private takes = 0
  private halted = false
  private failure: unknown = null
  /** The save on its way, which answers the hash of the file version it wrote. */
  private flight: Promise<string> | null = null
  private queued: Promise<void> | null = null
  private last: Promise<void> | null = null
  private delay: ReturnType<typeof setTimeout> | undefined
  private poller: ReturnType<typeof setInterval> | undefined
  private shown = SAVED
  private readonly listeners = new Set<() => void>()

  readonly subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  readonly state = (): SaveState => this.shown

  /** The hash of the file version the next save replaces. */
  get version(): string {
    return this.base
  }

  /** Shows `engine`, loaded from the file version `hash`, which `write` saves over, in place of the
   * view's earlier engine and the edits it held. */
  adopt(engine: SheetEngine, hash: string, write: WriteSheet) {
    this.engine = engine
    this.write = write
    this.generation++
    this.base = hash
    this.landing.clear()
    this.edited = false
    this.halted = false
    this.failure = null
    clearTimeout(this.delay)
    this.poller ??= setInterval(() => this.poll(), EDIT_POLL_MS)
    this.publish()
  }

  /** Whether the file version `hash` is the one the view's edits build on, or one a save of them
   * wrote, so the view need not load it. A file back at an earlier version is news. */
  knows(hash: string): boolean {
    return hash === this.base || this.landing.has(hash)
  }

  /** Tells the view that its save wrote the file version `hash`, before the save's answer reaches it. */
  know(hash: string) {
    this.landing.add(hash)
  }

  /** Lets go of the view's engine, which stopped and gives no bytes again. Whatever it held past the
   * bytes it last gave is lost, so the view never says its edits are saved until it shows another
   * engine. A save already on its way goes on. */
  halt() {
    this.engine = null
    this.halted = true
    clearInterval(this.poller)
    clearTimeout(this.delay)
    this.poller = undefined
    this.publish()
  }

  /** Takes the engine's edits as the person's from now on, or drops them while the view is
   * read-only. The edits made before the switch are taken or dropped as they were then. */
  setEditable(editable: boolean) {
    this.poll()
    this.editable = editable
  }

  /** Whether the view holds nothing the file lacks, with no save on its way, so a reload loses
   * nothing. */
  clean(): boolean {
    this.poll()
    return !this.edited && this.flight === null && this.queued === null
  }

  /** How many times it took edits from an engine, once it took those made since it was last asked,
   * so that a view can tell whether one came between two reads, whichever poll took it. */
  taken(): number {
    this.poll()
    return this.takes
  }

  /** Takes the edits the engine made since it was last asked, and puts their save off until a
   * second after the last. */
  private poll() {
    if (this.engine === null || this.engine.flushSendQueue().length <= EMPTY_QUEUE || !this.editable) return
    this.edited = true
    this.takes++
    if (!saveConflict(this.failure)) {
      clearTimeout(this.delay)
      this.delay = setTimeout(() => void this.save().catch(() => {}), SAVE_DELAY_MS)
    }
    this.publish()
  }

  /** Saves the edits now, once the save in flight ends. Resolves once the file holds them, and
   * rejects with why it does not: once the engine stopped, what it held past its last save is
   * lost, and every save rejects until the view shows another engine. */
  save(): Promise<void> {
    this.queued ??= this.settled().then(() => {
      this.queued = null
      return this.send()
    })
    return this.queued
  }

  /** Lets go of `engine` before it is freed. When it is the view's own, the view is going, so the
   * edits it holds are saved first, once the save on its way ends, unless the file refused them.
   * What it saves is settled as it lets go, so an engine the view shows next changes none of it,
   * and the version it writes is news to that engine. Answers null when it leaves no save to wait
   * for, or else a promise of the edits the file did not take, or of null once it holds them all. */
  release(engine: SheetEngine): Promise<Unsaved | null> | null {
    if (engine !== this.engine) return null
    this.poll()
    clearInterval(this.poller)
    clearTimeout(this.delay)
    this.poller = undefined
    this.engine = null
    const { write, edited, failure, flight, base } = this
    if (write === null || (!edited && flight === null)) return null
    const bytes = new Uint8Array(engine.toBytes())
    const saved = flight ?? (failure === null ? Promise.resolve(base) : Promise.reject(failure))
    this.last = saved
      .then(
        (hash) => (edited ? hash : null),
        (error: unknown) => {
          if (saveConflict(error)) throw error
          return base
        }
      )
      .then(async (over) => {
        if (over !== null) this.landing.delete(await write(bytes, over))
      })
    return this.last.then(
      () => null,
      (error: unknown) => ({ bytes, error })
    )
  }

  private settled(): Promise<unknown> {
    return (this.flight ?? Promise.resolve()).catch(() => {})
  }

  private send(): Promise<void> {
    const { engine, write, generation, base } = this
    if (this.halted) return Promise.reject(new EngineStopped())
    if (engine === null || write === null) return this.last ?? Promise.resolve()
    this.poll()
    if (!this.edited) return Promise.resolve()
    clearTimeout(this.delay)
    this.edited = false
    this.flight = write(new Uint8Array(engine.toBytes()), base)
      .then(
        (hash) => {
          this.landing.delete(hash)
          if (generation === this.generation) {
            this.base = hash
            this.failure = null
          }
          return hash
        },
        (error: unknown) => {
          if (generation === this.generation) {
            this.edited = true
            this.failure = error
          }
          throw error
        }
      )
      .finally(() => {
        this.flight = null
        this.poll()
        this.publish()
      })
    this.publish()
    return this.flight.then(() => {})
  }

  private publish() {
    const { failure } = this
    const next: SaveState = this.halted
      ? STOPPED
      : this.flight !== null
        ? SAVING
        : failure !== null ? { status: saveConflict(failure) ? "conflict" : "failed", error: failure } : this.edited ? UNSAVED : SAVED
    const shown = this.shown
    if (next.status === shown.status && ("error" in next ? next.error : null) === ("error" in shown ? shown.error : null)) return
    this.shown = next
    for (const listener of this.listeners) listener()
  }
}

class KeptEdits {
  private kept: readonly Kept[] = []
  private readonly listeners = new Set<() => void>()

  readonly subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  readonly all = (): readonly Kept[] => this.kept

  keep(kept: Kept) {
    this.set([...this.kept, kept])
  }

  drop(kept: Kept) {
    this.set(this.kept.filter((other) => other !== kept))
  }

  private set(kept: readonly Kept[]) {
    this.kept = kept
    for (const listener of this.listeners) listener()
  }
}

/** The unsaved edits the page's views let go of, oldest first, which wait for the person to save
 * them as a copy or discard them. They last until the page reloads. */
export const keptEdits = new KeptEdits()
