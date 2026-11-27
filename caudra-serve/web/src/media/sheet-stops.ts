import { randomId } from "@/lib/random-id"

/** The page storage key of the workbooks that stopped an engine. */
export const ENGINE_STOPS_KEY = "caudra-sheet-engine-stops"
/** The most workbooks the page remembers, the latest kept. */
export const MAX_ENGINE_STOPS = 32
/** How long the page remembers a workbook that stopped an engine. */
export const ENGINE_STOP_MS = 7 * 24 * 60 * 60 * 1_000
/** The start of the page storage key of a note that a view holds a workbook in its engine, which
 * the page's token and the view's end. */
export const ENGINE_NOTE_KEY = "caudra-sheet-engine-note:"
/** How long a page waits for other pages to claim the notes it found. */
export const NOTE_ANSWER_MS = 500
/** The channel on which pages ask each other whether a note is theirs. */
const NOTES_CHANNEL = "caudra-sheet-engine-notes"
/** The start of the keys of this page's own notes. */
const OWN = `${ENGINE_NOTE_KEY}${randomId()}:`

type Stop = { file: string; hash: string; at: number }

function isStop(value: unknown): value is Stop {
  if (typeof value !== "object" || value === null) return false
  const { file, hash, at } = value as Record<string, unknown>
  return typeof file === "string" && typeof hash === "string" && typeof at === "number"
}

/** The stops `storage` remembers from before `now` and within `ENGINE_STOP_MS` of it. Storage the
 * page cannot read, or text it did not write, remembers none. */
function remembered(storage: Storage, now: number): Stop[] {
  try {
    const stops: unknown = JSON.parse(storage.getItem(ENGINE_STOPS_KEY) ?? "[]")
    return Array.isArray(stops) ? stops.filter(isStop).filter(({ at }) => at <= now && now - at < ENGINE_STOP_MS) : []
  } catch {
    return []
  }
}

/** Keeps `stops` in `storage` as far as it takes them: a page that cannot write only forgets. */
function keep(storage: Storage, stops: Stop[]) {
  write(storage, ENGINE_STOPS_KEY, JSON.stringify(stops.slice(-MAX_ENGINE_STOPS)))
}

const other = (file: string, hash: string) => (stop: Stop) => stop.file !== file || stop.hash !== hash

/** Remembers that the version `hash` of the workbook `file` stopped an engine, so the page does
 * not open it again unasked, as when it restores the tab after a reload. */
export function rememberStop(file: string, hash: string, storage: Storage = localStorage, now = Date.now()) {
  keep(storage, [...remembered(storage, now).filter(other(file, hash)), { file, hash, at: now }])
}

/** Whether the version `hash` of the workbook `file` stopped an engine lately. */
export function stoppedBefore(file: string, hash: string, storage: Storage = localStorage, now = Date.now()): boolean {
  return remembered(storage, now).some((stop) => !other(file, hash)(stop))
}

/** Forgets that the version `hash` of the workbook `file` stopped an engine, once a person opens it
 * anyway. */
export function forgetStop(file: string, hash: string, storage: Storage = localStorage, now = Date.now()) {
  keep(storage, remembered(storage, now).filter(other(file, hash)))
}

/** The notes this page's views hold, by key. The page takes them out of storage as it goes, and
 * writes them back when it comes back from the back-forward cache. */
const held = new Map<string, Stop>()
let answering: BroadcastChannel | null = null

/** Notes that the view `view` holds the version `hash` of the workbook `file` in its engine, until
 * `release`. Chromium loses a page storage write made in the task its renderer ends in, so the view
 * notes a version a task before it hands it to the engine, and keeps the note while the engine
 * holds it. */
export function hold(view: string, file: string, hash: string, storage: Storage = localStorage, now = Date.now()) {
  answer()
  const key = `${OWN}${view}`
  const note = { file, hash, at: now }
  held.set(key, note)
  write(storage, key, JSON.stringify(note))
}

/** Takes away the note of the view `view`. */
export function release(view: string, storage: Storage = localStorage) {
  const key = `${OWN}${view}`
  held.delete(key)
  forget(storage, key)
}

/** Takes each note in `storage` that no other page claims when `ask` asks for it as a stop of its
 * version: the page that wrote it ended without taking it away, as when its renderer ended while
 * a view held the workbook. Text the page did not write is taken away. */
export async function settle(storage: Storage = localStorage, now = Date.now(), ask: (keys: string[]) => Promise<Set<string>> = askPages) {
  const found = new Map<string, Stop>()
  for (const key of noteKeys(storage)) {
    if (key.startsWith(OWN)) continue
    const note = parsed(storage.getItem(key))
    if (isStop(note)) found.set(key, note)
    else forget(storage, key)
  }
  if (found.size === 0) return
  const claimed = await ask([...found.keys()])
  for (const [key, { file, hash }] of found) {
    if (claimed.has(key)) continue
    rememberStop(file, hash, storage, now)
    forget(storage, key)
  }
}

/** Answers other pages that ask for this page's notes, and takes the notes out of page storage
 * while the page is away. */
function answer() {
  if (answering !== null || typeof BroadcastChannel === "undefined") return
  answering = new BroadcastChannel(NOTES_CHANNEL)
  answering.onmessage = ({ data }: MessageEvent<unknown>) => {
    const asked = keysIn(data, "asking")
    if (asked.length > 0) answering?.postMessage({ claimed: asked.filter((key) => held.has(key)) })
  }
  window.addEventListener("pagehide", () => {
    for (const key of held.keys()) forget(localStorage, key)
  })
  window.addEventListener("pageshow", ({ persisted }) => {
    if (persisted) for (const [key, note] of held) write(localStorage, key, JSON.stringify(note))
  })
}

/** The notes of `keys` that other pages claim within `NOTE_ANSWER_MS`. A page without the channel
 * hears no claim. */
function askPages(keys: string[]): Promise<Set<string>> {
  const claimed = new Set<string>()
  if (typeof BroadcastChannel === "undefined") return Promise.resolve(claimed)
  const asking = new BroadcastChannel(NOTES_CHANNEL)
  return new Promise((resolve) => {
    const done = () => {
      clearTimeout(timer)
      asking.close()
      resolve(claimed)
    }
    const timer = setTimeout(done, NOTE_ANSWER_MS)
    asking.onmessage = ({ data }: MessageEvent<unknown>) => {
      for (const key of keysIn(data, "claimed")) if (keys.includes(key)) claimed.add(key)
      if (claimed.size === keys.length) done()
    }
    asking.postMessage({ asking: keys })
  })
}

/** The keys a message holds under `field`, none when it holds something else. */
function keysIn(data: unknown, field: "asking" | "claimed"): string[] {
  const keys = typeof data === "object" && data !== null ? (data as Record<string, unknown>)[field] : undefined
  return Array.isArray(keys) ? keys.filter((key): key is string => typeof key === "string") : []
}

/** The keys of the notes `storage` holds, none when the page cannot read it. */
function noteKeys(storage: Storage): string[] {
  try {
    return Array.from({ length: storage.length }, (_, index) => storage.key(index)).filter((key): key is string => key?.startsWith(ENGINE_NOTE_KEY) ?? false)
  } catch {
    return []
  }
}

function parsed(text: string | null): unknown {
  try {
    return JSON.parse(text ?? "null")
  } catch {
    return null
  }
}

function write(storage: Storage, key: string, value: string) {
  try {
    storage.setItem(key, value)
  } catch {
    return
  }
}

function forget(storage: Storage, key: string) {
  try {
    storage.removeItem(key)
  } catch {
    return
  }
}
