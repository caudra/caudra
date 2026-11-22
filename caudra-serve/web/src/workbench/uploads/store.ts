import { useSyncExternalStore } from "react"

import { errorMessage } from "@/lib/error-message"
import { WorkbenchError } from "@/workbench/client"
import { ALREADY_EXISTS, CANCELLED, sampled, withState, type Batch, type BatchEntry } from "./batch"
import type { UploadFile } from "./items"
import { sendFile, type Send } from "./send"

export const UPLOAD_CONCURRENCY = 3

/** What an upload asks of its worktree's client. */
export type UploadClient = {
  uploadUrl: (path: string, replace: boolean) => string
  authorization: () => string | null
  create: (path: string, directory?: boolean) => Promise<void>
}

export type UploadStart = {
  client: UploadClient
  target: string
  place: string
  entries: BatchEntry[]
  files: UploadFile[]
  /** Reads the tree again for the paths the upload wrote, when it ends. */
  settle: (paths: ReadonlySet<string>) => Promise<unknown>
  /** Shows the upload's folder in the Files tree. */
  reveal: () => void
  /** Hears, each time the batch ends, the paths that now hold what it carried: those it wrote and those it kept as they were. */
  finished?: (paths: string[]) => void
  send?: Send
}

type Upload = Omit<UploadStart, "entries" | "files" | "send"> & {
  batch: Batch
  files: Map<string, File>
  send: Send
  aborts: Map<string, () => void>
}

const uploads = new Map<number, Upload>()
const listeners = new Set<() => void>()
let batches: Batch[] = []
let nextId = 1

const subscribe = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener) } }
const snapshot = () => batches

export function useUploadBatch(id: number): Batch | undefined {
  return useSyncExternalStore(subscribe, snapshot, snapshot).find(batch => batch.id === id)
}

/** The batch `id` as it stands, for a caller outside React. */
export const uploadBatch = (id: number) => uploads.get(id)?.batch

export const busy = (batch: Batch) => batch.phase !== "finished"

function publish() {
  batches = [...uploads.values()].map(upload => upload.batch)
  for (const listener of listeners) listener()
  if (batches.some(busy)) window.addEventListener("beforeunload", holdPage)
  else window.removeEventListener("beforeunload", holdPage)
}

function holdPage(event: BeforeUnloadEvent) {
  event.preventDefault()
}

function update(id: number, change: (batch: Batch) => Batch) {
  const upload = uploads.get(id)
  if (!upload) return
  upload.batch = change(upload.batch)
  publish()
}

/** Starts sending `entries` and returns the batch's id. */
export function startUpload({ entries, files, send = sendFile, ...rest }: UploadStart): number {
  const id = nextId++
  const batch: Batch = { id, target: rest.target, place: rest.place, entries, phase: "running", cancelled: false, speed: null, sample: null }
  uploads.set(id, { ...rest, batch, files: new Map(files.map(({ path, file }) => [path, file])), send, aborts: new Map() })
  pump(id)
  return id
}

/** Starts the queued entries while fewer than [`UPLOAD_CONCURRENCY`] are on their way, and
 * finishes the batch once nothing is left. */
function pump(id: number) {
  const upload = uploads.get(id)
  if (!upload) return
  const { batch } = upload
  let sending = batch.entries.filter(entry => entry.state.kind === "sending").length
  if (batch.phase === "running") {
    for (const entry of batch.entries) {
      if (sending >= UPLOAD_CONCURRENCY) break
      if (entry.state.kind !== "queued") continue
      sending++
      begin(id, upload, entry)
    }
  }
  if (sending === 0 && batch.phase === "running" && !upload.batch.entries.some(entry => entry.state.kind === "queued")) finish(upload)
  publish()
}

function begin(id: number, upload: Upload, entry: BatchEntry) {
  upload.batch = withState(upload.batch, entry.path, { kind: "sending", sent: 0 })
  const done = entry.folder ? createFolder(upload.client, entry.path) : sendEntry(id, upload, entry)
  done.then(
    () => update(id, batch => withState(batch, entry.path, { kind: "done" })),
    (error: unknown) => update(id, batch => withState(batch, entry.path, batch.cancelled ? { kind: "skipped", reason: CANCELLED } : { kind: "failed", reason: errorMessage(error) })),
  ).finally(() => { upload.aborts.delete(entry.path); pump(id) })
}

function sendEntry(id: number, upload: Upload, entry: BatchEntry): Promise<void> {
  const file = upload.files.get(entry.path)!
  const sending = upload.send(upload.client.uploadUrl(entry.path, entry.replace), upload.client.authorization(), file, sent => {
    update(id, batch => sampled(withState(batch, entry.path, { kind: "sending", sent }), performance.now()))
  })
  upload.aborts.set(entry.path, sending.abort)
  return sending.done
}

async function createFolder(client: UploadClient, path: string) {
  try { await client.create(path, true) }
  catch (error) { if (!(error instanceof WorkbenchError && error.status === 409)) throw error }
}

function finish(upload: Upload) {
  upload.batch = { ...upload.batch, phase: "finished" }
  const written = upload.batch.entries.filter(entry => entry.state.kind === "done").map(entry => entry.path)
  if (written.length > 0) void upload.settle(new Set(written)).catch(() => undefined)
  upload.finished?.(upload.batch.entries.filter(entry => entry.state.kind === "done" || (entry.state.kind === "skipped" && entry.state.reason === ALREADY_EXISTS)).map(entry => entry.path))
}

export function pauseUpload(id: number) {
  update(id, batch => batch.phase === "running" ? { ...batch, phase: "paused" } : batch)
}

export function resumeUpload(id: number) {
  update(id, batch => batch.phase === "paused" ? { ...batch, phase: "running", sample: null } : batch)
  pump(id)
}

/** Stops the files on their way and skips the rest. */
export function cancelUpload(id: number) {
  const upload = uploads.get(id)
  if (!upload || upload.batch.phase === "finished") return
  update(id, batch => ({
    ...batch,
    cancelled: true,
    phase: "running",
    entries: batch.entries.map(entry => entry.state.kind === "queued" ? { ...entry, state: { kind: "skipped", reason: CANCELLED } } : entry),
  }))
  for (const abort of upload.aborts.values()) abort()
  pump(id)
}

export function retryFailed(id: number) {
  update(id, batch => ({
    ...batch,
    phase: "running",
    cancelled: false,
    sample: null,
    speed: null,
    entries: batch.entries.map(entry => entry.state.kind === "failed" ? { ...entry, state: { kind: "queued" } } : entry),
  }))
  pump(id)
}

export function revealUpload(id: number) {
  uploads.get(id)?.reveal()
}

/** Forgets a batch, cancelling what it still sends. */
export function dismissUpload(id: number) {
  cancelUpload(id)
  uploads.delete(id)
  publish()
}
