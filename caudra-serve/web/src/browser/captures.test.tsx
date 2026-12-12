import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CapturesButton, DOWNLOAD_CAPTURE, OPEN_TRACE, type CaptureActions } from "#web/browser/captures"
import { RECORDING, WRITING, captureLine } from "#web/browser/model"
import { formatBytes } from "#web/lib/bytes"
import { capturesSchema, type Capture } from "@/browser/schema"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const golden = capturesSchema.parse((await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()).captures)
const HOSTILE = "<img src=x onerror=alert(1)>"
const NO_DEVTOOLS = "DevTools needs a full Chrome"
const mounted: Root[] = []

afterEach(() => {
  for (const each of mounted.splice(0)) act(() => each.unmount())
  document.body.replaceChildren()
})

const captureOf = (id: string) => golden.find((capture) => capture.capture === `cap_${id}`)!

test("each capture reads as one line of what it found or how it stands", () => {
  expect(golden.map(captureLine)).toEqual([
    "42 requests",
    `${formatBytes(48_213)} · application/json`,
    "1.5 s · top: render",
    "3 long tasks · LCP 1.2 s",
    `120000 nodes · ${formatBytes(9_800_000)}`,
    `${formatBytes(2_400_000)} sampled`,
    "60% of JS unused · 75% of CSS unused",
    RECORDING,
    WRITING,
    "the capture outgrew the space the browser keeps for captures",
    "the user took the tab over",
  ])
})

test.each([
  ["no summary", undefined],
  ["fields of another shape", { duration_ms: "slow", self: "render", long_tasks: [3] }],
])("a ready capture with %s reads as nothing rather than failing", (_name, summary) => {
  for (const capture of golden.filter((each) => each.state === "ready")) {
    expect(captureLine({ ...capture, summary })).toBe("")
  }
})

test("the list offers a download of each ready capture and DevTools for a trace", async () => {
  const downloaded: string[] = []
  const hostile: Capture = { ...captureOf("000000000003"), capture: "cap_00000000000c", summary: { duration_ms: 20, self: [{ function: HOSTILE }] } }
  const actions: CaptureActions = { download: (capture) => void downloaded.push(capture.capture), openTrace: NO_DEVTOOLS }
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () =>
    root.render(<CapturesButton captures={[captureOf("000000000004"), captureOf("000000000008"), hostile]} actions={actions} refresh={() => undefined} />)
  )

  await act(async () => document.querySelector<HTMLButtonElement>("[data-testid=browser-captures]")!.click())

  const rows = [...document.querySelectorAll("[data-testid=browser-capture]")]
  const labels = (row: Element) => [...row.querySelectorAll("button")].map((button) => button.textContent)
  expect(rows.map(labels)).toEqual([[DOWNLOAD_CAPTURE], [], [DOWNLOAD_CAPTURE, OPEN_TRACE]])
  expect(rows[2]!.querySelector(`[aria-disabled=true]`)?.textContent).toBe(OPEN_TRACE)
  expect(rows[0]!.querySelector("[data-testid=browser-capture-line]")?.textContent).toBe(`20 ms · top: ${HOSTILE}`)
  expect(document.querySelector("img")).toBeNull()

  await act(async () => rows[0]!.querySelector("button")!.click())
  expect(downloaded).toEqual([hostile.capture])
})
