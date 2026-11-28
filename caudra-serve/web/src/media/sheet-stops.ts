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
/** The event a page the browser froze gets once it runs again (Page Lifecycle API). */
const RESUME_EVENT = "resume"

type Stop = { file: string; hash: string; at: number }

function isStop(value: unknown): value is Stop {
  if (typeof value !== "object" || value === null) return false
  const { file, hash, at } = value as Record<string, unknown>
  return typeof file === "string" && typeof hash === "string" && typeof at === "number"
}

/** The stops `storage` remembers from before `now` and within `ENGINE_STOP_MS` of it. Storage the
 * page cannot read, or text it did not write, remembers none. */
function remembered(storage: Storage | undefined, now: number): Stop[] {
  return stored(
    storage,
    (page) => {
      const stops: unknown = JSON.parse(page.getItem(ENGINE_STOPS_KEY) ?? "[]")
      return Array.isArray(stops) ? stops.filter(isStop).filter(({ at }) => at <= now && now - at < ENGINE_STOP_MS) : []
    },
    []
  )
}

/** Keeps `stops` in `storage` as far as it takes them: a page that cannot write only forgets. */
function keep(storage: Storage | undefined, stops: Stop[]) {
  write(storage, ENGINE_STOPS_KEY, JSON.stringify(stops.toSorted((first, second) => first.at - second.at).slice(-MAX_ENGINE_STOPS)))
}

const stopKey = (file: string, hash: string) => JSON.stringify([file, hash])
const other = (file: string, hash: string) => (stop: Stop) => stop.file !== file || stop.hash !== hash

/** The versions a person opened anyway on this page, which it opens though storage did not let it
 * forget their stops. */
const openedAnyway = new Set<string>()

/** Remembers that the version `hash` of the workbook `file` stopped an engine at `at`, so the page
 * does not open it again unasked, as when it restores the tab after a reload. */
export function rememberStop(file: string, hash: string, storage?: Storage, now = Date.now(), at = now) {
  openedAnyway.delete(stopKey(file, hash))
  keep(storage, [...remembered(storage, now).filter(other(file, hash)), { file, hash, at }])
}

/** Whether the version `hash` of the workbook `file` stopped an engine lately. */
export function stoppedBefore(file: string, hash: string, storage?: Storage, now = Date.now()): boolean {
  return !openedAnyway.has(stopKey(file, hash)) && remembered(storage, now).some((stop) => !other(file, hash)(stop))
}

/** Forgets that the version `hash` of the workbook `file` stopped an engine, once a person opens it
 * anyway. */
export function forgetStop(file: string, hash: string, storage?: Storage, now = Date.now()) {
  openedAnyway.add(stopKey(file, hash))
  keep(storage, remembered(storage, now).filter(other(file, hash)))
}

/** Hears whether page storage took a view's note. */
export type Noted = (taken: boolean) => void

/** The notes this page's views hold, by key, each with whom to tell whether storage took it. The
 * page takes them out of storage as it goes, and writes them back when it comes back from the
 * back-forward cache or from being frozen. */
const held = new Map<string, { note: Stop; noted: Noted }>()
let answering: BroadcastChannel | null = null
let listening = false

/** Notes that the view `view` holds the version `hash` of the workbook `file` in its engine, until
 * `release`, and tells `noted` whether storage took the note, now and each time the page writes it
 * back. Chromium loses a page storage write made in the task its renderer ends in, so the view
 * notes a version a task before it hands it to the engine, and keeps the note while the engine
 * holds it. */
export function hold(view: string, file: string, hash: string, noted: Noted, storage?: Storage, now = Date.now()) {
  listen()
  answer()
  const key = `${OWN}${view}`
  const note = { file, hash, at: now }
  held.set(key, { note, noted })
  noted(write(storage, key, JSON.stringify(note)))
}

/** Takes away the note of the view `view`. */
export function release(view: string, storage?: Storage) {
  const key = `${OWN}${view}`
  held.delete(key)
  forget(storage, key)
}

/** Takes each note in `storage` that no other page claims when `ask` asks for it: the page that
 * wrote it ended without taking it away, as when its renderer ended while a view held the
 * workbook. Its version stops as of the note's time, unless the page would already have forgotten
 * that stop. Text the page did not write is taken away. A page the browser froze answers nothing,
 * so its notes go too, and it writes them back once it runs again. */
export async function settle(storage?: Storage, now = Date.now(), ask: (keys: string[]) => Promise<Set<string>> = askPages) {
  const found = new Map<string, Stop>()
  for (const key of noteKeys(storage)) {
    if (key.startsWith(OWN)) continue
    const note = stored(storage, (page) => JSON.parse(page.getItem(key) ?? "null") as unknown, null)
    if (isStop(note)) found.set(key, note)
    else forget(storage, key)
  }
  if (found.size === 0) return
  const claimed = await ask([...found.keys()])
  for (const [key, { file, hash, at }] of found) {
    if (claimed.has(key)) continue
    if (at <= now && now - at < ENGINE_STOP_MS) rememberStop(file, hash, storage, now, at)
    forget(storage, key)
  }
}

/** Takes this page's notes out of page storage while the page is away, and writes them back once
 * it runs again. */
function listen() {
  if (listening) return
  listening = true
  const rewrite = () => {
    for (const [key, { note, noted }] of held) noted(write(undefined, key, JSON.stringify(note)))
  }
  window.addEventListener("pagehide", () => {
    for (const key of held.keys()) forget(undefined, key)
  })
  window.addEventListener("pageshow", ({ persisted }) => {
    if (persisted) rewrite()
  })
  document.addEventListener(RESUME_EVENT, rewrite)
}

/** Answers other pages that ask for this page's notes. */
function answer() {
  if (answering !== null || typeof BroadcastChannel === "undefined") return
  answering = new BroadcastChannel(NOTES_CHANNEL)
  answering.onmessage = ({ data }: MessageEvent<unknown>) => {
    const asked = keysIn(data, "asking")
    if (asked.length > 0) answering?.postMessage({ claimed: asked.filter((key) => held.has(key)) })
  }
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
function noteKeys(storage: Storage | undefined): string[] {
  return stored(storage, (page) => Array.from({ length: page.length }, (_, index) => page.key(index)).filter((key): key is string => key?.startsWith(ENGINE_NOTE_KEY) ?? false), [])
}

/** Whether `storage` took `value` under `key`. */
function write(storage: Storage | undefined, key: string, value: string): boolean {
  return stored(
    storage,
    (page) => {
      page.setItem(key, value)
      return true
    },
    false
  )
}

function forget(storage: Storage | undefined, key: string) {
  stored(storage, (page) => page.removeItem(key), undefined)
}

/** What `use` answers of `storage`, or else of the page's own, or `fallback` when the page can't
 * reach that storage or `use` throws, as a browser that blocks page storage or a full one does. */
function stored<Result>(storage: Storage | undefined, use: (page: Storage) => Result, fallback: Result): Result {
  try {
    return use(storage ?? window.localStorage)
  } catch {
    return fallback
  }
}
