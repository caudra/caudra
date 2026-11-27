/** The page storage key of the workbooks that stopped an engine. */
export const ENGINE_STOPS_KEY = "caudra-sheet-engine-stops"
/** The most workbooks the page remembers, the latest kept. */
export const MAX_ENGINE_STOPS = 32
/** How long the page remembers a workbook that stopped an engine. */
export const ENGINE_STOP_MS = 7 * 24 * 60 * 60 * 1_000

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
  try {
    storage.setItem(ENGINE_STOPS_KEY, JSON.stringify(stops.slice(-MAX_ENGINE_STOPS)))
  } catch {
    return
  }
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
