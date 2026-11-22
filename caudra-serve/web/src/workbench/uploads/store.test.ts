import { afterEach, expect, mock, test } from "bun:test"

import { WorkbenchError } from "@/workbench/client"
import { ALREADY_EXISTS, CANCELLED, type BatchEntry } from "./batch"
import type { Send } from "./send"
import { cancelUpload, dismissUpload, pauseUpload, resumeUpload, retryFailed, startUpload, uploadBatch, UPLOAD_CONCURRENCY } from "./store"

const PATHS = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"]
const EXISTS = "File exists"

type Call = { url: string; progress: (sent: number) => void; resolve: () => void; reject: (error: unknown) => void; aborted: boolean }
const started: number[] = []

afterEach(() => { for (const id of started.splice(0)) dismissUpload(id) })

const flush = () => new Promise(resolve => setTimeout(resolve, 0))

function upload(paths = PATHS, folders: string[] = [], create = mock(async (_path: string, _directory?: boolean): Promise<void> => undefined), kept: string[] = []) {
  const calls: Call[] = []
  const send: Send = (url, _authorization, _file, progress) => {
    const call = { url, progress } as Call
    const done = new Promise<void>((resolve, reject) => Object.assign(call, { resolve, reject, aborted: false }))
    calls.push(call)
    return { done, abort: () => { call.aborted = true; call.reject(new DOMException("", "AbortError")) } }
  }
  const settle = mock(async (_paths: ReadonlySet<string>) => undefined)
  const files = paths.map(path => ({ path, file: new File(["0123456789"], path) }))
  const entries: BatchEntry[] = [
    ...folders.map(path => ({ path, bytes: 0, folder: true, replace: false, state: { kind: "queued" as const } })),
    ...paths.map(path => ({ path, bytes: 10, folder: false, replace: false, state: { kind: "queued" as const } })),
    ...kept.map(path => ({ path, bytes: 10, folder: false, replace: false, state: { kind: "skipped" as const, reason: ALREADY_EXISTS } })),
  ]
  const finished = mock((_paths: string[]) => undefined)
  const client = { uploadUrl: (path: string) => path, authorization: () => null, create }
  const id = startUpload({ client, target: "", place: "repo", entries, files, settle, reveal: () => undefined, finished, send })
  started.push(id)
  return { id, calls, settle, finished, create, batch: () => uploadBatch(id)!, state: (path: string) => uploadBatch(id)!.entries.find(entry => entry.path === path)!.state }
}

test("an upload sends a few files at a time, reports their bytes, and reads the tree again once done", async () => {
  const { calls, settle, batch, state } = upload()
  expect(calls.map(call => call.url)).toEqual(PATHS.slice(0, UPLOAD_CONCURRENCY))
  calls[0]!.progress(4)
  expect(state("a.txt")).toEqual({ kind: "sending", sent: 4 })
  calls[0]!.resolve()
  await flush()
  expect(state("a.txt")).toEqual({ kind: "done" })
  expect(calls).toHaveLength(UPLOAD_CONCURRENCY + 1)
  for (const call of calls.slice(1)) call.resolve()
  await flush()
  calls.at(-1)!.resolve()
  await flush()
  expect(batch().phase).toBe("finished")
  expect(settle).toHaveBeenCalledWith(new Set(PATHS))
})

test("a paused upload finishes the files on their way and starts no more until resumed", async () => {
  const { id, calls, batch } = upload()
  pauseUpload(id)
  for (const call of calls) call.resolve()
  await flush()
  expect(calls).toHaveLength(UPLOAD_CONCURRENCY)
  expect(batch().phase).toBe("paused")
  resumeUpload(id)
  expect(calls).toHaveLength(PATHS.length)
})

test("cancelling stops the files on their way and skips the rest", async () => {
  const { id, calls, settle, batch } = upload()
  cancelUpload(id)
  await flush()
  expect(calls.every(call => call.aborted)).toBe(true)
  expect(batch().phase).toBe("finished")
  expect(batch().entries.map(entry => entry.state)).toEqual(PATHS.map(() => ({ kind: "skipped", reason: CANCELLED })))
  expect(settle).not.toHaveBeenCalled()
})

test("a refused file fails with the server's reason and is sent again on retry", async () => {
  const { id, calls, state } = upload(["a.txt"])
  calls[0]!.reject(new WorkbenchError(409, EXISTS))
  await flush()
  expect(state("a.txt")).toEqual({ kind: "failed", reason: EXISTS })
  retryFailed(id)
  expect(calls).toHaveLength(2)
  calls[1]!.resolve()
  await flush()
  expect(state("a.txt")).toEqual({ kind: "done" })
})

test("an empty folder is created, and one already there counts as created", async () => {
  const create = mock(async (path: string, _directory?: boolean) => { if (path === "there") throw new WorkbenchError(409, EXISTS) })
  const { state } = upload([], ["new", "there"], create)
  await flush()
  expect(create.mock.calls).toEqual([["new", true], ["there", true]])
  expect(state("new")).toEqual({ kind: "done" })
  expect(state("there")).toEqual({ kind: "done" })
})

test("each time a batch ends it names the paths that hold what it carried, written or kept as they were", async () => {
  const { id, calls, finished } = upload(["a.txt", "b.txt"], [], undefined, ["c.txt"])
  calls[0]!.resolve()
  calls[1]!.reject(new WorkbenchError(409, EXISTS))
  await flush()
  expect(finished.mock.calls).toEqual([[["a.txt", "c.txt"]]])
  retryFailed(id)
  calls[2]!.resolve()
  await flush()
  expect(finished.mock.calls.at(-1)).toEqual([["a.txt", "b.txt", "c.txt"]])
})
