import type { UploadCheck } from "@/workbench/schema"
import type { UploadSet } from "./items"

export const ALREADY_EXISTS = "Already exists"
export const CANCELLED = "Cancelled"
/** How long a speed sample spans at least, so a burst of progress events reads as one rate. */
const SAMPLE_MS = 500
/** How much a new sample moves the speed, so it neither jumps nor lags. */
const SMOOTHING = 0.3

export type EntryState =
  | { kind: "queued" }
  | { kind: "sending"; sent: number }
  | { kind: "done" }
  | { kind: "skipped"; reason: string }
  | { kind: "failed"; reason: string }

/** One entry of an upload: a file's bytes, or a folder it creates empty. */
export type BatchEntry = { path: string; bytes: number; folder: boolean; replace: boolean; state: EntryState }

/** An upload of many files to one folder of a worktree. `paused` starts no more files, and
 * `finished` has none left to send. */
export type Batch = {
  id: number
  /** The worktree folder it uploads to, "" for the root. */
  target: string
  /** What the card calls the worktree. */
  place: string
  entries: BatchEntry[]
  phase: "running" | "paused" | "finished"
  cancelled: boolean
  /** Bytes per second, smoothed over the progress samples. */
  speed: number | null
  /** The last progress sample, which the next one measures the speed against. */
  sample: { at: number; bytes: number } | null
}

export type Stats = {
  files: number
  filesDone: number
  bytes: number
  bytesDone: number
  /** How much of the upload is done, by bytes, or by files when they hold none. */
  fraction: number
  secondsLeft: number | null
  sending: BatchEntry[]
  failed: BatchEntry[]
  skipped: BatchEntry[]
}

/** The entries an upload of `set` starts with, once `check` said what is in the way: a file
 * there is replaced, or skipped when `replace` is off, and a path the server never writes fails. */
export function entriesOf(set: UploadSet, check: UploadCheck, replace: boolean): BatchEntry[] {
  const existing = new Set(check.existing)
  const blocked = new Map(check.blocked.map(({ path, reason }) => [path, reason]))
  const files = set.files.map(({ path, file }): BatchEntry => {
    const reason = blocked.get(path)
    const exists = existing.has(path)
    const state: EntryState = reason !== undefined ? { kind: "failed", reason } : exists && !replace ? { kind: "skipped", reason: ALREADY_EXISTS } : { kind: "queued" }
    return { path, bytes: file.size, folder: false, replace: exists && replace, state }
  })
  const folders = set.folders.map((path): BatchEntry => ({ path, bytes: 0, folder: true, replace: false, state: { kind: "queued" } }))
  return [...folders, ...files]
}

export function withState(batch: Batch, path: string, state: EntryState): Batch {
  return { ...batch, entries: batch.entries.map(entry => entry.path === path ? { ...entry, state } : entry) }
}

const counted = (entry: BatchEntry) => entry.state.kind === "queued" || entry.state.kind === "sending" || entry.state.kind === "done"

function bytesDone(batch: Batch): number {
  let done = 0
  for (const { bytes, state } of batch.entries) done += state.kind === "done" ? bytes : state.kind === "sending" ? state.sent : 0
  return done
}

/** `batch` with its speed measured again at `now`, once a sample's span passed since the last. */
export function sampled(batch: Batch, now: number): Batch {
  const bytes = bytesDone(batch)
  if (!batch.sample) return { ...batch, sample: { at: now, bytes } }
  const elapsed = now - batch.sample.at
  if (elapsed < SAMPLE_MS) return batch
  const rate = (bytes - batch.sample.bytes) * 1000 / elapsed
  return { ...batch, sample: { at: now, bytes }, speed: batch.speed === null ? rate : batch.speed + SMOOTHING * (rate - batch.speed) }
}

export function statsOf(batch: Batch): Stats {
  const files = batch.entries.filter(entry => !entry.folder && counted(entry))
  const bytes = files.reduce((total, entry) => total + entry.bytes, 0)
  const done = bytesDone(batch)
  const filesDone = files.filter(entry => entry.state.kind === "done").length
  const left = bytes - done
  return {
    files: files.length,
    filesDone,
    bytes,
    bytesDone: done,
    fraction: bytes > 0 ? done / bytes : files.length > 0 ? filesDone / files.length : 1,
    secondsLeft: batch.speed && batch.phase === "running" ? left / batch.speed : null,
    sending: batch.entries.filter(entry => entry.state.kind === "sending"),
    failed: batch.entries.filter(entry => entry.state.kind === "failed"),
    skipped: batch.entries.filter(entry => entry.state.kind === "skipped"),
  }
}
