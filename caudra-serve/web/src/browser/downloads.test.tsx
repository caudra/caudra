import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { COPY_PATH, DOWNLOAD_FILE, DownloadsButton, NOT_ATTACHABLE, OPEN_DOWNLOAD, attachmentOf, type DownloadActions } from "#web/browser/downloads"
import { receivedDownload, type BrowserDownload } from "#web/browser/model"
import { SAVE_TO_PROJECT } from "#web/media/artifact-actions"
import { ADD_TO_SESSION } from "#web/sessions/send-to-session"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PATH = "/srv/caudra/browser/files/work/downloads/d1"
const NO_SESSION = "No session to add it to"
const UNDER_WAY: BrowserDownload = { guid: "d1", url: "https://example.com/report.csv", name: "report.csv", state: "inProgress", bytes: 10 }
const FINISHED: BrowserDownload = { ...UNDER_WAY, state: "completed", bytes: 2048, path: PATH }
const mounted: Root[] = []

afterEach(() => {
  for (const each of mounted.splice(0)) act(() => each.unmount())
  document.body.replaceChildren()
})

const message = ({ path, ...download }: BrowserDownload) => ({ type: "download" as const, download, ...(path ? { path } : {}) })

test.each([
  ["a download the list showed under way", [UNDER_WAY], true],
  ["a download the server lists as it connects", [], false],
])("finishing %s says it finished: %p", (_name, before, finished) => {
  const received = receivedDownload(before, message(FINISHED))

  expect(received).toEqual({ items: [FINISHED], finished })
})

test("a download the server deleted leaves the list", () => {
  const received = receivedDownload([FINISHED], message({ ...UNDER_WAY, state: "deleted" }))

  expect(received).toEqual({ items: [], finished: false })
})

test.each([
  ["an image by its name", "chart.png", new Uint8Array([0x89, 0x50, 0x4e, 0x47]), { kind: "image", mimeType: "image/png", name: "chart.png" }],
  ["UTF-8 text", "report.csv", new TextEncoder().encode("quarter,revenue\n"), { kind: "text", text: "quarter,revenue\n", name: "report.csv" }],
])("the chat takes %s", async (_name, name, bytes, expected) => {
  const attachment = await attachmentOf({ ...FINISHED, name }, new Blob([bytes]))

  expect(attachment).toMatchObject(expected)
})

test("the chat refuses a file that is neither an image nor text", async () => {
  const zip = new Blob([new Uint8Array([0x50, 0x4b, 0x03, 0x04, 0xff, 0xfe])])

  await expect(attachmentOf({ ...FINISHED, name: "archive.zip" }, zip)).rejects.toThrow(NOT_ATTACHABLE)
})

test("the list offers what to do with a finished download only", async () => {
  const opened: string[] = []
  const actions: DownloadActions = {
    open: (item) => void opened.push(item.guid),
    download: () => undefined,
    save: () => undefined,
    addToChat: NO_SESSION,
    addLabel: ADD_TO_SESSION,
  }
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<DownloadsButton downloads={[FINISHED, { ...UNDER_WAY, guid: "d2", name: "big.iso" }]} actions={actions} />))

  await act(async () => document.querySelector<HTMLButtonElement>("[data-testid=browser-downloads]")!.click())

  const rows = [...document.querySelectorAll("[data-testid=browser-download]")]
  const labels = (row: Element) => [...row.querySelectorAll("button")].map((button) => button.getAttribute("aria-label") ?? button.textContent)
  expect(labels(rows[0]!)).toEqual([])
  expect(labels(rows[1]!)).toEqual([OPEN_DOWNLOAD, COPY_PATH, DOWNLOAD_FILE, SAVE_TO_PROJECT, ADD_TO_SESSION])
  expect(rows[1]!.querySelector(`[aria-disabled=true]`)?.textContent).toBe(ADD_TO_SESSION)

  await act(async () => rows[1]!.querySelector("button")!.click())
  expect(opened).toEqual([FINISHED.guid])
})
