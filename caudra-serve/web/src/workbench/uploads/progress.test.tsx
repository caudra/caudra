import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { WorkbenchError } from "@/workbench/client"
import type { BatchEntry } from "./batch"
import { timeLeft, UploadCard } from "./progress"
import type { Send } from "./send"
import { dismissUpload, startUpload } from "./store"

const REFUSED = "File exists"
const mounted: Root[] = []
const started: number[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  for (const id of started.splice(0)) dismissUpload(id)
  document.body.replaceChildren()
})

const flush = () => act(() => new Promise<void>(resolve => setTimeout(resolve, 0)))
const button = (name: string) => [...document.querySelectorAll("button")].find(element => element.textContent === name)
const text = () => document.querySelector('[data-testid="upload-card"]')?.textContent ?? ""

function show(paths: string[]) {
  const calls: { progress: (sent: number) => void; resolve: () => void; reject: (error: unknown) => void }[] = []
  const send: Send = (_url, _authorization, _file, progress) => {
    const call = { progress } as (typeof calls)[number]
    const done = new Promise<void>((resolve, reject) => Object.assign(call, { resolve, reject }))
    calls.push(call)
    return { done, abort: () => call.reject(new DOMException("", "AbortError")) }
  }
  const entries: BatchEntry[] = paths.map(path => ({ path, bytes: 100, folder: false, replace: false, state: { kind: "queued" } }))
  const files = paths.map(path => ({ path, file: new File(["x".repeat(100)], path) }))
  const client = { uploadUrl: (path: string) => path, authorization: () => null, create: async () => undefined }
  const id = startUpload({ client, target: "assets", place: "repo", entries, files, settle: async () => undefined, reveal: () => undefined, send })
  started.push(id)
  const close = mock(() => undefined)
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(<UploadCard id={id} close={close} />))
  return { calls, close }
}

test("the card shows the upload's share done, its files and the files on their way", () => {
  const { calls } = show(["a.png", "b.png"])
  act(() => calls[0]!.progress(50))
  expect(text()).toContain("Uploading to assets")
  expect(text()).toContain("25%")
  expect(text()).toContain("0 of 2")
  expect(document.querySelector('[aria-label="Progress of a.png"]')?.getAttribute("aria-valuenow")).toBe("50")
})

test("pause turns into resume, and a refused file can be sent again once the rest is done", async () => {
  const { calls } = show(["a.png", "b.png"])
  act(() => button("Pause")!.click())
  expect(text()).toContain("Paused the upload to assets")
  act(() => button("Resume")!.click())
  calls[0]!.reject(new WorkbenchError(409, REFUSED))
  calls[1]!.resolve()
  await flush()
  expect(text()).toContain("Uploaded 1 of 2 files")
  expect(text()).toContain("1 failed")
  act(() => button("Retry failed")!.click())
  expect(calls).toHaveLength(3)
})

test("dismiss forgets the upload and closes its card", async () => {
  const { calls, close } = show(["a.png"])
  calls[0]!.reject(new WorkbenchError(409, REFUSED))
  await flush()
  act(() => button("Dismiss")!.click())
  expect(close).toHaveBeenCalled()
  expect(document.querySelector('[data-testid="upload-card"]')).toBeNull()
})

test.each([
  [4.2, "5 s"],
  [125, "about 2 min"],
  [2 * 3600 + 20 * 60, "about 2 h 20 min"],
])("%p seconds left read as %p", (seconds, expected) => {
  expect(timeLeft(seconds)).toBe(expected)
})
